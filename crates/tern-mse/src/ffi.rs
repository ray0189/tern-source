//! Hand-written bindings for the parts of `libgstmse-1.0` Tern uses. Signatures follow
//! `gst/mse/gstmediasource.h` and `gstsourcebuffer.h`, which are the same in GStreamer 1.24
//! (where the library was marked unstable) and 1.28.

#![allow(non_camel_case_types)]

use std::ffi::{c_char, c_int, c_void};

use gstreamer::ffi::{GstBuffer, GstClockTime};
use gstreamer::glib::ffi::{GArray, GError, GQuark, gboolean};

pub type GstMediaSource = c_void;
pub type GstSourceBuffer = c_void;
pub type GstMseSrc = c_void;

pub const READY_STATE_OPEN: c_int = 1;
pub const READY_STATE_ENDED: c_int = 2;

pub const ERROR_INVALID_STATE: c_int = 0;
pub const ERROR_TYPE: c_int = 1;
pub const ERROR_NOT_SUPPORTED: c_int = 2;
pub const ERROR_NOT_FOUND: c_int = 3;
pub const ERROR_QUOTA_EXCEEDED: c_int = 4;

pub const EOS_ERROR_NONE: c_int = 0;
pub const EOS_ERROR_NETWORK: c_int = 1;
pub const EOS_ERROR_DECODE: c_int = 2;

pub const APPEND_MODE_SEGMENTS: c_int = 0;
pub const APPEND_MODE_SEQUENCE: c_int = 1;

#[repr(C)]
pub struct GstMediaSourceRange {
    pub start: GstClockTime,
    pub end: GstClockTime,
}

unsafe extern "C" {
    pub fn gst_media_source_error_quark() -> GQuark;
    pub fn gst_media_source_new() -> *mut GstMediaSource;
    pub fn gst_media_source_attach(self_: *mut GstMediaSource, element: *mut GstMseSrc);
    pub fn gst_media_source_detach(self_: *mut GstMediaSource);
    pub fn gst_media_source_get_ready_state(self_: *mut GstMediaSource) -> c_int;
    pub fn gst_media_source_get_duration(self_: *mut GstMediaSource) -> GstClockTime;
    pub fn gst_media_source_set_duration(
        self_: *mut GstMediaSource,
        duration: GstClockTime,
        error: *mut *mut GError,
    ) -> gboolean;
    pub fn gst_media_source_add_source_buffer(
        self_: *mut GstMediaSource,
        type_: *const c_char,
        error: *mut *mut GError,
    ) -> *mut GstSourceBuffer;
    pub fn gst_media_source_remove_source_buffer(
        self_: *mut GstMediaSource,
        buffer: *mut GstSourceBuffer,
        error: *mut *mut GError,
    ) -> gboolean;
    pub fn gst_media_source_end_of_stream(
        self_: *mut GstMediaSource,
        eos_error: c_int,
        error: *mut *mut GError,
    ) -> gboolean;

    pub fn gst_source_buffer_get_append_mode(self_: *mut GstSourceBuffer) -> c_int;
    pub fn gst_source_buffer_set_append_mode(
        self_: *mut GstSourceBuffer,
        mode: c_int,
        error: *mut *mut GError,
    ) -> gboolean;
    pub fn gst_source_buffer_get_content_type(self_: *mut GstSourceBuffer) -> *mut c_char;
    pub fn gst_source_buffer_get_buffered(self_: *mut GstSourceBuffer, error: *mut *mut GError) -> *mut GArray;
    pub fn gst_source_buffer_set_timestamp_offset(
        self_: *mut GstSourceBuffer,
        offset: GstClockTime,
        error: *mut *mut GError,
    ) -> gboolean;
    pub fn gst_source_buffer_get_timestamp_offset(self_: *mut GstSourceBuffer) -> GstClockTime;
    pub fn gst_source_buffer_append_buffer(
        self_: *mut GstSourceBuffer,
        buf: *mut GstBuffer,
        error: *mut *mut GError,
    ) -> gboolean;
    pub fn gst_source_buffer_abort(self_: *mut GstSourceBuffer, error: *mut *mut GError) -> gboolean;
    pub fn gst_source_buffer_remove(
        self_: *mut GstSourceBuffer,
        start: GstClockTime,
        end: GstClockTime,
        error: *mut *mut GError,
    ) -> gboolean;
    pub fn gst_source_buffer_change_content_type(
        self_: *mut GstSourceBuffer,
        type_: *const c_char,
        error: *mut *mut GError,
    ) -> gboolean;
}

/// Feature bits of Tern's patched library (`third_party/gstmse`, `tern_gst_mse_features`).
pub const FEATURE_REMOVE: u32 = 1 << 0;
pub const FEATURE_SIGNED_TIMESTAMP_OFFSET: u32 = 1 << 1;
pub const FEATURE_CHANGE_TYPE: u32 = 1 << 2;

pub type SetTimestampOffsetSigned =
    unsafe extern "C" fn(self_: *mut GstSourceBuffer, offset: i64, error: *mut *mut GError) -> gboolean;
pub type GetTimestampOffsetSigned = unsafe extern "C" fn(self_: *mut GstSourceBuffer) -> i64;

/// Tern's extensions to libgstmse, looked up at run time: the distribution's library (Linux
/// development, `cargo test`) does not have them, the bundled patched one does.
pub struct Extensions {
    pub features: u32,
    pub set_timestamp_offset_signed: Option<SetTimestampOffsetSigned>,
    pub get_timestamp_offset_signed: Option<GetTimestampOffsetSigned>,
}

unsafe extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

#[cfg(target_os = "macos")]
const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;
#[cfg(not(target_os = "macos"))]
const RTLD_DEFAULT: *mut c_void = std::ptr::null_mut();

fn lookup(name: &std::ffi::CStr) -> *mut c_void {
    // SAFETY: dlsym with a NUL-terminated name; RTLD_DEFAULT searches the loaded images,
    // which include libgstmse (this crate links it).
    unsafe { dlsym(RTLD_DEFAULT, name.as_ptr()) }
}

pub fn extensions() -> &'static Extensions {
    static EXT: std::sync::OnceLock<Extensions> = std::sync::OnceLock::new();
    EXT.get_or_init(|| {
        let features = lookup(c"tern_gst_mse_features");
        let features = if features.is_null() {
            0
        } else {
            // SAFETY: `guint tern_gst_mse_features (void)` in gstsourcebuffer.c.
            unsafe { std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> u32>(features)() }
        };
        let set = lookup(c"gst_source_buffer_set_timestamp_offset_signed");
        let get = lookup(c"gst_source_buffer_get_timestamp_offset_signed");
        Extensions {
            features,
            // SAFETY: signatures as declared in gstsourcebuffer.h.
            set_timestamp_offset_signed: (!set.is_null())
                .then(|| unsafe { std::mem::transmute::<*mut c_void, SetTimestampOffsetSigned>(set) }),
            get_timestamp_offset_signed: (!get.is_null())
                .then(|| unsafe { std::mem::transmute::<*mut c_void, GetTimestampOffsetSigned>(get) }),
        }
    })
}
