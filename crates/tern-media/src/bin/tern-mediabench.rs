//! Real-time playback benchmark for Tern's media stack.
//!
//! ```text
//! tern-mediabench [--mode servo|gpu|decode] [--policy default|hw|sw] [--seconds N] FILE...
//! ```
//!
//! * `servo`  — Servo 0.8's macOS/Windows output path: playbin3 → appsink forcing BGRA in
//!              system memory, every frame mapped for reading (what Servo uploads to WebRender).
//! * `gpu`    — zero-copy path: playbin3 → glsinkbin, frames stay in GPU memory.
//! * `decode` — unsynchronised decode throughput (how fast the decoder can go).
//!
//! Prints one JSON object per file with the decoder GStreamer actually used, frame counts,
//! late frames, CPU utilisation and peak RSS, all measured.

use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use serde::Serialize;
use tern_media::{DecoderPolicy, PipelineStats};

#[derive(Serialize)]
struct Result {
    file: String,
    mode: String,
    policy: String,
    ok: bool,
    error: Option<String>,
    wall_s: f64,
    media_s: f64,
    cpu_percent: f64,
    peak_rss_mb: f64,
    frames_rendered: u64,
    effective_fps: f64,
    stats: Option<PipelineStats>,
}

fn cpu_seconds() -> f64 {
    unsafe {
        let mut u: libc_rusage = std::mem::zeroed();
        getrusage(0, &mut u);
        u.ru_utime.tv_sec as f64 + u.ru_utime.tv_usec as f64 / 1e6 + u.ru_stime.tv_sec as f64 + u.ru_stime.tv_usec as f64 / 1e6
    }
}

fn peak_rss_mb() -> f64 {
    unsafe {
        let mut u: libc_rusage = std::mem::zeroed();
        getrusage(0, &mut u);
        // macOS reports bytes, Linux kilobytes.
        if cfg!(target_os = "macos") { u.ru_maxrss as f64 / 1048576.0 } else { u.ru_maxrss as f64 / 1024.0 }
    }
}

#[repr(C)]
struct Timeval {
    tv_sec: i64,
    tv_usec: i32,
}
#[repr(C)]
struct libc_rusage {
    ru_utime: Timeval,
    ru_stime: Timeval,
    ru_maxrss: i64,
    _rest: [i64; 13],
}
unsafe extern "C" {
    fn getrusage(who: i32, usage: *mut libc_rusage) -> i32;
}

fn run(file: &str, mode: &str, seconds: f64) -> Result {
    tern_media::reset();
    let uri = gst::glib::filename_to_uri(std::fs::canonicalize(file).unwrap(), None).unwrap();
    let playbin = gst::ElementFactory::make("playbin3").name("bench").property("uri", uri.as_str()).build().unwrap();
    let frames = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let sync = mode != "decode";
    match mode {
        "gpu" => {
            // Zero-copy: decoder output stays in GPU memory (GLMemory) through glsinkbin.
            let fake = gst::ElementFactory::make("fakesink").property("sync", true).build().unwrap();
            let sink = gst::ElementFactory::make("glsinkbin").property("sink", &fake).build().unwrap();
            playbin.set_property("video-sink", &sink);
        },
        _ => {
            let caps = gst::Caps::builder("video/x-raw")
                .field("format", "BGRA")
                .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
                .build();
            let appsink = gst_app::AppSink::builder().caps(&caps).sync(sync).max_buffers(2).drop(false).build();
            let f2 = frames.clone();
            appsink.set_callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(move |s| {
                        let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                        // Servo reads every frame into a CPU buffer for WebRender; do the same work.
                        if let Some(buf) = sample.buffer() {
                            if let Ok(map) = buf.map_readable() {
                                let data = map.as_slice();
                                let mut acc = 0u64;
                                for chunk in data.chunks(4096) {
                                    acc = acc.wrapping_add(chunk[0] as u64);
                                }
                                std::hint::black_box(acc);
                                std::hint::black_box(data.to_vec());
                            }
                        }
                        f2.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        Ok(gst::FlowSuccess::Ok)
                    })
                    .build(),
            );
            playbin.set_property("video-sink", &appsink);
        },
    }
    let audio = gst::ElementFactory::make("fakesink").property("sync", sync).build().unwrap();
    playbin.set_property("audio-sink", &audio);

    let cpu0 = cpu_seconds();
    let t0 = Instant::now();
    let mut error = None;
    if playbin.set_state(gst::State::Playing).is_err() {
        error = Some("failed to start".to_owned());
    }
    let bus = playbin.bus().unwrap();
    let deadline = t0 + Duration::from_secs_f64(seconds);
    while error.is_none() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(left.as_millis().min(200) as u64)) else { continue };
        match msg.view() {
            gst::MessageView::Eos(_) => break,
            gst::MessageView::Error(e) => {
                error = Some(format!("{} ({:?})", e.error(), e.debug()));
            },
            _ => {},
        }
    }
    let media_s = playbin.query_position::<gst::ClockTime>().map(|p| p.seconds_f64()).unwrap_or(0.0);
    let wall = t0.elapsed().as_secs_f64();
    let cpu = cpu_seconds() - cpu0;
    let _ = playbin.set_state(gst::State::Null);
    let stats = tern_media::snapshot().into_iter().find(|p| p.pipeline.starts_with("bench@"));
    let rendered = if mode == "gpu" {
        stats.as_ref().map(|s| s.frames_at_sink).unwrap_or(0)
    } else {
        frames.load(std::sync::atomic::Ordering::Relaxed)
    };
    Result {
        file: file.rsplit('/').next().unwrap_or(file).to_owned(),
        mode: mode.to_owned(),
        policy: String::new(),
        ok: error.is_none() && rendered > 0 || (error.is_none() && stats.as_ref().is_some_and(|s| s.decoders.iter().any(|d| d.frames_out > 0))),
        error,
        wall_s: wall,
        media_s,
        cpu_percent: cpu / wall * 100.0,
        peak_rss_mb: peak_rss_mb(),
        frames_rendered: rendered,
        effective_fps: rendered as f64 / wall,
        stats,
    }
}

fn main() {
    let mut mode = "servo".to_owned();
    let mut policy = "default".to_owned();
    let mut seconds = 8.0;
    let mut files = Vec::new();
    let mut inventory = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--mode" => mode = args.next().unwrap(),
            "--policy" => policy = args.next().unwrap(),
            "--seconds" => seconds = args.next().unwrap().parse().unwrap(),
            "--inventory" => inventory = true,
            f => files.push(f.to_owned()),
        }
    }
    tern_media::init().expect("gstreamer init");
    if std::env::var_os("TERN_NO_TRACER").is_none() {
        tern_media::install();
    }
    let p = match policy.as_str() {
        "hw" => DecoderPolicy::PreferHardware,
        "sw" => DecoderPolicy::SoftwareOnly,
        _ => DecoderPolicy::Default,
    };
    let changes = tern_media::apply_policy(p);
    if !changes.is_empty() {
        eprintln!("policy {policy}: {}", changes.join(", "));
    }
    if inventory {
        println!("{}", serde_json::to_string_pretty(&tern_media::decoder_inventory()).unwrap());
    }
    for f in files {
        let mut r = run(&f, &mode, seconds);
        r.policy = policy.clone();
        println!("{}", serde_json::to_string(&r).unwrap());
    }
}
