//! Media Source Extensions backend for Tern, on GStreamer's MSE library (GStreamer >= 1.24,
//! `libgstmse`: `GstMediaSource`, `GstSourceBuffer`, `msesrc`).
//!
//! This is the layer Servo's DOM objects (`MediaSource`, `SourceBuffer`, see
//! `docs/mse-plan.md`) are meant to drive. It is shaped after the spec rather than after
//! GStreamer:
//!
//! * [`MediaSource`] has the spec's ready states, `duration`, `endOfStream()` and
//!   `isTypeSupported()`, and reports `sourceopen` / `sourceended` / `sourceclose`.
//! * [`SourceBuffer`] has `appendBuffer()`, `remove()`, `abort()`, `buffered`, `mode`,
//!   `timestampOffset` and `updating`, and reports `updatestart` / `update` / `updateend` /
//!   `error` / `abort`.
//! * Errors carry the DOMException name the spec requires ([`MseError::dom_name`]).
//! * Every event goes to one callback, from GStreamer threads; the DOM layer queues a task on
//!   the media element's event loop for each.
//!
//! A media source is played by pointing a `playbin3` (Servo's player is `gst_play`, which
//! wraps one) at `mse://` and handing it the source with [`MediaSource::attach`].

use std::ffi::{CStr, CString, c_int};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};
use std::sync::{Arc, Mutex};

use gstreamer as gst;
use gstreamer::glib;
use gstreamer::glib::translate::{FromGlibPtrFull, FromGlibPtrNone, IntoGlibPtr};
use gstreamer::prelude::*;

mod ffi;

/// Errors with the DOMException each maps to in the MSE spec.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MseError {
    InvalidState(String),
    Type(String),
    NotSupported(String),
    NotFound(String),
    QuotaExceeded(String),
    Other(String),
}

impl MseError {
    /// The DOMException name (or "TypeError") a page should see.
    pub fn dom_name(&self) -> &'static str {
        match self {
            MseError::InvalidState(_) => "InvalidStateError",
            MseError::Type(_) => "TypeError",
            MseError::NotSupported(_) => "NotSupportedError",
            MseError::NotFound(_) => "NotFoundError",
            MseError::QuotaExceeded(_) => "QuotaExceededError",
            MseError::Other(_) => "InvalidStateError",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            MseError::InvalidState(m)
            | MseError::Type(m)
            | MseError::NotSupported(m)
            | MseError::NotFound(m)
            | MseError::QuotaExceeded(m)
            | MseError::Other(m) => m,
        }
    }

    /// Take ownership of a `GError` from the MSE library.
    unsafe fn from_gerror(err: *mut glib::ffi::GError) -> Self {
        let (domain, code) = unsafe { ((*err).domain, (*err).code) };
        let e = unsafe { glib::Error::from_glib_full(err) };
        let msg = e.message().to_owned();
        if domain != unsafe { ffi::gst_media_source_error_quark() } {
            return MseError::Other(msg);
        }
        match code {
            ffi::ERROR_INVALID_STATE => MseError::InvalidState(msg),
            ffi::ERROR_TYPE => MseError::Type(msg),
            ffi::ERROR_NOT_SUPPORTED => MseError::NotSupported(msg),
            ffi::ERROR_NOT_FOUND => MseError::NotFound(msg),
            ffi::ERROR_QUOTA_EXCEEDED => MseError::QuotaExceeded(msg),
            _ => MseError::Other(msg),
        }
    }
}

impl std::fmt::Display for MseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.dom_name(), self.message())
    }
}

impl std::error::Error for MseError {}

