//! Tern media telemetry and decoder policy.
//!
//! Servo builds its playback pipelines internally (`gstreamer_play` / `playbin3`). Instead of
//! forking that backend, Tern installs an in-process GStreamer **tracer**. GStreamer calls it
//! for every pipeline in the process, so it can observe, without changing data flow:
//!
//! * which decoder element was autoplugged for each stream, its klass (GStreamer marks hardware
//!   decoders with `Hardware`) and the memory type it outputs (system vs GPU memory);
//! * decoded frames vs frames delivered to the video sink, frames that reached the sink late,
//!   QoS drop reports, buffering level and rebuffer events, and time to first frame.
//!
//! Everything reported here is observed, not assumed: a decoder only counts as hardware if
//! GStreamer's own metadata says so *and* it actually produced frames.

mod tracer;

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use gstreamer as gst;
use gstreamer::prelude::*;
use serde::{Deserialize, Serialize};

pub use tracer::install;

pub mod relay;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DecoderInfo {
    pub element: String,
    pub factory: String,
    pub klass: String,
    /// GStreamer classifies the element as a hardware decoder.
    pub hardware: bool,
    /// Human-readable decoder family (VideoToolbox, FFmpeg/libav, dav1d, …).
    pub family: String,
    /// Caps the decoder negotiated on its output, e.g. `video/x-raw(memory:GLMemory), format=NV12…`.
    pub output_caps: String,
    pub frames_out: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PipelineStats {
    pub pipeline: String,
    #[serde(skip)]
    pub created: Option<Instant>,
    pub decoders: Vec<DecoderInfo>,
    pub video_caps_at_sink: String,
    pub frames_at_sink: u64,
    pub late_frames: u64,
    pub max_lateness_ms: f64,
    pub qos_dropped: u64,
    pub qos_processed: u64,
    pub buffering_percent: i32,
    pub rebuffer_events: u32,
    pub first_frame_ms: Option<f64>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    /// Frame rate measured at the video sink over the last second.
    pub sink_fps: f64,
    /// Rendered a frame within the last 2 seconds.
    pub active: bool,
    /// Milliseconds since this pipeline was first seen.
    pub age_ms: f64,
    #[serde(skip)]
    pub(crate) last_frame: Option<Instant>,
    /// The one video sink pad whose buffers are counted (some pipelines have several).
    #[serde(skip)]
    pub(crate) video_sink_pad: Option<usize>,
    #[serde(skip)]
    fps_window: Vec<Instant>,
    #[serde(skip)]
    was_buffering: bool,
}

#[derive(Default)]
pub(crate) struct State {
    pub pipelines: HashMap<String, PipelineStats>,
    /// pad pointer -> (pipeline, role)
    pub pads: HashMap<usize, (String, PadRole)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PadRole {
    DecoderSrc(usize),
    VideoSink,
    OtherSink,
}

pub(crate) fn state() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// A copy of all pipelines observed so far.
pub fn snapshot() -> Vec<PipelineStats> {
    let s = state().lock().unwrap();
    // Only pipelines that decoded or rendered something (sub-bins also show up by name).
    let mut v: Vec<_> = s
        .pipelines
        .values()
        .filter(|p| !p.decoders.is_empty() || p.frames_at_sink > 0 || !p.errors.is_empty())
        .cloned()
        .map(|mut p| {
            p.active = p.last_frame.is_some_and(|t| t.elapsed().as_secs_f64() < 2.0);
            if !p.active {
                p.sink_fps = 0.0;
            }
            p.age_ms = p.created.map(|c| c.elapsed().as_secs_f64() * 1000.0).unwrap_or(0.0);
            p
        })
        .collect();
    // Oldest first, so the newest player is last.
    v.sort_by(|a, b| b.age_ms.partial_cmp(&a.age_ms).unwrap_or(std::cmp::Ordering::Equal));
    v
}

pub fn reset() {
    let mut s = state().lock().unwrap();
    s.pipelines.clear();
    s.pads.clear();
}

/// `vtdec` is classed as Hardware but may fall back to VideoToolbox's software path, so only
/// factories that *require* hardware count.
pub(crate) fn is_verified_hw(factory: &str, klass: &str) -> bool {
    klass.contains("Hardware") && factory != "vtdec"
}

pub(crate) fn family_of(factory: &str) -> &'static str {
    match factory {
        "vtdec_hw" => "VideoToolbox (hardware)",
        "vtdec" => "VideoToolbox (hardware or software)",
        f if f.starts_with("avdec_") => "FFmpeg/libav (software)",
        f if f.starts_with("d3d11") || f.starts_with("d3d12") => "Direct3D",
        f if f.starts_with("dxva") => "DXVA",
        f if f.starts_with("va") => "VA-API",
        f if f.starts_with("nv") => "NVDEC",
        "dav1ddec" => "dav1d (software)",
        "av1dec" | "aomdec" => "libaom (software)",
        "vp8dec" | "vp9dec" => "libvpx (software)",
        "opusdec" => "libopus",
        "vorbisdec" => "libvorbis",
        "flacdec" => "libFLAC",
        "atdec" => "AudioToolbox",
        "faad" => "FAAD2",
        _ => "other",
    }
}

/// A decoder that GStreamer can autoplug for a codec, with its rank.
#[derive(Clone, Debug, Serialize)]
pub struct DecoderCandidate {
    pub factory: String,
    pub rank: i32,
    pub hardware: bool,
    pub family: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct CodecSupport {
    pub codec: &'static str,
    pub caps: &'static str,
    /// Candidates in the order decodebin3 would try them (highest rank first).
    pub decoders: Vec<DecoderCandidate>,
}

pub const CODECS: &[(&str, &str)] = &[
    ("H.264", "video/x-h264"),
    ("HEVC", "video/x-h265"),
    ("VP8", "video/x-vp8"),
    ("VP9", "video/x-vp9"),
    ("AV1", "video/x-av1"),
    ("AAC", "audio/mpeg, mpegversion=(int)4"),
    ("MP3", "audio/mpeg, mpegversion=(int)1, layer=(int)3"),
    ("Opus", "audio/x-opus"),
    ("Vorbis", "audio/x-vorbis"),
    ("FLAC", "audio/x-flac"),
];

/// Which decoders the GStreamer registry offers for each codec (registry metadata only; use
/// the playback benchmark to confirm a decoder actually works).
pub fn decoder_inventory() -> Vec<CodecSupport> {
    let registry = gst::Registry::get();
    let factories = gst::ElementFactory::factories_with_type(
        gst::ElementFactoryType::DECODER,
        gst::Rank::MARGINAL,
    );
    CODECS
        .iter()
        .map(|(codec, caps)| {
            let wanted = gst::Caps::from_str_or_any(caps);
            let mut decoders: Vec<DecoderCandidate> = factories
                .iter()
                .filter(|f| f.can_sink_any_caps(&wanted))
                .map(|f| {
                    let klass = f.metadata(gst::ELEMENT_METADATA_KLASS).unwrap_or_default();
                    let name = f.name().to_string();
                    DecoderCandidate {
                        rank: f.rank().into_glib(),
                        hardware: is_verified_hw(&name, &klass),
                        family: family_of(&name).to_owned(),
                        factory: name,
                    }
                })
                .collect();
            decoders.sort_by(|a, b| b.rank.cmp(&a.rank).then(a.factory.cmp(&b.factory)));
            let _ = &registry;
            CodecSupport { codec, caps, decoders }
        })
        .collect()
}

trait CapsExt {
    fn from_str_or_any(s: &str) -> gst::Caps;
}
impl CapsExt for gst::Caps {
    fn from_str_or_any(s: &str) -> gst::Caps {
        s.parse().unwrap_or_else(|_| gst::Caps::new_any())
    }
}

use gstreamer::glib::translate::IntoGlib;

/// Decoder preference policy. Only ranks are changed; GStreamer still falls back to the next
/// candidate if the preferred decoder rejects a stream (e.g. a profile VideoToolbox can't do).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecoderPolicy {
    /// Leave GStreamer's default ranks untouched.
    Default,
    /// Prefer hardware decoders, then dav1d for AV1, then FFmpeg/libav.
    PreferHardware,
    /// Never use hardware decoders (debugging / comparison).
    SoftwareOnly,
}

/// Apply a decoder policy to the process-wide registry. Returns the changes made.
pub fn apply_policy(policy: DecoderPolicy) -> Vec<String> {
    let mut changes = Vec::new();
    if policy == DecoderPolicy::Default {
        return changes;
    }
    let factories = gst::ElementFactory::factories_with_type(gst::ElementFactoryType::DECODER, gst::Rank::NONE);
    for f in factories {
        let klass = f.metadata(gst::ELEMENT_METADATA_KLASS).unwrap_or_default();
        let name = f.name().to_string();
        let hw = klass.contains("Hardware");
        let new_rank = match policy {
            DecoderPolicy::PreferHardware if hw && klass.contains("Video") => Some(gst::Rank::PRIMARY + 10),
            DecoderPolicy::PreferHardware if name == "dav1ddec" => Some(gst::Rank::PRIMARY + 5),
            DecoderPolicy::SoftwareOnly if hw => Some(gst::Rank::NONE),
            _ => None,
        };
        if let Some(rank) = new_rank {
            if f.rank() != rank {
                changes.push(format!("{name}: {} -> {}", f.rank().into_glib(), rank.into_glib()));
                f.set_rank(rank);
            }
        }
    }
    changes
}

pub fn gstreamer_version() -> String {
    gst::version_string().to_string()
}

/// When running from a `Tern.app` bundle, point GStreamer at the bundled plugins, scanner and
/// a per-user registry cache instead of any system installation. Must run before GStreamer is
/// initialised (i.e. first thing in `main`). Returns true when a bundle layout was detected.
pub fn configure_bundled_gstreamer() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let Some(macos_dir) = exe.parent() else { return false };
    if !macos_dir.ends_with("Contents/MacOS") {
        return false;
    }
    let contents = macos_dir.parent().unwrap_or(macos_dir);
    let plugins = macos_dir.join("lib");
    if !plugins.is_dir() {
        return false;
    }
    let cache = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Library/Caches/Tern");
    let _ = std::fs::create_dir_all(&cache);
    // SAFETY: called at the very start of main, before any other thread exists.
    unsafe {
        std::env::set_var("GST_PLUGIN_SYSTEM_PATH_1_0", &plugins);
        std::env::set_var("GST_PLUGIN_PATH_1_0", "");
        std::env::set_var("GST_PLUGIN_SCANNER_1_0", contents.join("Helpers/gst-plugin-scanner"));
        std::env::set_var("GST_REGISTRY_1_0", cache.join("gstreamer-registry.bin"));
    }
    true
}

