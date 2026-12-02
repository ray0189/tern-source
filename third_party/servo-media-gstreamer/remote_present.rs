/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Tern patch: GPU presentation of video frames decoded in sandboxed content processes.
//!
//! Sandboxed content processes have no window-server/GL access. They decode with VideoToolbox
//! into NV12/P010 system memory and send the packed planes to the browser process. Here, per
//! video, a small GStreamer GL pipeline (appsrc → glupload → glcolorconvert → HDR/flip shader →
//! appsink) runs in a GL context that shares WebRender's share group (the embedder's CGL
//! context, as on the single-process zero-copy path). WebRender's external-image `lock` then
//! just hands out the newest texture: colour conversion and PQ/HLG tone mapping run on the GPU
//! instead of the content process's CPU.

use std::sync::{Arc, Mutex};

use gstreamer::prelude::*;
use gstreamer_gl::prelude::*;

use crate::render_macos::{HDR_FRAGMENT_SHADER, HDR_VERTEX_SHADER, HdrMode, hdr_mode_from_caps, set_hdr_uniforms};

static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A presented frame: the GL texture stays valid while this is alive.
pub struct PresentedFrame {
    frame: gstreamer_gl::GLVideoFrame<gstreamer_gl::gl_video_frame::Readable>,
}

impl PresentedFrame {
    pub fn texture_id(&self) -> u32 {
        self.frame.texture_id(0).unwrap_or(0)
    }
    pub fn size(&self) -> (i32, i32) {
        (self.frame.width() as i32, self.frame.height() as i32)
    }
}

// SAFETY: GL textures are share-group objects; the frame is only read (texture id, size) and
// dropped, which releases the buffer back to its pool.
unsafe impl Send for PresentedFrame {}
unsafe impl Sync for PresentedFrame {}

/// Shared GL objects (one per browser process).
#[derive(Clone)]
pub struct RemotePresenter {
    display: gstreamer_gl::GLDisplay,
    app_context: gstreamer_gl::GLContext,
}

// SAFETY: GstGLDisplay/GstGLContext are thread-safe GObjects.
unsafe impl Send for RemotePresenter {}
unsafe impl Sync for RemotePresenter {}

impl RemotePresenter {
    /// `cgl` is the embedder's CGL context (WebRender's share group). Never made current here.
    pub fn new(cgl: usize, gl3: bool) -> Option<Self> {
        if gstreamer::init().is_err() {
            return None;
        }
        for f in ["appsrc", "glupload", "glcolorconvert", "glshader", "appsink"] {
            gstreamer::ElementFactory::find(f)?;
        }
        let api = if gl3 { gstreamer_gl::GLAPI::OPENGL3 } else { gstreamer_gl::GLAPI::OPENGL };
        let display = gstreamer_gl::GLDisplay::new();
        let app_context =
            unsafe { gstreamer_gl::GLContext::new_wrapped(&display, cgl, gstreamer_gl::GLPlatform::CGL, api) }?;
        log::info!("servo-media: remote video presenter ready (CGL context {cgl:#x})");
        Some(RemotePresenter { display, app_context })
    }
}

/// One video's presentation pipeline.
pub struct RemotePlayer {
    pipeline: gstreamer::Pipeline,
    appsrc: gstreamer_app::AppSrc,
    info: gstreamer_video::VideoInfo,
    key: (String, i32, i32, String),
    latest: Arc<Mutex<Option<Arc<PresentedFrame>>>>,
}

impl RemotePlayer {
    /// `format` is a GStreamer format name ("NV12" or "P010_10LE").
    pub fn new(presenter: &RemotePresenter, format: &str, width: i32, height: i32, colorimetry: &str) -> Option<Self> {
        let caps = gstreamer::Caps::builder("video/x-raw")
            .field("format", format)
            .field("width", width)
            .field("height", height)
            .field("framerate", gstreamer::Fraction::new(0, 1))
            .field("colorimetry", colorimetry)
            .build();
        let info = gstreamer_video::VideoInfo::from_caps(&caps).ok()?;
        let appsrc = gstreamer_app::AppSrc::builder()
            .caps(&caps)
            .format(gstreamer::Format::Time)
            .is_live(true)
            .build();
        // Keep at most two queued frames; if presentation falls behind, drop the oldest input.
        appsrc.set_property("max-buffers", 2u64);
        appsrc.set_property_from_str("leaky-type", "upstream");
        let make = |f: &str| gstreamer::ElementFactory::make(f).build().ok();
        let upload = make("glupload")?;
        let convert = make("glcolorconvert")?;
        let rgba = gstreamer::ElementFactory::make("capsfilter")
            .property(
                "caps",
                gstreamer::Caps::builder("video/x-raw")
                    .features([gstreamer_gl::CAPS_FEATURE_MEMORY_GL_MEMORY])
                    .field("format", "RGBA")
                    .field("texture-target", "2D")
                    .build(),
            )
            .build()
            .ok()?;
        // Name must not start with "servo-media-hdr-dl": this is the texture path (flip on).
        let shader = gstreamer::ElementFactory::make("glshader")
            .name(format!("servo-media-hdr-remote-{}", NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)))
            .property("vertex", HDR_VERTEX_SHADER)
            .property("fragment", HDR_FRAGMENT_SHADER)
            .build()
            .ok()?;
        let (mode, peak) = hdr_mode_from_caps(&caps);
        set_hdr_uniforms(&shader, if mode == HdrMode::Sdr { HdrMode::Sdr } else { mode }, peak);
        let appsink = gstreamer_app::AppSink::builder()
            .caps(
                &gstreamer::Caps::builder("video/x-raw")
                    .features([gstreamer_gl::CAPS_FEATURE_MEMORY_GL_MEMORY])
                    .field("format", "RGBA")
                    .field("texture-target", "2D")
                    .build(),
            )
            .sync(false)
            .max_buffers(2)
            .drop(true)
            .build();
        let pipeline = gstreamer::Pipeline::with_name("tern-remote-video");
        let chain: [&gstreamer::Element; 6] = [appsrc.upcast_ref(), &upload, &convert, &rgba, &shader, appsink.upcast_ref()];
        pipeline.add_many(chain).ok()?;
        gstreamer::Element::link_many(chain).ok()?;