/// Call an MSE function that reports failure through a `GError` out-parameter.
fn check(f: impl FnOnce(*mut *mut glib::ffi::GError) -> glib::ffi::gboolean) -> Result<(), MseError> {
    let mut err = std::ptr::null_mut();
    let ok = f(&mut err);
    if !err.is_null() {
        return Err(unsafe { MseError::from_gerror(err) });
    }
    if ok == glib::ffi::GFALSE {
        return Err(MseError::Other("operation failed".into()));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadyState {
    Closed,
    Open,
    Ended,
}

/// `endOfStream(error)` argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndOfStream {
    /// `endOfStream()`: all data appended.
    Complete,
    /// `endOfStream("network")`.
    Network,
    /// `endOfStream("decode")`.
    Decode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppendMode {
    Segments,
    Sequence,
}

/// Identifies a [`SourceBuffer`] within its [`MediaSource`].
pub type SourceBufferId = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    SourceOpen,
    SourceEnded,
    SourceClose,
    UpdateStart(SourceBufferId),
    Update(SourceBufferId),
    UpdateEnd(SourceBufferId),
    Error(SourceBufferId),
    Abort(SourceBufferId),
}

pub type EventSink = Arc<dyn Fn(Event) + Send + Sync>;

/// Ensure GStreamer is initialised (Servo does this too; calling twice is harmless).
pub fn init() -> Result<(), MseError> {
    gst::init().map_err(|e| MseError::Other(e.to_string()))
}

/// Whether the loaded libgstmse is Tern's patched build (`third_party/gstmse`), which has a
/// working `remove()`, signed `timestampOffset` and `changeType()`.
pub fn patched_library() -> bool {
    let all = ffi::FEATURE_REMOVE | ffi::FEATURE_SIGNED_TIMESTAMP_OFFSET | ffi::FEATURE_CHANGE_TYPE;
    ffi::extensions().features & all == all
}

/// `MediaSource.isTypeSupported(type)`.
///
/// Not delegated to `gst_media_source_is_type_supported`: upstream (1.24 through 1.28) accepts
/// a type if *any* demuxer, decoder, parser **or sink** can take its caps, and sinks such as
/// `fakesink` take `ANY`, so it answers yes to everything. Tern follows the MSE byte stream
/// format registry instead: a known container with a GStreamer demuxer/parser, and an
/// installed decoder for every codec listed.
pub fn is_type_supported(mime: &str) -> bool {
    if init().is_err() {
        return false;
    }
    let Some(t) = parse_type(mime) else { return false };
    if !extra_params_supported(mime) {
        return false;
    }
    let Some(container) = container_caps(&t.container) else { return false };
    let container_ok = has_factory(gst::ElementFactoryType::DEMUXER, container)
        || has_factory(gst::ElementFactoryType::PARSER, container);
    container_ok
        && t.codecs.iter().all(|codec| {
            codec_caps(&t.container, codec)
                .is_some_and(|caps| has_factory(gst::ElementFactoryType::DECODER, caps))
        })
}

/// Capability parameters sites append to MSE types (YouTube and Cobalt use them to probe the
/// real decoder limits). Real browsers reject impossible values and unknown parameters, so a
/// "yes to everything" answer makes players pick streams that then fail.
/// Limits are those of the decoders Tern ships (VideoToolbox/dav1d/libvpx on Apple Silicon).
fn extra_params_supported(mime: &str) -> bool {
    for p in mime.split(';').skip(1) {
        let Some((k, v)) = p.split_once('=') else { continue };
        let key = k.trim().to_ascii_lowercase();
        let value = v.trim().trim_matches('"');
        let num = || value.parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0);
        let ok = match key.as_str() {
            "codecs" => true,
            "width" => num().is_some_and(|n| n <= 7680.0),
            "height" => num().is_some_and(|n| n <= 4320.0),
            "framerate" => num().is_some_and(|n| n <= 120.0),
            "bitrate" => num().is_some_and(|n| n <= 200_000_000.0),
            "channels" => num().is_some_and(|n| n <= 8.0),
            // Transfer functions the HDR tone-mapping path handles (SDR, PQ, HLG).
            "eotf" => matches!(value.to_ascii_lowercase().as_str(), "bt709" | "smpte2084" | "arib-std-b67"),
            // No tunnelled (hardware-composited) playback.
            "tunnelmode" => value.eq_ignore_ascii_case("false"),
            // Unknown or invalid parameters: answer no, as Chromium does.
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    true
}

/// A parsed `type/subtype; codecs="a, b"` string.
#[derive(Debug, PartialEq, Eq)]
pub struct MediaType {
    pub container: String,
    pub codecs: Vec<String>,
}

/// Parse an MSE type string. Returns `None` for malformed input.
pub fn parse_type(mime: &str) -> Option<MediaType> {
    let mut parts = mime.split(';');
    let container = parts.next()?.trim().to_ascii_lowercase();
    if container.is_empty() || !container.contains('/') {
        return None;
    }
    let mut codecs = Vec::new();
    for p in parts {
        let Some((k, v)) = p.split_once('=') else { continue };
        if k.trim().eq_ignore_ascii_case("codecs") {
            codecs = v
                .trim()
                .trim_matches('"')
                .split(',')
                .map(|c| c.trim().to_owned())
                .filter(|c| !c.is_empty())
                .collect();
        }
    }
    Some(MediaType { container, codecs })
}

/// Byte stream formats from the MSE registry that GStreamer can parse.
fn container_caps(container: &str) -> Option<&'static str> {
    Some(match container {
        "video/webm" | "audio/webm" => "video/x-matroska",
        "video/mp4" | "audio/mp4" => "video/quicktime",
        "audio/mpeg" => "audio/mpeg, mpegversion=(int)1",
        "audio/aac" => "audio/mpeg, mpegversion=(int)4, stream-format=(string)adts",
        _ => return None,
    })
}

/// Caps of a codec in an RFC 6381 `codecs` list, if it is allowed in `container`.
fn codec_caps(container: &str, codec: &str) -> Option<&'static str> {
    let c = codec.to_ascii_lowercase();
    let webm = container.ends_with("/webm");
    let audio_only = container.starts_with("audio/");
    let (caps, video) = if c.starts_with("avc1") || c.starts_with("avc3") {
        ("video/x-h264", true)
    } else if c.starts_with("hvc1") || c.starts_with("hev1") {
        ("video/x-h265", true)
    } else if c == "vp8" || c.starts_with("vp8.") {
        ("video/x-vp8", true)
    } else if c == "vp9" || c.starts_with("vp9.") || c.starts_with("vp09") {
        ("video/x-vp9", true)
    } else if c.starts_with("av01") {
        ("video/x-av1", true)
    } else if c == "opus" {
        ("audio/x-opus", false)
    } else if c == "vorbis" {
        ("audio/x-vorbis", false)
    } else if c == "flac" || c == "fLaC".to_ascii_lowercase() {
        ("audio/x-flac", false)
    } else if c.starts_with("mp4a.40") {
        ("audio/mpeg, mpegversion=(int)4", false)
    } else if c == "mp4a.69" || c == "mp4a.6b" || c == "mp3" {
        ("audio/mpeg, mpegversion=(int)1", false)
    } else {
        return None;
    };
    if video && audio_only {
        return None;
    }
    let webm_codec = matches!(caps, "video/x-vp8" | "video/x-vp9" | "video/x-av1" | "audio/x-opus" | "audio/x-vorbis");
    if webm && !webm_codec {
        return None;
    }
    if !webm && matches!(caps, "video/x-vp8" | "audio/x-vorbis") {
        return None; // not mapped for ISO BMFF in the registry
    }
    Some(caps)
}

