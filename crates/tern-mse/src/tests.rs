//! End-to-end tests of the MSE backend: real encoded segments are appended to a
//! `SourceBuffer` and played through `playbin3` + `msesrc` until EOS, counting the frames
//! that reach the video sink.

use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use gstreamer_app as gst_app;

use super::*;

const TIMEOUT: Duration = Duration::from_secs(20);

/// Run a `gst-launch`-style description ending in `appsink name=out` and return its bytes.
fn encode(desc: &str) -> Vec<u8> {
    init().unwrap();
    let pipeline = gst::parse::launch(&format!("{desc} ! appsink name=out sync=false"))
        .unwrap()
        .downcast::<gst::Pipeline>()
        .unwrap();
    let sink = pipeline.by_name("out").unwrap().downcast::<gst_app::AppSink>().unwrap();
    pipeline.set_state(gst::State::Playing).unwrap();
    let mut out = Vec::new();
    while let Ok(sample) = sink.pull_sample() {
        let buf = sample.buffer().unwrap().map_readable().unwrap();
        out.extend_from_slice(&buf);
    }
    pipeline.set_state(gst::State::Null).unwrap();
    assert!(!out.is_empty(), "encoder produced nothing: {desc}");
    out
}

fn webm_vp9(frames: u32) -> Vec<u8> {
    encode(&format!(
        "videotestsrc num-buffers={frames} ! video/x-raw,width=320,height=180,framerate=30/1 \
         ! vp9enc deadline=1 keyframe-max-dist=30 ! webmmux streamable=true"
    ))
}

fn webm_opus(secs: u32) -> Vec<u8> {
    encode(&format!(
        "audiotestsrc num-buffers={} samplesperbuffer=960 ! audio/x-raw,rate=48000,channels=2 \
         ! opusenc ! webmmux streamable=true",
        secs * 50
    ))
}

/// DASH-style fragmented MP4 (H.264 baseline). GStreamer's openh264enc is broken on the
/// Ubuntu test box, so this uses the ffmpeg CLI (libx264) when it is installed.
fn fmp4_h264(frames: u32) -> Option<Vec<u8>> {
    let dir = std::env::temp_dir().join(format!("tern-mse-{}", std::process::id()));
    std::fs::create_dir_all(&dir).ok()?;
    let out = dir.join("h264.mp4");
    let status = std::process::Command::new("ffmpeg")
        .args(["-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=320x180:rate=30"])
        .args(["-frames:v", &frames.to_string(), "-c:v", "libx264", "-profile:v", "baseline", "-g", "30"])
        .args(["-pix_fmt", "yuv420p", "-movflags", "frag_keyframe+empty_moov+default_base_moof", "-f", "mp4"])
        .arg(&out)
        .status()
        .ok()?;
    let data = status.success().then(|| std::fs::read(&out).ok()).flatten();
    let _ = std::fs::remove_dir_all(&dir);
    data
}

struct Player {
    playbin: gst::Element,
    frames: Arc<AtomicU32>,
}

impl Player {
    fn new() -> Self {
        init().unwrap();
        let playbin = gst::ElementFactory::make("playbin3").build().unwrap();
        let frames = Arc::new(AtomicU32::new(0));
        let sink = gst_app::AppSink::builder().sync(false).build();
        let f = frames.clone();
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |s| {
                    let _ = s.pull_sample();
                    f.fetch_add(1, Ordering::SeqCst);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        playbin.set_property("video-sink", &sink);
        let audio = gst::ElementFactory::make("fakesink").property("sync", false).build().unwrap();
        playbin.set_property("audio-sink", &audio);
        Self { playbin, frames }
    }

    fn set_state(&self, state: gst::State) {
        self.playbin.set_state(state).unwrap();
    }

    /// Wait for EOS; panics on a pipeline error.
    fn wait_eos(&self) {
        let bus = self.playbin.bus().unwrap();
        let end = Instant::now() + TIMEOUT;
        while Instant::now() < end {
            let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(100)) else { continue };
            match msg.view() {
                gst::MessageView::Eos(_) => return,
                gst::MessageView::Error(e) => panic!("pipeline error: {} ({:?})", e.error(), e.debug()),
                _ => {},
            }
        }
        panic!("no EOS within {TIMEOUT:?}; {} frames so far", self.frames.load(Ordering::SeqCst));
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.playbin.set_state(gst::State::Null);
    }
}