/// Development builds (not inside `Tern.app`): load Tern's patched GStreamer MSE library
/// (`third_party/gstmse/build`) instead of Homebrew's, like the app bundle does, so media and
/// compatibility results from `target/release/tern` match the shipped build. Both the binary and
/// GStreamer's `msesrc` plugin reference `libgstmse-1.0.0.dylib` by absolute Homebrew path;
/// `DYLD_LIBRARY_PATH` overrides by file name, and must be set before the process starts, so this
/// re-executes the binary once. Content processes inherit the variable. Returns only when no
/// re-exec happened (bundle, already set, or the patched library is missing — then it warns).
#[cfg(target_os = "macos")]
pub fn use_patched_media_libraries_in_dev_builds() {
    const MARK: &str = "TERN_DEV_MEDIA_LIBS";
    if std::env::var_os(MARK).is_some() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    if exe.parent().is_some_and(|d| d.ends_with("Contents/MacOS")) {
        return;
    }
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../third_party/gstmse/build");
    if !dir.join("libgstmse-1.0.0.dylib").is_file() {
        eprintln!(
            "tern: WARNING: patched libgstmse not built (third_party/gstmse/build.sh); this development \
             build uses Homebrew's, so MSE/YouTube results are not representative"
        );
        return;
    }
    let dir = dir.canonicalize().unwrap_or(dir);
    let mut path = std::ffi::OsString::from(dir.as_os_str());
    if let Some(old) = std::env::var_os("DYLD_LIBRARY_PATH") {
        path.push(":");
        path.push(old);
    }
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(&exe)
        .args(std::env::args_os().skip(1))
        .env("DYLD_LIBRARY_PATH", path)
        .env(MARK, "1")
        .exec();
    eprintln!("tern: could not re-execute with the patched media libraries: {err}");
}