/// Answers for `navigator.mediaCapabilities.decodingInfo()` (Media Capabilities spec) from the
/// decoders GStreamer actually has. `supported`: the same check as `isTypeSupported` (with the
/// configuration's size/rate as capability parameters). `power_efficient`: this machine decodes
/// every codec in hardware (VideoToolbox's own answer on macOS). `smooth`: hardware, or software up to
/// 3840x2160 at 60 fps (dav1d/libvpx measured at 4K60 on Apple Silicon, docs/TEST-RESULTS.md).
pub struct DecodingInfo {
    pub supported: bool,
    pub smooth: bool,
    pub power_efficient: bool,
}

pub fn decoding_info(content_type: &str, video: Option<(u32, u32, f64, u64)>) -> DecodingInfo {
    let unsupported = DecodingInfo { supported: false, smooth: false, power_efficient: false };
    let mut probe = content_type.to_owned();
    if let Some((w, h, fps, bitrate)) = video {
        probe.push_str(&format!(";width={w};height={h};framerate={fps};bitrate={bitrate}"));
    }
    if !is_type_supported(&probe) {
        return unsupported;
    }
    let Some(t) = parse_type(content_type) else { return unsupported };
    let hardware = t.codecs.iter().all(|codec| {
        codec_caps(&t.container, codec).is_some_and(hardware_decode_supported)
    });
    let smooth = match video {
        Some((w, h, fps, _)) => hardware || (w as f64) * (h as f64) * fps <= 3840.0 * 2160.0 * 60.0,
        None => true,
    };
    DecodingInfo { supported: true, smooth, power_efficient: hardware }
}

/// Whether this machine decodes `caps` in hardware. On macOS, VideoToolbox is asked directly:
/// GStreamer's `vtdec_hw` advertises AV1/VP9 even on chips without those decoders (M1).
#[cfg(target_os = "macos")]
fn hardware_decode_supported(caps: &str) -> bool {
    #[link(name = "VideoToolbox", kind = "framework")]
    unsafe extern "C" {
        fn VTIsHardwareDecodeSupported(codec_type: u32) -> u8;
        fn VTRegisterSupplementalVideoDecoderIfAvailable(codec_type: u32);
    }
    let fourcc = |s: &[u8; 4]| u32::from_be_bytes(*s);
    let codec = match caps.split(',').next().unwrap_or("").trim() {
        "video/x-h264" => fourcc(b"avc1"),
        "video/x-h265" => fourcc(b"hvc1"),
        "video/x-vp9" => fourcc(b"vp09"),
        "video/x-av1" => fourcc(b"av01"),
        // Audio decoding is not a hardware question; other video codecs decode in software.
        other => return other.starts_with("audio/"),
    };
    // SAFETY: plain VideoToolbox queries with a codec FourCC.
    unsafe {
        VTRegisterSupplementalVideoDecoderIfAvailable(codec);
        VTIsHardwareDecodeSupported(codec) != 0
    }
}

#[cfg(not(target_os = "macos"))]
fn hardware_decode_supported(caps: &str) -> bool {
    let Ok(caps) = caps.parse::<gst::Caps>() else { return false };
    gst::ElementFactory::factories_with_type(gst::ElementFactoryType::DECODER, gst::Rank::MARGINAL)
        .iter()
        .any(|f| f.can_sink_any_caps(&caps) && f.klass().contains("Hardware"))
}