fn media_source() -> (MediaSource, Receiver<Event>) {
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    let ms = MediaSource::new(Arc::new(move |e| {
        let _ = tx.lock().unwrap().send(e);
    }))
    .unwrap();
    (ms, rx)
}

fn wait_for(rx: &Receiver<Event>, want: Event) -> Vec<Event> {
    let mut seen = Vec::new();
    let end = Instant::now() + TIMEOUT;
    while Instant::now() < end {
        if let Ok(e) = rx.recv_timeout(Duration::from_millis(50)) {
            seen.push(e);
            if e == want {
                return seen;
            }
        }
    }
    panic!("did not see {want:?}; saw {seen:?}");
}

/// Open a media source on a paused player (the spec's "attach to a media element").
fn open(player: &Player) -> (MediaSource, Receiver<Event>) {
    let (ms, rx) = media_source();
    assert_eq!(ms.ready_state(), ReadyState::Closed);
    ms.attach(&player.playbin);
    player.set_state(gst::State::Paused);
    wait_for(&rx, Event::SourceOpen);
    assert_eq!(ms.ready_state(), ReadyState::Open);
    (ms, rx)
}

/// Append `data` in `chunk`-byte pieces, one append at a time as the spec requires.
fn append_all(sb: &SourceBuffer, rx: &Receiver<Event>, data: &[u8], chunk: usize) {
    for piece in data.chunks(chunk) {
        sb.append(piece).unwrap();
        let seen = wait_for(rx, Event::UpdateEnd(sb.id()));
        assert!(!seen.contains(&Event::Error(sb.id())), "append error: {seen:?}");
        assert!(!sb.updating());
    }
}

fn approx(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol
}

#[test]
fn type_support_follows_installed_plugins() {
    assert!(is_type_supported("video/webm; codecs=\"vp9\""));
    assert!(is_type_supported("video/mp4; codecs=\"avc1.42E01E\""));
    assert!(is_type_supported("audio/webm; codecs=\"opus\""));
    assert!(!is_type_supported("video/x-tern-unknown"));
    assert!(!is_type_supported(""));
}

#[test]
fn closed_source_rejects_buffers_with_invalid_state() {
    let (ms, _rx) = media_source();
    let err = ms.add_source_buffer("video/webm; codecs=\"vp9\"").err().unwrap();
    assert_eq!(err.dom_name(), "InvalidStateError", "{err}");
    assert_eq!(ms.add_source_buffer("").err().unwrap().dom_name(), "TypeError");
    assert!(ms.duration().is_nan());
}

#[test]
fn unsupported_type_is_not_supported_error() {
    let player = Player::new();
    let (ms, _rx) = open(&player);
    let err = ms.add_source_buffer("video/x-tern-unknown").err().unwrap();
    assert_eq!(err.dom_name(), "NotSupportedError", "{err}");
}

#[test]
fn webm_vp9_appended_in_chunks_plays_to_the_end() {
    let data = webm_vp9(90);
    let player = Player::new();
    let (ms, rx) = open(&player);
    let sb = ms.add_source_buffer("video/webm; codecs=\"vp9\"").unwrap();
    assert_eq!(ms.source_buffer_count(), 1);
    append_all(&sb, &rx, &data, 7919);
    let ranges = sb.buffered().unwrap();
    assert_eq!(ranges.len(), 1, "{ranges:?}");
    assert!(approx(ranges[0].0, 0.0, 0.05) && approx(ranges[0].1, 3.0, 0.1), "{ranges:?}");
    ms.end_of_stream(EndOfStream::Complete).unwrap();
    wait_for(&rx, Event::SourceEnded);
    assert_eq!(ms.ready_state(), ReadyState::Ended);
    assert!(approx(ms.duration(), 3.0, 0.1), "endOfStream sets duration from buffered: {}", ms.duration());
    player.set_state(gst::State::Playing);
    player.wait_eos();
    let frames = player.frames.load(Ordering::SeqCst);
    assert!((88..=90).contains(&frames), "decoded {frames} of 90 frames");
}