        // Same share group as WebRender: hand GStreamer our display and the wrapped context.
        let bus = pipeline.bus()?;
        let (display, context) = (presenter.display.clone(), presenter.app_context.clone());
        bus.set_sync_handler(move |_, msg| {
            if let gstreamer::MessageView::NeedContext(ctxt) = msg.view() &&
                let Some(el) = msg.src().and_then(|s| s.clone().downcast::<gstreamer::Element>().ok())
            {
                let context_type = ctxt.context_type();
                if context_type == *gstreamer_gl::GL_DISPLAY_CONTEXT_TYPE {
                    let c = gstreamer::Context::new(context_type, true);
                    c.set_gl_display(&display);
                    el.set_context(&c);
                } else if context_type == "gst.gl.app_context" {
                    let mut c = gstreamer::Context::new(context_type, true);
                    c.get_mut().unwrap().structure_mut().set_value("context", context.to_send_value());
                    el.set_context(&c);
                }
            }
            gstreamer::BusSyncReply::Pass
        });

        let latest: Arc<Mutex<Option<Arc<PresentedFrame>>>> = Arc::default();
        let latest2 = latest.clone();
        let upload2 = upload.clone();
        appsink.set_callbacks(
            gstreamer_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gstreamer::FlowError::Eos)?;
                    let (Some(buffer), Some(caps)) = (sample.buffer_owned(), sample.caps()) else {
                        return Ok(gstreamer::FlowSuccess::Ok);
                    };
                    let Ok(info) = gstreamer_video::VideoInfo::from_caps(caps) else {
                        return Ok(gstreamer::FlowSuccess::Ok);
                    };
                    // GPU work must be finished before WebRender samples from its context.
                    if let Some(meta) = buffer.meta::<gstreamer_gl::GLSyncMeta>() {
                        let ctx = upload2.property::<gstreamer_gl::GLContext>("context");
                        meta.wait_cpu(&ctx);
                    }
                    if let Ok(frame) = gstreamer_gl::GLVideoFrame::from_buffer_readable(buffer, &info) {
                        *latest2.lock().unwrap() = Some(Arc::new(PresentedFrame { frame }));
                    }
                    Ok(gstreamer::FlowSuccess::Ok)
                })
                .build(),
        );
        pipeline.set_state(gstreamer::State::Playing).ok()?;
        Some(RemotePlayer {
            pipeline,
            appsrc,
            info,
            key: (format.to_owned(), width, height, colorimetry.to_owned()),
            latest,
        })
    }

    /// Whether this pipeline was built for the given stream parameters.
    pub fn matches(&self, format: &str, width: i32, height: i32, colorimetry: &str) -> bool {
        self.key.0 == format && self.key.1 == width && self.key.2 == height && self.key.3 == colorimetry
    }

    /// Queue one tightly packed NV12/P010 frame.
    pub fn push(&self, data: &[u8]) -> bool {
        let (w, h) = (self.info.width() as usize, self.info.height() as usize);
        let s = if self.key.0 == "P010_10LE" { 2 } else { 1 };
        let y_stride = w * s;
        let uv_stride = w.div_ceil(2) * 2 * s;
        let expected = y_stride * h + uv_stride * h.div_ceil(2);
        if data.len() != expected {
            log::warn!("servo-media: remote frame has {} bytes, expected {expected}", data.len());
            return false;
        }
        let mut buffer = gstreamer::Buffer::from_slice(data.to_vec());
        {
            let buffer = buffer.get_mut().unwrap();
            let _ = gstreamer_video::VideoMeta::add_full(
                buffer,
                gstreamer_video::VideoFrameFlags::empty(),
                self.info.format(),
                self.info.width(),
                self.info.height(),
                &[0, y_stride * h],
                &[y_stride as i32, uv_stride as i32],
            );
        }
        self.appsrc.push_buffer(buffer).is_ok()
    }

    /// The newest converted frame (keep the Arc alive while WebRender uses the texture).
    pub fn latest(&self) -> Option<Arc<PresentedFrame>> {
        self.latest.lock().unwrap().clone()
    }
}

impl Drop for RemotePlayer {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gstreamer::State::Null);
    }
}