fn has_factory(kind: gst::ElementFactoryType, caps: &str) -> bool {
    let Ok(caps) = caps.parse::<gst::Caps>() else { return false };
    gst::ElementFactory::factories_with_type(kind, gst::Rank::MARGINAL)
        .iter()
        .any(|f| f.can_sink_any_caps(&caps))
}

fn connect(obj: &gst::Object, signal: &str, events: &EventSink, event: Event) {
    let events = events.clone();
    obj.connect(signal, false, move |_| {
        events(event);
        None
    });
}

#[derive(Clone)]
pub struct MediaSource {
    inner: gst::Object,
    events: EventSink,
    next_id: Arc<AtomicU32>,
    buffers: Arc<Mutex<Vec<SourceBuffer>>>,
}

impl MediaSource {
    /// A closed media source. Events are delivered to `events` from GStreamer threads.
    pub fn new(events: EventSink) -> Result<Self, MseError> {
        init()?;
        // A floating GstObject: from_glib_none sinks it, so we hold the only reference.
        let inner: gst::Object = unsafe { gst::Object::from_glib_none(ffi::gst_media_source_new() as *mut gst::ffi::GstObject) };
        connect(&inner, "on-source-open", &events, Event::SourceOpen);
        connect(&inner, "on-source-ended", &events, Event::SourceEnded);
        connect(&inner, "on-source-close", &events, Event::SourceClose);
        Ok(Self { inner, events, next_id: Arc::new(AtomicU32::new(1)), buffers: Arc::default() })
    }

    fn ptr(&self) -> *mut ffi::GstMediaSource {
        self.inner.as_ptr() as *mut _
    }

    /// The media element's `buffered`: the intersection of every source buffer's ranges
    /// (<https://w3c.github.io/media-source/#htmlmediaelement-extensions-buffered>). Once ended,
    /// each buffer's last range counts as reaching the overall end.
    pub fn buffered(&self) -> Vec<(f64, f64)> {
        let buffers = self.buffers.lock().unwrap().clone();
        let lists: Vec<Vec<(f64, f64)>> = buffers.iter().map(|b| b.buffered().unwrap_or_default()).collect();
        if lists.is_empty() || lists.iter().any(|l| l.is_empty()) {
            return Vec::new();
        }
        let ended = self.ready_state() == ReadyState::Ended;
        let highest = lists.iter().filter_map(|l| l.last().map(|r| r.1)).fold(0.0, f64::max);
        let mut acc: Vec<(f64, f64)> = vec![(0.0, highest)];
        for mut list in lists {
            if ended {
                if let Some(last) = list.last_mut() {
                    last.1 = highest;
                }
            }
            let mut next = Vec::new();
            for &(a0, a1) in &acc {
                for &(b0, b1) in &list {
                    let (s, e) = (a0.max(b0), a1.min(b1));
                    if s < e {
                        next.push((s, e));
                    }
                }
            }
            acc = next;
        }
        acc
    }

    pub fn ready_state(&self) -> ReadyState {
        match unsafe { ffi::gst_media_source_get_ready_state(self.ptr()) } {
            ffi::READY_STATE_OPEN => ReadyState::Open,
            ffi::READY_STATE_ENDED => ReadyState::Ended,
            _ => ReadyState::Closed,
        }
    }

    /// Point `playbin` (a `playbin3`) at this media source. The source opens once the pipeline
    /// creates its `msesrc` (when it goes to PAUSED).
    pub fn attach(&self, playbin: &gst::Element) {
        let inner = self.inner.clone();
        playbin.connect("source-setup", false, move |args| {
            if let Some(src) = args.get(1).and_then(|v| v.get::<gst::Element>().ok()) {
                if std::env::var_os("TERN_MSE_DEBUG").is_some() {
                    eprintln!("tern-mse: source-setup {:?}", src.factory().map(|f| f.name()));
                }
                if src.factory().is_some_and(|f| f.name() == "msesrc") {
                    // msesrc already outputs parsed elementary streams. playbin3's urisourcebin
                    // would wrap each in a parsebin that cannot follow a codec switch after
                    // `changeType()` (not-negotiated); decodebin3's own input handling resets
                    // its parsebin on caps it does not accept, so let decodebin3 do the parsing.
                    if let Some(bin) = src.parent().filter(|p| p.find_property("parse-streams").is_some()) {
                        bin.set_property("parse-streams", false);
                    }
                    unsafe { ffi::gst_media_source_attach(inner.as_ptr() as *mut _, src.as_ptr() as *mut _) };
                }
            }
            None
        });
        playbin.set_property("uri", "mse://tern");
    }

    /// Detach from the media element (`sourceclose`).
    pub fn detach(&self) {
        unsafe { ffi::gst_media_source_detach(self.ptr()) };
    }