#[cfg(not(target_os = "macos"))]
pub fn use_patched_media_libraries_in_dev_builds() {}

/// Ensure GStreamer is initialised (Servo does this too; calling it twice is harmless).
pub fn init() -> Result<(), String> {
    gst::init().map_err(|e| e.to_string())
}

/// The object's name, or `None` while it is still being constructed. GStreamer elements can
/// add children from their instance-init function, before a name is assigned; the safe
/// `name()` binding assumes non-NULL and would crash (`strlen(NULL)`), so read it via FFI.
pub(crate) fn object_name(obj: &impl IsA<gst::Object>) -> Option<String> {
    use gstreamer::glib::translate::{FromGlibPtrFull, ToGlibPtr};
    unsafe {
        let ptr = gst::ffi::gst_object_get_name(obj.as_ref().to_glib_none().0);
        if ptr.is_null() {
            None
        } else {
            Some(gstreamer::glib::GString::from_glib_full(ptr).to_string())
        }
    }
}

/// A key for the top-level bin (the pipeline) containing `obj`: its name plus its address,
/// because Servo names every player pipeline `playbin3`.
pub(crate) fn root_name(obj: &impl IsA<gst::Object>) -> Option<String> {
    let mut cur: gst::Object = obj.clone().upcast();
    while let Some(parent) = cur.parent() {
        cur = parent;
    }
    let name = object_name(&cur)?;
    Some(format!("{name}@{:x}", cur.as_ptr() as usize))
}

pub(crate) fn record_frame(stats: &mut PipelineStats) {
    let now = Instant::now();
    stats.frames_at_sink += 1;
    stats.last_frame = Some(now);
    if stats.first_frame_ms.is_none() {
        if let Some(c) = stats.created {
            stats.first_frame_ms = Some(c.elapsed().as_secs_f64() * 1000.0);
        }
    }
    stats.fps_window.push(now);
    stats.fps_window.retain(|t| now.duration_since(*t).as_secs_f64() <= 1.0);
    stats.sink_fps = stats.fps_window.len() as f64;
}

pub(crate) fn record_buffering(stats: &mut PipelineStats, percent: i32) {
    stats.buffering_percent = percent;
    if percent < 100 && !stats.was_buffering && stats.frames_at_sink > 0 {
        stats.rebuffer_events += 1;
    }
    stats.was_buffering = percent < 100;
}
