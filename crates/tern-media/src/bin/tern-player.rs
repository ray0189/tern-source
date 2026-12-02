//! `tern-player` — Tern's standalone local media player.
//!
//! Runs in its own process (local files are decoded outside the browser) and uses the
//! zero-copy path: hardware decoder → GPU memory → `glimagesink`. A stats overlay is drawn
//! via overlay-composition metadata, so it does not force frames back to system memory.
//!
//! Keys (in the video window): Space play/pause · ←/→ seek 5 s · ↑/↓ volume · S stats ·
//! M mute · 0 restart · Q/Esc quit.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_video as gst_video;

struct Player {
    playbin: gst::Element,
    overlay: gst::Element,
    show_stats: bool,
    file: String,
}

impl Player {
    fn position(&self) -> Option<gst::ClockTime> {
        self.playbin.query_position::<gst::ClockTime>()
    }
    fn duration(&self) -> Option<gst::ClockTime> {
        self.playbin.query_duration::<gst::ClockTime>()
    }
    fn seek_by(&self, secs: i64) {
        let Some(pos) = self.position() else { return };
        let target = (pos.nseconds() as i64 + secs * 1_000_000_000).max(0) as u64;
        let target = self.duration().map_or(target, |d| target.min(d.nseconds().saturating_sub(1)));
        let _ = self.playbin.seek_simple(
            gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT,
            gst::ClockTime::from_nseconds(target),
        );
    }
    fn toggle_pause(&self) {
        let (_, state, _) = self.playbin.state(gst::ClockTime::ZERO);
        let next = if state == gst::State::Playing { gst::State::Paused } else { gst::State::Playing };
        let _ = self.playbin.set_state(next);
    }
    fn volume(&self, delta: f64) {
        let v: f64 = self.playbin.property("volume");
        self.playbin.set_property("volume", (v + delta).clamp(0.0, 2.0));
    }
    fn update_overlay(&self) {
        if !self.show_stats {
            self.overlay.set_property("text", "");
            return;
        }
        let pos = self.position().map(fmt_time).unwrap_or_default();
        let dur = self.duration().map(fmt_time).unwrap_or_default();
        let vol: f64 = self.playbin.property("volume");
        let muted: bool = self.playbin.property("mute");
        let mut lines = vec![format!("{}   {pos} / {dur}   vol {:.0}%{}", self.file, vol * 100.0, if muted { " (muted)" } else { "" })];
        if let Some(p) = tern_media::snapshot().into_iter().find(|p| p.pipeline.starts_with("tern-player@")) {
            for d in p.decoders.iter().filter(|d| d.frames_out > 0) {
                let mem = if d.output_caps.contains("GLMemory") { "GPU memory" } else { "system memory" };
                let fmt = d.output_caps.split("format=(string)").nth(1).and_then(|x| x.split(',').next()).unwrap_or("");
                let kind = if d.output_caps.starts_with("audio") { "audio" } else { "video" };
                lines.push(format!(
                    "{kind}: {} — {}{}",
                    d.factory,
                    d.family,
                    if kind == "video" { format!(" — {fmt} in {mem}") } else { String::new() }
                ));
            }
            lines.push(format!(
                "{:.0} fps · {} frames · late {} · dropped {}{} · first frame {}",
                p.sink_fps,
                p.frames_at_sink,
                p.late_frames,
                p.qos_dropped,
                if p.buffering_percent > 0 { format!(" · buffer {}%", p.buffering_percent) } else { String::new() },
                p.first_frame_ms.map(|v| format!("{v:.0} ms")).unwrap_or("-".into())
            ));
        }
        lines.push("Space pause · ←/→ seek · ↑/↓ volume · M mute · S stats · Q quit".into());
        self.overlay.set_property("text", lines.join("\n"));
    }
}

fn fmt_time(t: gst::ClockTime) -> String {
    let s = t.seconds();
    format!("{:02}:{:02}", s / 60, s % 60)
}