    /// `addSourceBuffer(type)`.
    pub fn add_source_buffer(&self, mime: &str) -> Result<SourceBuffer, MseError> {
        if mime.trim().is_empty() {
            return Err(MseError::Type("empty type".into()));
        }
        if self.ready_state() == ReadyState::Open && !is_type_supported(mime) {
            return Err(MseError::NotSupported(format!("{mime} is not supported")));
        }
        let c = CString::new(mime).map_err(|_| MseError::Type("type contains NUL".into()))?;
        let mut err = std::ptr::null_mut();
        let raw = unsafe { ffi::gst_media_source_add_source_buffer(self.ptr(), c.as_ptr(), &mut err) };
        if !err.is_null() {
            return Err(unsafe { MseError::from_gerror(err) });
        }
        if raw.is_null() {
            return Err(MseError::Other("no source buffer".into()));
        }
        // Transfer full; the media source keeps its own reference in its list.
        let inner: gst::Object = unsafe { gst::Object::from_glib_full(raw as *mut gst::ffi::GstObject) };
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        // updatestart / update / updateend are generated by `SourceBuffer` itself (see
        // `settle`); GStreamer's own ones fire before the data is parsed.
        let errored = Arc::new(AtomicBool::new(false));
        {
            let (events, errored) = (self.events.clone(), errored.clone());
            inner.connect("on-error", false, move |_| {
                errored.store(true, Ordering::SeqCst);
                events(Event::Error(id));
                None
            });
        }
        connect(&inner, "on-abort", &self.events, Event::Abort(id));
        let sb = SourceBuffer {
            id,
            inner,
            media_source: self.inner.clone(),
            events: self.events.clone(),
            updating: Arc::new(AtomicBool::new(false)),
            errored,
            initialised: Arc::new(AtomicBool::new(false)),
        };
        self.buffers.lock().unwrap().push(sb.clone());
        Ok(sb)
    }

    /// `removeSourceBuffer(sourceBuffer)`.
    pub fn remove_source_buffer(&self, sb: &SourceBuffer) -> Result<(), MseError> {
        check(|e| unsafe { ffi::gst_media_source_remove_source_buffer(self.ptr(), sb.ptr(), e) })?;
        self.buffers.lock().unwrap().retain(|b| b.id != sb.id);
        Ok(())
    }

    /// `duration` in seconds; NaN while unknown.
    pub fn duration(&self) -> f64 {
        clock_to_secs(unsafe { ffi::gst_media_source_get_duration(self.ptr()) })
    }

    /// Setting `duration`. Must be non-negative and not NaN; +Infinity means unknown/live.
    pub fn set_duration(&self, secs: f64) -> Result<(), MseError> {
        if secs.is_nan() || secs < 0.0 {
            return Err(MseError::Type(format!("invalid duration {secs}")));
        }
        let t = if secs.is_infinite() { gst::ffi::GST_CLOCK_TIME_NONE } else { secs_to_clock(secs) };
        check(|e| unsafe { ffi::gst_media_source_set_duration(self.ptr(), t, e) })
    }

    /// `endOfStream(error?)`.
    ///
    /// For a successful end, the spec first sets `duration` to the largest buffered end time
    /// across all source buffers; GStreamer's library skips that step (it keeps whatever it
    /// last derived, often one frame), so Tern does it here.
    pub fn end_of_stream(&self, how: EndOfStream) -> Result<(), MseError> {
        if how == EndOfStream::Complete && self.ready_state() == ReadyState::Open {
            let end = self
                .buffers
                .lock()
                .unwrap()
                .iter()
                .filter_map(|b| b.buffered().ok()?.last().map(|r| r.1))
                .fold(f64::NAN, f64::max);
            if end.is_finite() {
                self.set_duration(end)?;
            }
        }
        let code = match how {
            EndOfStream::Complete => ffi::EOS_ERROR_NONE,
            EndOfStream::Network => ffi::EOS_ERROR_NETWORK,
            EndOfStream::Decode => ffi::EOS_ERROR_DECODE,
        };
        check(|e| unsafe { ffi::gst_media_source_end_of_stream(self.ptr(), code, e) })
    }

    /// `sourceBuffers.length`.
    pub fn source_buffer_count(&self) -> usize {
        self.buffers.lock().unwrap().len()
    }
}

#[derive(Clone)]
pub struct SourceBuffer {
    id: SourceBufferId,
    inner: gst::Object,
    /// The owning `GstMediaSource`, to notice append errors (see `settle`).
    media_source: gst::Object,
    events: EventSink,
    /// The spec's `updating` flag, owned by Tern (see [`SourceBuffer::append`]).
    updating: Arc<AtomicBool>,
    /// Upstream emitted `on-error` (append error).
    errored: Arc<AtomicBool>,
    /// Set after the first append (which carries the init segment) has fully settled.
    initialised: Arc<AtomicBool>,
}