#[test]
fn fragmented_mp4_h264_plays_to_the_end() {
    let Some(data) = fmp4_h264(60) else {
        eprintln!("skipped: ffmpeg with libx264 is not installed");
        return;
    };
    let player = Player::new();
    let (ms, rx) = open(&player);
    let sb = ms.add_source_buffer("video/mp4; codecs=\"avc1.42C01E\"").unwrap();
    append_all(&sb, &rx, &data, 4096);
    let ranges = sb.buffered().unwrap();
    assert!(!ranges.is_empty() && approx(ranges.last().unwrap().1, 2.0, 0.1), "{ranges:?}");
    ms.end_of_stream(EndOfStream::Complete).unwrap();
    player.set_state(gst::State::Playing);
    player.wait_eos();
    let frames = player.frames.load(Ordering::SeqCst);
    assert!((58..=60).contains(&frames), "decoded {frames} of 60 frames");
}

#[test]
// Known upstream bug on macOS (GStreamer 1.28.9 libgstmse): tearing down a two-track msesrc
// deadlocks (main thread in gst_mse_src_detach -> g_mutex_lock while an append pipeline
// re-processes an init segment in gst_mse_src_emit_streams -> g_mutex_lock). Playback itself
// completes (60/60 frames). Run with `--ignored` to re-check after a GStreamer update.
#[cfg_attr(target_os = "macos", ignore = "upstream libgstmse teardown deadlock on macOS, see docs/mse-plan.md")]
fn separate_audio_and_video_buffers_play_together() {
    let video = webm_vp9(60);
    let audio = webm_opus(2);
    let player = Player::new();
    let (ms, rx) = open(&player);
    let vsb = ms.add_source_buffer("video/webm; codecs=\"vp9\"").unwrap();
    let asb = ms.add_source_buffer("audio/webm; codecs=\"opus\"").unwrap();
    assert_ne!(vsb.id(), asb.id());
    append_all(&vsb, &rx, &video, 65536);
    append_all(&asb, &rx, &audio, 65536);
    assert!(!asb.buffered().unwrap().is_empty());
    ms.end_of_stream(EndOfStream::Complete).unwrap();
    player.set_state(gst::State::Playing);
    player.wait_eos();
    let frames = player.frames.load(Ordering::SeqCst);
    assert!((58..=60).contains(&frames), "decoded {frames} of 60 frames");
}

#[test]
fn sequence_mode_places_appends_back_to_back() {
    let clip = webm_vp9(60); // 2 s, keyframe every second
    let player = Player::new();
    let (ms, rx) = open(&player);
    let sb = ms.add_source_buffer("video/webm; codecs=\"vp9\"").unwrap();
    sb.set_mode(AppendMode::Sequence).unwrap();
    assert_eq!(sb.mode(), AppendMode::Sequence);
    append_all(&sb, &rx, &clip, clip.len());
    append_all(&sb, &rx, &clip, clip.len());
    let ranges = sb.buffered().unwrap();
    assert_eq!(ranges.len(), 1, "two sequential appends form one range: {ranges:?}");
    assert!(approx(ranges[0].1, 4.0, 0.1), "{ranges:?}");

    // `gst_source_buffer_remove` is an empty stub upstream (1.24 through 1.28): the call and
    // its events succeed but nothing is removed. Tern's patched library removes the range up
    // to the next key frame (~1.0 s; sequence mode places it at 0.99999999 s).
    sb.remove(0.0, 0.9).unwrap();
    let seen = wait_for(&rx, Event::UpdateEnd(sb.id()));
    assert!(seen.contains(&Event::UpdateStart(sb.id())) && seen.contains(&Event::Update(sb.id())));
    let ranges = sb.buffered().unwrap();
    if patched_library() {
        assert!(approx(ranges[0].0, 1.0, 0.05), "patched remove(0, 0.9): {ranges:?}");
    } else {
        assert!(approx(ranges[0].0, 0.0, 0.05), "upstream remove() now works; update docs/mse-plan.md: {ranges:?}");
        assert_eq!(sb.set_timestamp_offset(-1.0).err().unwrap().dom_name(), "NotSupportedError");
    }
    assert_eq!(sb.set_timestamp_offset(f64::NAN).err().unwrap().dom_name(), "TypeError");
    assert_eq!(sb.remove(2.0, 1.0).err().unwrap().dom_name(), "TypeError");
    assert_eq!(ms.set_duration(f64::NAN).err().unwrap().dom_name(), "TypeError");
}