fn run() -> Result<(), String> {
    let path = std::env::args().nth(1).ok_or("usage: tern-player FILE")?;
    let canonical = std::fs::canonicalize(&path).map_err(|e| format!("{path}: {e}"))?;
    gst::init().map_err(|e| e.to_string())?;
    tern_media::install();

    let uri = gst::glib::filename_to_uri(&canonical, None).map_err(|e| e.to_string())?;
    let playbin = gst::ElementFactory::make("playbin3")
        .name("tern-player")
        .property("uri", uri.as_str())
        .build()
        .map_err(|e| format!("playbin3: {e}"))?;
    let sink = gst::ElementFactory::make("glimagesink").build().map_err(|e| format!("glimagesink: {e}"))?;
    let overlay = gst::ElementFactory::make("textoverlay")
        .property("font-desc", "Sans 13")
        .property_from_str("valignment", "top")
        .property_from_str("halignment", "left")
        .property("shaded-background", true)
        .property("text", "")
        .build()
        .map_err(|e| format!("textoverlay: {e}"))?;
    playbin.set_property("video-sink", &sink);
    playbin.set_property("video-filter", &overlay);

    let file = canonical.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
    let player = Arc::new(Mutex::new(Player { playbin: playbin.clone(), overlay, show_stats: true, file }));

    // Keyboard input from the video window arrives as upstream navigation events.
    let sink_pad = sink.static_pad("sink").ok_or("glimagesink has no sink pad")?;
    let p2 = player.clone();
    let main_loop = gst::glib::MainLoop::new(None, false);
    let ml2 = main_loop.clone();
    sink_pad.add_probe(gst::PadProbeType::EVENT_UPSTREAM, move |_, info| {
        let Some(event) = info.event() else { return gst::PadProbeReturn::Ok };
        if let Ok(gst_video::NavigationEvent::KeyPress { key, .. }) = gst_video::NavigationEvent::parse(event) {
            let mut p = p2.lock().unwrap();
            match key.as_str() {
                "space" => p.toggle_pause(),
                "Left" => p.seek_by(-5),
                "Right" => p.seek_by(5),
                "Up" => p.volume(0.1),
                "Down" => p.volume(-0.1),
                "m" | "M" => {
                    let m: bool = p.playbin.property("mute");
                    p.playbin.set_property("mute", !m);
                },
                "s" | "S" => p.show_stats = !p.show_stats,
                "0" => {
                    let _ = p.playbin.seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT, gst::ClockTime::ZERO);
                },
                "q" | "Q" | "Escape" => ml2.quit(),
                _ => {},
            }
            p.update_overlay();
        }
        gst::PadProbeReturn::Ok
    });

    let bus = playbin.bus().ok_or("no bus")?;
    let ml3 = main_loop.clone();
    let p3 = player.clone();
    let _watch = bus
        .add_watch(move |_, msg| {
            match msg.view() {
                gst::MessageView::Eos(_) => {
                    // Loop like a desktop player's "repeat" would; Q quits.
                    let p = p3.lock().unwrap();
                    let _ = p.playbin.seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT, gst::ClockTime::ZERO);
                },
                gst::MessageView::Error(e) => {
                    eprintln!("tern-player: {} ({:?})", e.error(), e.debug());
                    ml3.quit();
                },
                gst::MessageView::Buffering(b) => {
                    let p = p3.lock().unwrap();
                    let _ = p.playbin.set_state(if b.percent() < 100 { gst::State::Paused } else { gst::State::Playing });
                },
                _ => {},
            }
            gst::glib::ControlFlow::Continue
        })
        .map_err(|e| e.to_string())?;

    let p4 = player.clone();
    gst::glib::timeout_add(Duration::from_millis(500), move || {
        p4.lock().unwrap().update_overlay();
        gst::glib::ControlFlow::Continue
    });

    // Optional auto-exit for scripted tests.
    if let Some(secs) = std::env::var("TERN_PLAYER_SECONDS").ok().and_then(|s| s.parse::<u64>().ok()) {
        let ml4 = main_loop.clone();
        let p5 = player.clone();
        gst::glib::timeout_add_once(Duration::from_secs(secs), move || {
            if let Some(p) = tern_media::snapshot().into_iter().find(|p| p.pipeline.starts_with("tern-player@")) {
                println!("{}", serde_json::to_string(&p).unwrap_or_default());
            }
            let _ = p5.lock().unwrap().playbin.set_state(gst::State::Null);
            ml4.quit();
        });
    }

    playbin.set_state(gst::State::Playing).map_err(|e| format!("cannot play: {e:?}"))?;
    main_loop.run();
    let _ = playbin.set_state(gst::State::Null);
    Ok(())
}

fn main() {
    tern_media::configure_bundled_gstreamer();
    // glimagesink needs a Cocoa run loop on the main thread on macOS.
    #[cfg(target_os = "macos")]
    let result = gst::macos_main(run);
    #[cfg(not(target_os = "macos"))]
    let result = run();
    if let Err(e) = result {
        eprintln!("tern-player: {e}");
        std::process::exit(1);
    }
}