/// How long `buffered` must stay unchanged after it moved before an append or removal counts
/// as processed, and how long to wait for it to move at all (init segments, duplicate data).
const SETTLE_STABLE: Duration = Duration::from_millis(10);
const SETTLE_MAX_WAIT: Duration = Duration::from_millis(300);
const SETTLE_POLL: Duration = Duration::from_millis(2);
/// Time GStreamer needs to finish init-segment processing on all its threads (see `append`).
const INIT_SEGMENT_DRAIN: Duration = Duration::from_millis(250);

impl SourceBuffer {
    fn ptr(&self) -> *mut ffi::GstSourceBuffer {
        self.inner.as_ptr() as *mut _
    }

    pub fn id(&self) -> SourceBufferId {
        self.id
    }

    pub fn content_type(&self) -> String {
        unsafe {
            let p = ffi::gst_source_buffer_get_content_type(self.ptr());
            if p.is_null() {
                return String::new();
            }
            let s = CStr::from_ptr(p).to_string_lossy().into_owned();
            glib::ffi::g_free(p as *mut _);
            s
        }
    }

    /// `appendBuffer(data)`. Asynchronous: `UpdateStart` now, then `Update` + `UpdateEnd` once
    /// the appended media is in `buffered`. Fails with `InvalidStateError` while updating.
    ///
    /// GStreamer's MSE library (1.24 through 1.28) signals `update-end` as soon as it has
    /// queued the bytes, before its append pipeline has parsed them, so `buffered` read in an
    /// `updateend` handler would be stale. Tern therefore keeps `updating` set until `buffered`
    /// has settled (moved and then held for 10 ms, or held for 300 ms when nothing new was
    /// added, e.g. an init segment).
    ///
    /// Appends are also **serialised across all source buffers in the process**: GStreamer's
    /// MSE library (1.28, observed on macOS) deadlocks when two append pipelines process init
    /// segments concurrently (`gst_mse_src_emit_streams` vs `process_init_segment` vs the
    /// ready-state task), which stalls every site with separate audio and video buffers
    /// (YouTube). The page-visible behaviour is unchanged: `updating` is true from this call
    /// until this buffer's `updateend`.
    pub fn append(&self, data: &[u8]) -> Result<(), MseError> {
        self.begin_update()?;
        let sb = self.clone();
        let data = data.to_vec();
        std::thread::spawn(move || {
            let _gate = append_gate().lock().unwrap_or_else(|e| e.into_inner());
            if !sb.updating.load(Ordering::SeqCst) {
                return; // aborted while queued
            }
            let before = sb.buffered().unwrap_or_default();
            let buf: *mut gst::ffi::GstBuffer = gst::Buffer::from_slice(data).into_glib_ptr();
            if check(|e| unsafe { ffi::gst_source_buffer_append_buffer(sb.ptr(), buf, e) }).is_err() {
                if sb.updating.swap(false, Ordering::SeqCst) {
                    (sb.events)(Event::Error(sb.id));
                    (sb.events)(Event::UpdateEnd(sb.id));
                }
                return;
            }
            sb.settle_blocking(before);
            // The first append carries the init segment. GStreamer processes it on two threads
            // (the parser's pad-added and the append pipeline's bus task), and each path takes
            // locks in an order that deadlocks against another buffer's init processing
            // (process_init_segment -> emit_streams -> update_ready_state_for_init_segment).
            // Keep the gate until that work has drained before letting other buffers in.
            if !sb.initialised.swap(true, Ordering::SeqCst) {
                std::thread::sleep(INIT_SEGMENT_DRAIN);
            }
        });
        Ok(())
    }

    /// `remove(start, end)`, in seconds. Same event sequence as [`SourceBuffer::append`].
    pub fn remove(&self, start: f64, end: f64) -> Result<(), MseError> {
        if start.is_nan() || start < 0.0 || end.is_nan() || end <= start {
            return Err(MseError::Type(format!("invalid range {start}..{end}")));
        }
        let end = if end.is_infinite() { gst::ffi::GST_CLOCK_TIME_NONE - 1 } else { secs_to_clock(end) };
        self.begin_update()?;
        let before = self.buffered().unwrap_or_default();
        if let Err(e) = check(|e| unsafe { ffi::gst_source_buffer_remove(self.ptr(), secs_to_clock(start), end, e) }) {
            self.updating.store(false, Ordering::SeqCst);
            return Err(e);
        }
        self.settle(before);
        Ok(())
    }

    fn media_ready_state(&self) -> ReadyState {
        match unsafe { ffi::gst_media_source_get_ready_state(self.media_source.as_ptr() as *mut _) } {
            ffi::READY_STATE_OPEN => ReadyState::Open,
            ffi::READY_STATE_ENDED => ReadyState::Ended,
            _ => ReadyState::Closed,
        }
    }

    fn begin_update(&self) -> Result<(), MseError> {
        if self.updating.swap(true, Ordering::SeqCst) {
            return Err(MseError::InvalidState("source buffer is updating".into()));
        }
        self.errored.store(false, Ordering::SeqCst);
        (self.events)(Event::UpdateStart(self.id));
        Ok(())
    }