#[test]
fn type_strings_parse_like_the_spec() {
    assert_eq!(
        parse_type("video/mp4; codecs=\"avc1.42E01E, mp4a.40.2\""),
        Some(MediaType { container: "video/mp4".into(), codecs: vec!["avc1.42E01E".into(), "mp4a.40.2".into()] })
    );
    assert_eq!(parse_type("Audio/WebM").unwrap().container, "audio/webm");
    assert_eq!(parse_type("garbage"), None);
    assert!(!is_type_supported("audio/webm; codecs=\"vp9\""), "video codec in an audio type");
    assert!(!is_type_supported("video/webm; codecs=\"avc1.42E01E\""), "H.264 is not a WebM codec");
    assert!(!is_type_supported("video/mp4; codecs=\"ec-3\""), "unknown codec");
    assert!(is_type_supported("video/mp4"), "container alone");
    assert!(is_type_supported("video/mp4; codecs=\"avc1.42E01E, mp4a.40.2\""));
}

#[test]
fn update_events_follow_the_spec_order_and_buffered_is_current_at_updateend() {
    let data = webm_vp9(60);
    let player = Player::new();
    let (ms, rx) = open(&player);
    let sb = ms.add_source_buffer("video/webm; codecs=\"vp9\"").unwrap();
    sb.append(&data).unwrap();
    assert!(sb.updating(), "updating is set synchronously by appendBuffer");
    let err = sb.append(&data).err().expect("appending while updating must fail");
    assert_eq!(err.dom_name(), "InvalidStateError");
    let seen = wait_for(&rx, Event::UpdateEnd(sb.id()));
    let id = sb.id();
    assert_eq!(seen, [Event::UpdateStart(id), Event::Update(id), Event::UpdateEnd(id)]);
    assert!(!sb.updating());
    // The point of Tern's settle step: buffered is complete when updateend is seen.
    let ranges = sb.buffered().unwrap();
    assert!(!ranges.is_empty() && approx(ranges[0].1, 2.0, 0.1), "{ranges:?}");
}

/// Unparseable data: upstream ends the stream with a decode error and emits `error` and
/// `sourceended`; Tern ends the pending update with `updateend` (its own `update-end` fired
/// before parsing and is dropped). Order differs slightly from the spec (sourceended may come
/// before updateend).
#[test]
fn garbage_data_reports_an_append_error() {
    let player = Player::new();
    let (ms, rx) = open(&player);
    let sb = ms.add_source_buffer("video/webm; codecs=\"vp9\"").unwrap();
    // Enough junk for typefind to give up.
    sb.append(&vec![0x42u8; 1 << 20]).unwrap();
    let id = sb.id();
    let mut seen = wait_for(&rx, Event::UpdateEnd(id));
    if !seen.contains(&Event::SourceEnded) {
        seen.extend(wait_for(&rx, Event::SourceEnded));
    }
    let pos = |e| seen.iter().position(|x| *x == e);
    assert!(pos(Event::Error(id)).is_some(), "{seen:?}");
    assert!(pos(Event::Error(id)) < pos(Event::UpdateEnd(id)), "{seen:?}");
    assert!(!seen.contains(&Event::Update(id)), "no update event after an error: {seen:?}");
    assert!(sb.buffered().unwrap().is_empty());
    assert_eq!(ms.ready_state(), ReadyState::Ended);
}

/// The tests below need Tern's patched libgstmse (`third_party/gstmse/build.sh`, then
/// `LD_LIBRARY_PATH=third_party/gstmse/build` on Linux or `DYLD_LIBRARY_PATH` on macOS); with
/// a distribution's library they only check that the unsupported paths fail cleanly.
fn need_patched(test: &str) -> bool {
    if !patched_library() {
        eprintln!("{test}: skipped, the loaded libgstmse is not Tern's patched build");
    }
    patched_library()
}

fn webm_vp8(frames: u32) -> Vec<u8> {
    encode(&format!(
        "videotestsrc num-buffers={frames} pattern=ball ! video/x-raw,width=320,height=180,framerate=30/1 \
         ! vp8enc deadline=1 keyframe-max-dist=30 ! webmmux streamable=true"
    ))
}

#[test]
fn remove_takes_exactly_the_range_and_its_dependent_frames() {
    let clip = webm_vp9(90); // 3 s, key frame every second
    let player = Player::new();
    let (ms, rx) = open(&player);
    let sb = ms.add_source_buffer("video/webm; codecs=\"vp9\"").unwrap();
    append_all(&sb, &rx, &clip, clip.len());
    if !need_patched("remove_takes_exactly_the_range") {
        return;
    }
    // Inside a coded frame group: frames presented in [0.5, 1.5) go, and so do the frames
    // after them up to the next key frame (2.0); [0, 0.5) keeps its key frame and stays.
    sb.remove(0.5, 1.5).unwrap();
    wait_for(&rx, Event::UpdateEnd(sb.id()));
    let r = sb.buffered().unwrap();
    assert_eq!(r.len(), 2, "{r:?}");
    assert!(approx(r[0].0, 0.0, 0.01) && approx(r[0].1, 0.5, 0.04), "{r:?}");
    assert!(approx(r[1].0, 2.0, 0.01) && approx(r[1].1, 3.0, 0.04), "{r:?}");
    // Up to a key frame: exact.
    sb.remove(2.0, 2.5).unwrap();
    wait_for(&rx, Event::UpdateEnd(sb.id()));
    let r = sb.buffered().unwrap();
    assert!(approx(r.last().unwrap().0, 0.0, 0.01) && approx(r.last().unwrap().1, 0.5, 0.04), "to end of GOP: {r:?}");
    sb.remove(0.0, f64::INFINITY).unwrap();
    wait_for(&rx, Event::UpdateEnd(sb.id()));
    assert_eq!(sb.buffered().unwrap(), vec![]);
}

#[test]
fn timestamp_offset_moves_appends_in_segments_mode_including_negative() {
    let clip = webm_vp9(60); // 2 s
    let player = Player::new();
    let (ms, rx) = open(&player);
    let sb = ms.add_source_buffer("video/webm; codecs=\"vp9\"").unwrap();
    assert_eq!(sb.mode(), AppendMode::Segments);
    if !need_patched("timestamp_offset_moves_appends") {
        assert_eq!(sb.set_timestamp_offset(-1.0).err().unwrap().dom_name(), "NotSupportedError");
        return;
    }
    sb.set_timestamp_offset(5.0).unwrap();
    append_all(&sb, &rx, &clip, clip.len());
    let r = sb.buffered().unwrap();
    assert!(approx(r[0].0, 5.0, 0.01) && approx(r[0].1, 7.0, 0.04), "+5 s: {r:?}");
    // Negative: frames before 0 are dropped, and the frames depending on them up to the next
    // key frame (1.0 - 1.0 = 0.0 here, so nothing more).
    sb.remove(0.0, f64::INFINITY).unwrap();
    wait_for(&rx, Event::UpdateEnd(sb.id()));
    sb.set_timestamp_offset(-1.0).unwrap();
    assert_eq!(sb.timestamp_offset(), -1.0);
    append_all(&sb, &rx, &clip, clip.len());
    let r = sb.buffered().unwrap();
    assert_eq!(r.len(), 1, "{r:?}");
    assert!(approx(r[0].0, 0.0, 0.01) && approx(r[0].1, 1.0, 0.04), "-1 s: {r:?}");
    // -0.5 s: the first group loses its key frame, so all of it goes; 1.0 s becomes 0.5 s.
    sb.remove(0.0, f64::INFINITY).unwrap();
    wait_for(&rx, Event::UpdateEnd(sb.id()));
    sb.set_timestamp_offset(-0.5).unwrap();
    append_all(&sb, &rx, &clip, clip.len());
    let r = sb.buffered().unwrap();
    assert!(approx(r[0].0, 0.5, 0.01) && approx(r[0].1, 1.5, 0.04), "-0.5 s: {r:?}");
}