    /// Finish the update once `buffered` has settled (see [`SourceBuffer::append`]).
    fn settle(&self, before: Vec<(f64, f64)>) {
        let sb = self.clone();
        std::thread::spawn(move || sb.settle_blocking(before));
    }

    fn settle_blocking(&self, before: Vec<(f64, f64)>) {
        let sb = self.clone();
        {
            let start = Instant::now();
            let was_open = sb.media_ready_state() == ReadyState::Open;
            let mut failed = false;
            let mut last = before.clone();
            let mut last_change: Option<Instant> = None;
            loop {
                std::thread::sleep(SETTLE_POLL);
                let now = sb.buffered().unwrap_or_default();
                if now != last {
                    last = now;
                    last_change = Some(Instant::now());
                }
                // Upstream ends the stream with a decode error when the data cannot be parsed;
                // stop waiting for `buffered` to move.
                if was_open && sb.media_ready_state() == ReadyState::Ended {
                    failed = true;
                    break;
                }
                let done = match last_change {
                    Some(t) => t.elapsed() >= SETTLE_STABLE,
                    None => start.elapsed() >= SETTLE_MAX_WAIT,
                };
                if done || !sb.updating.load(Ordering::SeqCst) {
                    break;
                }
            }
            // `abort()` may have ended the update already; then no update/updateend.
            if sb.updating.swap(false, Ordering::SeqCst) {
                if failed {
                    // Let upstream's queued `error` go first (spec order: error, updateend).
                    let t = Instant::now();
                    while !sb.errored.load(Ordering::SeqCst) && t.elapsed() < Duration::from_millis(500) {
                        std::thread::sleep(SETTLE_POLL);
                    }
                    // Spec append error: error, updateend, endOfStream("decode"). Upstream has
                    // queued `error` and `sourceended` before switching to "ended"; only the
                    // updateend is Tern's.
                    (sb.events)(Event::UpdateEnd(sb.id));
                } else {
                    (sb.events)(Event::Update(sb.id));
                    (sb.events)(Event::UpdateEnd(sb.id));
                }
            }
        }
    }

    /// `abort()`: ends a pending update with `abort` + `updateend`.
    pub fn abort(&self) -> Result<(), MseError> {
        check(|e| unsafe { ffi::gst_source_buffer_abort(self.ptr(), e) })?;
        if self.updating.swap(false, Ordering::SeqCst) {
            (self.events)(Event::UpdateEnd(self.id));
        }
        Ok(())
    }

    /// The spec's `updating` attribute.
    pub fn updating(&self) -> bool {
        self.updating.load(Ordering::SeqCst)
    }

    pub fn mode(&self) -> AppendMode {
        match unsafe { ffi::gst_source_buffer_get_append_mode(self.ptr()) } {
            ffi::APPEND_MODE_SEQUENCE => AppendMode::Sequence,
            _ => AppendMode::Segments,
        }
    }

    pub fn set_mode(&self, mode: AppendMode) -> Result<(), MseError> {
        let m: c_int = match mode {
            AppendMode::Segments => ffi::APPEND_MODE_SEGMENTS,
            AppendMode::Sequence => ffi::APPEND_MODE_SEQUENCE,
        };
        check(|e| unsafe { ffi::gst_source_buffer_set_append_mode(self.ptr(), m, e) })
    }

    /// `timestampOffset` in seconds.
    pub fn timestamp_offset(&self) -> f64 {
        if let Some(get) = ffi::extensions().get_timestamp_offset_signed {
            return unsafe { get(self.ptr()) } as f64 / 1e9;
        }
        let t = unsafe { ffi::gst_source_buffer_get_timestamp_offset(self.ptr()) };
        if t == gst::ffi::GST_CLOCK_TIME_NONE { 0.0 } else { t as f64 / 1e9 }
    }

    /// Setting `timestampOffset`; may be negative with Tern's patched library (frames that
    /// would start before 0 are dropped, as the spec's append window does). Upstream's
    /// library only has an unsigned offset and ignores it in segments mode, so there
    /// negative offsets fail with `NotSupportedError`.
    pub fn set_timestamp_offset(&self, secs: f64) -> Result<(), MseError> {
        if !secs.is_finite() {
            return Err(MseError::Type(format!("timestampOffset {secs} is not finite")));
        }
        if self.updating() {
            return Err(MseError::InvalidState("source buffer is updating".into()));
        }
        let ns = (secs * 1e9).round();
        if let Some(set) = ffi::extensions().set_timestamp_offset_signed {
            if ns.abs() >= i64::MAX as f64 {
                return Err(MseError::Type(format!("timestampOffset {secs} is out of range")));
            }
            return check(|e| unsafe { set(self.ptr(), ns as i64, e) });
        }
        if secs < 0.0 {
            return Err(MseError::NotSupported(format!("timestampOffset {secs} is not supported")));
        }
        check(|e| unsafe { ffi::gst_source_buffer_set_timestamp_offset(self.ptr(), secs_to_clock(secs), e) })
    }