#[test]
fn change_type_switches_codec_and_plays_both_parts() {
    let vp9 = webm_vp9(60);
    let vp8 = webm_vp8(60);
    let player = Player::new();
    let (ms, rx) = open(&player);
    let sb = ms.add_source_buffer("video/webm; codecs=\"vp9\"").unwrap();
    append_all(&sb, &rx, &vp9, 65536);
    assert_eq!(sb.change_type("").err().unwrap().dom_name(), "TypeError");
    assert_eq!(sb.change_type("video/x-tern-unknown").err().unwrap().dom_name(), "NotSupportedError");
    sb.change_type("video/webm; codecs=\"vp9\"").unwrap(); // same type: always fine
    if !need_patched("change_type_switches_codec") {
        assert_eq!(sb.change_type("video/webm; codecs=\"vp8\"").err().unwrap().dom_name(), "NotSupportedError");
        return;
    }
    sb.change_type("video/webm; codecs=\"vp8\"").unwrap();
    assert_eq!(sb.content_type(), "video/webm; codecs=\"vp8\"");
    sb.set_timestamp_offset(2.0).unwrap();
    append_all(&sb, &rx, &vp8, 65536);
    let r = sb.buffered().unwrap();
    assert_eq!(r.len(), 1, "VP8 continues the VP9 range: {r:?}");
    assert!(approx(r[0].0, 0.0, 0.01) && approx(r[0].1, 4.0, 0.05), "{r:?}");
    ms.end_of_stream(EndOfStream::Complete).unwrap();
    player.set_state(gst::State::Playing);
    player.wait_eos();
    let frames = player.frames.load(Ordering::SeqCst);
    assert!((116..=120).contains(&frames), "decoded {frames} of 120 frames across the codec switch");
}

#[test]
fn change_type_switches_container_from_webm_to_mp4() {
    let Some(h264) = fmp4_h264(60) else {
        eprintln!("skipped: ffmpeg with libx264 is not installed");
        return;
    };
    let vp9 = webm_vp9(60);
    let player = Player::new();
    let (ms, rx) = open(&player);
    let sb = ms.add_source_buffer("video/webm; codecs=\"vp9\"").unwrap();
    append_all(&sb, &rx, &vp9, 65536);
    if !need_patched("change_type_switches_container") {
        return;
    }
    sb.change_type("video/mp4; codecs=\"avc1.42C01E\"").unwrap();
    sb.set_timestamp_offset(2.0).unwrap();
    append_all(&sb, &rx, &h264, 4096);
    let r = sb.buffered().unwrap();
    assert!(approx(r[0].0, 0.0, 0.01) && approx(r.last().unwrap().1, 4.0, 0.1), "{r:?}");
    ms.end_of_stream(EndOfStream::Complete).unwrap();
    player.set_state(gst::State::Playing);
    player.wait_eos();
    let frames = player.frames.load(Ordering::SeqCst);
    assert!((116..=120).contains(&frames), "decoded {frames} of 120 frames across WebM -> MP4");
}