    /// `changeType(type)`. With Tern's patched library any supported type works (another
    /// codec or container; the next append must start with an initialization segment, and
    /// its tracks continue this buffer's). Upstream's library cannot change type, so there
    /// only a switch to the same container and codecs succeeds (a no-op).
    pub fn change_type(&self, mime: &str) -> Result<(), MseError> {
        if mime.trim().is_empty() {
            return Err(MseError::Type("empty type".into()));
        }
        if self.media_ready_state() == ReadyState::Closed {
            return Err(MseError::InvalidState("source buffer was removed".into()));
        }
        if self.updating() {
            return Err(MseError::InvalidState("source buffer is updating".into()));
        }
        if !is_type_supported(mime) {
            return Err(MseError::NotSupported(format!("{mime} is not supported")));
        }
        if ffi::extensions().features & ffi::FEATURE_CHANGE_TYPE == 0 {
            let same = parse_type(&self.content_type())
                .zip(parse_type(mime))
                .is_some_and(|(a, b)| a.container == b.container && a.codecs == b.codecs);
            return if same {
                Ok(())
            } else {
                Err(MseError::NotSupported("changeType to a different codec needs Tern's patched libgstmse".into()))
            };
        }
        let c = CString::new(mime).map_err(|_| MseError::Type("type contains NUL".into()))?;
        check(|e| unsafe { ffi::gst_source_buffer_change_content_type(self.ptr(), c.as_ptr(), e) })?;
        // The next append carries a new init segment: drain it like the first (see `append`).
        self.initialised.store(false, Ordering::SeqCst);
        Ok(())
    }

    /// `buffered`: time ranges in seconds, sorted.
    pub fn buffered(&self) -> Result<Vec<(f64, f64)>, MseError> {
        unsafe {
            let mut err = std::ptr::null_mut();
            let array = ffi::gst_source_buffer_get_buffered(self.ptr(), &mut err);
            if !err.is_null() {
                return Err(MseError::from_gerror(err));
            }
            if array.is_null() {
                return Ok(Vec::new());
            }
            let len = (*array).len as usize;
            let data = (*array).data as *const ffi::GstMediaSourceRange;
            let ranges = (0..len)
                .map(|i| {
                    let r = &*data.add(i);
                    (r.start as f64 / 1e9, r.end as f64 / 1e9)
                })
                .collect();
            glib::ffi::g_array_unref(array);
            Ok(ranges)
        }
    }
}

// SAFETY: GstMediaSource and GstSourceBuffer are GstObjects with internal locking; the MSE
// library calls them from its own streaming threads.
unsafe impl Send for MediaSource {}
unsafe impl Sync for MediaSource {}

fn clock_to_secs(t: gst::ffi::GstClockTime) -> f64 {
    if t == gst::ffi::GST_CLOCK_TIME_NONE { f64::NAN } else { t as f64 / 1e9 }
}

fn secs_to_clock(s: f64) -> gst::ffi::GstClockTime {
    (s * 1e9).round() as u64
}

#[cfg(test)]
mod tests;

/// Process-wide registry so the DOM (script) and the GStreamer player, which live in the same
/// content process, can share a media source by id.
#[cfg(test)]
mod param_tests {
    #[test]
    fn capability_probes_answer_like_real_browsers() {
        use super::extra_params_supported as ok;
        assert!(ok("video/webm; codecs=\"vp9\"; width=3840; height=2160; bitrate=20000000"));
        assert!(ok("video/webm; codecs=\"vp9\"; framerate=30"));
        assert!(ok("video/webm; codecs=\"vp9\"; tunnelmode=false"));
        assert!(!ok("video/webm; codecs=\"vp9\"; width=99999"));
        assert!(!ok("video/webm; codecs=\"vp9\"; height=99999"));
        assert!(!ok("video/webm; codecs=\"vp9\"; framerate=9999"));
        assert!(!ok("video/webm; codecs=\"vp9\"; tunnelmode=true"));
        assert!(!ok("video/webm; codecs=\"vp9\"; experimental=invalid"));
    }
}

/// Process-wide serialisation of appends (see [`SourceBuffer::append`]).
fn append_gate() -> &'static Mutex<()> {
    static GATE: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();
    GATE.get_or_init(|| Mutex::new(()))
}

pub mod registry {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};

    use super::MediaSource;

    fn map() -> &'static Mutex<HashMap<u64, MediaSource>> {
        static M: OnceLock<Mutex<HashMap<u64, MediaSource>>> = OnceLock::new();
        M.get_or_init(Default::default)
    }

    pub fn register(ms: MediaSource) -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        map().lock().unwrap().insert(id, ms);
        id
    }

    pub fn get(id: u64) -> Option<MediaSource> {
        map().lock().unwrap().get(&id).cloned()
    }

    pub fn unregister(id: u64) {
        map().lock().unwrap().remove(&id);
    }
}
