/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Tern patch: zero-copy video for macOS.
//!
//! Servo 0.8 only had GL video output for Linux/Android; on macOS every frame was converted
//! to BGRA in system memory and re-uploaded. This backend wraps the embedder's CGL context
//! (shared with WebRender) so GStreamer can create a context in the same share group. Decoded
//! frames (e.g. VideoToolbox → GLMemory NV12) are colour-converted on the GPU and handed to
//! WebRender as texture IDs — no CPU copies.

use std::sync::{Arc, Mutex};

use gstreamer::prelude::*;
use gstreamer_gl::prelude::*;
use servo_media_gstreamer_render::Render;
use servo_media_player::PlayerError;
use servo_media_player::context::{GlApi, GlContext, PlayerGLContext};
use servo_media_player::video::{Buffer, VideoFrame, VideoFrameData};

struct GlFrame {
    frame: gstreamer_gl::GLVideoFrame<gstreamer_gl::gl_video_frame::Readable>,
}

impl Buffer for GlFrame {
    fn to_vec(&self) -> Option<VideoFrameData> {
        if self.frame.format() == gstreamer_video::VideoFormat::Rgba {
            Some(VideoFrameData::Texture(self.frame.texture_id(0).ok()?))
        } else {
            None
        }
    }
}

pub struct RenderMacOS {
    display: gstreamer_gl::GLDisplay,
    app_context: gstreamer_gl::GLContext,
    gl_upload: Arc<Mutex<Option<gstreamer::Element>>>,
}

impl RenderMacOS {
    pub fn new(app_gl_context: Box<dyn PlayerGLContext>) -> Option<RenderMacOS> {
        gstreamer::ElementFactory::find("glsinkbin")?;
        let GlContext::Cgl(handle) = app_gl_context.get_gl_context() else {
            return None;
        };
        let api = match app_gl_context.get_gl_api() {
            GlApi::OpenGL3 => gstreamer_gl::GLAPI::OPENGL3,
            GlApi::OpenGL => gstreamer_gl::GLAPI::OPENGL,
            _ => return None,
        };
        let display = gstreamer_gl::GLDisplay::new();
        let app_context = unsafe {
            gstreamer_gl::GLContext::new_wrapped(&display, handle, gstreamer_gl::GLPlatform::CGL, api)
        }?;
        // Do NOT activate the wrapped context here: this runs on Servo's script thread while
        // the CGL context is current on the main (WebRender) thread, and making a CGL context
        // current on two threads crashes inside glGetString. GStreamer only needs it as the
        // share-group parent for the context it creates.
        log::info!("servo-media: macOS zero-copy GL video enabled (CGL context {handle:#x})");
        Some(RenderMacOS { display, app_context, gl_upload: Arc::new(Mutex::new(None)) })
    }
}

impl Render for RenderMacOS {
    fn is_gl(&self) -> bool {
        true
    }

    fn build_frame(&self, sample: gstreamer::Sample) -> Option<VideoFrame> {
        let buffer = sample.buffer_owned()?;
        let caps = sample.caps()?;
        let info = gstreamer_video::VideoInfo::from_caps(caps).ok()?;
        // Make sure the GPU work that produced this texture is complete before WebRender
        // samples it from another context in the share group.
        if let Some(meta) = buffer.meta::<gstreamer_gl::GLSyncMeta>() {
            if let Some(ctx) = self.gl_upload.lock().unwrap().as_ref().map(|u| u.property::<gstreamer_gl::GLContext>("context")) {
                meta.wait_cpu(&ctx);
            }
        }
        let frame = gstreamer_gl::GLVideoFrame::from_buffer_readable(buffer, &info).ok()?;
        VideoFrame::new(info.width() as i32, info.height() as i32, Arc::new(GlFrame { frame }))
    }

    fn build_video_sink(&self, appsink: &gstreamer::Element, pipeline: &gstreamer::Element) -> Result<(), PlayerError> {
        if self.gl_upload.lock().unwrap().is_some() {
            return Err(PlayerError::Backend("macOS GL render already set up".to_owned()));
        }
        let vsinkbin = gstreamer::ElementFactory::make("glsinkbin")
            .name("servo-media-vsink")
            .build()
            .map_err(|e| PlayerError::Backend(format!("glsinkbin creation failed: {e:?}")))?;
        let caps = gstreamer::Caps::builder("video/x-raw")
            .features([gstreamer_gl::CAPS_FEATURE_MEMORY_GL_MEMORY])
            .field("format", gstreamer_video::VideoFormat::Rgba.to_str())
            .field("texture-target", "2D")
            .build();
        appsink.set_property("caps", caps);
        // One GPU pass that (a) flips GL's bottom-up texture for WebRender and (b) for HDR
        // streams converts PQ/HLG BT.2020 to the compositor's 8-bit sRGB/BT.709 with a
        // BT.2408-style tone map (203-nit reference white -> SDR white). The mode is chosen
        // from the stream's caps when they are negotiated.
        let shader = gstreamer::ElementFactory::make("glshader")
            .name("servo-media-hdr")
            .property("vertex", HDR_VERTEX_SHADER)
            .property("fragment", HDR_FRAGMENT_SHADER)
            .build()
            .map_err(|e| PlayerError::Backend(format!("glshader creation failed: {e:?}")))?;
        set_hdr_uniforms(&shader, HdrMode::Sdr, 1000.0);
        let sink_bin = gstreamer::Bin::with_name("servo-media-present");
        sink_bin
            .add_many([&shader, appsink])
            .map_err(|e| PlayerError::Backend(format!("present bin: {e}")))?;
        shader.link(appsink).map_err(|e| PlayerError::Backend(format!("present link: {e}")))?;
        let ghost = gstreamer::GhostPad::with_target(&shader.static_pad("sink").unwrap())
            .map_err(|e| PlayerError::Backend(format!("present ghost pad: {e}")))?;
        sink_bin.add_pad(&ghost).map_err(|e| PlayerError::Backend(format!("present ghost pad: {e}")))?;
        vsinkbin.set_property("sink", &sink_bin);

        // Watch the caps entering the sink bin (still YUV with the source colorimetry).
        if let Some(pad) = vsinkbin.static_pad("sink") {
            let shader = shader.clone();
            pad.add_probe(gstreamer::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
                if let Some(gstreamer::EventView::Caps(c)) = info.event().map(|e| e.view()) {
                    let (mode, peak) = hdr_mode_from_caps(c.caps());
                    log::info!("servo-media: video transfer {mode:?}, peak {peak} nits");
                    set_hdr_uniforms(&shader, mode, peak);
                }
                gstreamer::PadProbeReturn::Ok
            });
        }
        pipeline.set_property("video-sink", &vsinkbin);

        let bus = pipeline.bus().expect("pipeline with no bus");
        let display = self.display.clone();
        let context = self.app_context.clone();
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

        let mut iter = vsinkbin.dynamic_cast::<gstreamer::Bin>().unwrap().iterate_elements();
        *self.gl_upload.lock().unwrap() = loop {
            match iter.next() {
                Ok(Some(element)) if element.factory().is_some_and(|f| f.name() == "glupload") => break Some(element),
                Ok(Some(_)) => {},
                Err(gstreamer::IteratorError::Resync) => iter.resync(),
                _ => break None,
            }
        };
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum HdrMode {
    Sdr = 0,
    Pq = 1,
    Hlg = 2,
}

pub(crate) fn set_hdr_uniforms(shader: &gstreamer::Element, mode: HdrMode, peak: f32) {
    // Texture path (WebRender samples GL textures top-down) flips; the download path doesn't.
    let flip: i32 = if shader.name().starts_with("servo-media-hdr-dl") { 0 } else { 1 };
    let uniforms = gstreamer::Structure::builder("uniforms")
        .field("flip", flip)
        .field("mode", mode as i32)
        .field("peak", peak)
        .build();
    shader.set_property("uniforms", uniforms);
}

/// Transfer function and content peak (MaxCLL, else mastering max, else 1000 nits).
pub(crate) fn hdr_mode_from_caps(caps: &gstreamer::CapsRef) -> (HdrMode, f32) {
    let Ok(info) = gstreamer_video::VideoInfo::from_caps(caps) else { return (HdrMode::Sdr, 1000.0) };
    let mode = match info.colorimetry().transfer() {
        gstreamer_video::VideoTransferFunction::Smpte2084 => HdrMode::Pq,
        gstreamer_video::VideoTransferFunction::AribStdB67 => HdrMode::Hlg,
        _ => HdrMode::Sdr,
    };
    let mut peak = 1000.0f32;
    if let Ok(cll) = gstreamer_video::VideoContentLightLevel::from_caps(caps) {
        if cll.max_content_light_level() > 0 {
            peak = cll.max_content_light_level() as f32;
        }
    } else if let Ok(mdi) = gstreamer_video::VideoMasteringDisplayInfo::from_caps(caps) {
        let max = mdi.max_display_mastering_luminance() as f32 / 10000.0;
        if max > 0.0 {
            peak = max;
        }
    }
    (mode, peak.clamp(203.0, 10000.0))
}

/// Matches `glshader`'s attribute names; must be the same GLSL flavour as the fragment shader.
pub(crate) const HDR_VERTEX_SHADER: &str = r#"#version 150
in vec4 a_position;
in vec2 a_texcoord;
out vec2 v_texcoord;
void main() { gl_Position = a_position; v_texcoord = a_texcoord; }
"#;

/// GLSL 1.50 core: macOS only offers core-profile GL contexts and `glshader` does not
/// translate legacy GLSL.
pub(crate) const HDR_FRAGMENT_SHADER: &str = r#"#version 150
in vec2 v_texcoord;
out vec4 fragColor;
uniform sampler2D tex;
uniform int mode;
uniform float peak;
uniform int flip;

vec3 pq_eotf(vec3 e) {
    float m1 = 0.1593017578125; float m2 = 78.84375;
    float c1 = 0.8359375; float c2 = 18.8515625; float c3 = 18.6875;
    vec3 p = pow(clamp(e, 0.0, 1.0), vec3(1.0 / m2));
    vec3 n = max(p - c1, 0.0) / (c2 - c3 * p);
    return 10000.0 * pow(n, vec3(1.0 / m1));
}
vec3 hlg_scene(vec3 e) {
    float a = 0.17883277; float b = 0.28466892; float c = 0.55991073;
    vec3 lo = e * e / 3.0;
    vec3 hi = (exp((e - c) / a) + b) / 12.0;
    return mix(lo, hi, step(vec3(0.5), e));
}
float soft_tanh(float x) { float e = exp(-2.0 * x); return (1.0 - e) / (1.0 + e); }
float srgb(float x) { return x <= 0.0031308 ? 12.92 * x : 1.055 * pow(x, 1.0 / 2.4) - 0.055; }

void main() {
    vec2 uv = flip == 1 ? vec2(v_texcoord.x, 1.0 - v_texcoord.y) : v_texcoord;
    vec4 c = texture(tex, uv);
    if (mode == 0) { fragColor = c; return; }
    vec3 nits;
    if (mode == 1) {
        nits = pq_eotf(c.rgb);
    } else {
        vec3 s = hlg_scene(c.rgb);
        float y = dot(s, vec3(0.2627, 0.6780, 0.0593));
        nits = 1000.0 * pow(max(y, 1e-6), 0.2) * s; // HLG OOTF, 1000-nit nominal display
    }
    vec3 lin = nits / 203.0; // BT.2408 reference white -> 1.0
    lin = mat3(1.6605, -0.1246, -0.0182, -0.5876, 1.1329, -0.1006, -0.0728, -0.0083, 1.1187) * lin;
    lin = max(lin, 0.0);
    float m = max(max(lin.r, lin.g), lin.b);
    float k = 0.75;
    float w = max(peak / 203.0, 1.0001);
    // Linear below the knee; above it a tanh shoulder spread over [knee, content peak] so
    // highlights keep separation and only the content peak reaches 1.0.
    float sh = (w - k) / 2.5;
    float t = m <= k ? m : k + (1.0 - k) * soft_tanh((m - k) / sh) / soft_tanh(2.5);
    lin *= (m > 0.0 ? min(t, 1.0) / m : 0.0);
    fragColor = vec4(srgb(lin.r), srgb(lin.g), srgb(lin.b), 1.0);
}
"#;

/// Tern patch: video sink for processes that cannot share a GL context with WebRender
/// (Servo's multiprocess content processes). Colour conversion and HDR tone mapping run on the
/// GPU in a private GStreamer GL context, then one download into system memory (cheap on
/// Apple Silicon's unified memory) feeds Servo's shared-memory frame path.
/// Measured on M1, HEVC 4K60: 88% CPU with `videoconvert` vs 19% with this pipeline.
/// Tern patch: CPU colour conversion for content processes without GPU access (the macOS
/// content sandbox denies the window server, so GL is unavailable). `videoconvert` is
/// single-threaded by default, which capped 4K60 at ~50 fps; this splits the NV12 -> BGRA
/// conversion across cores. Decoding stays on VideoToolbox. (No PQ/HLG tone mapping on this
/// path: colorimetry is converted, highlights are clipped.)
/// Tern patch: sink for content processes whose frames are colour-converted on the GPU in
/// the browser process. VideoToolbox already outputs NV12 (8-bit) or P010 (10-bit) in system
/// memory, so normally nothing is converted here; software decoders (dav1d's I420) go through
/// a cheap chroma-interleave in a multithreaded `videoconvert`.
pub fn build_yuv_sink(appsink: &gstreamer::Element) -> Option<gstreamer::Element> {
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 8) as u32;
    let convert = gstreamer::ElementFactory::make("videoconvert")
        .name("servo-media-yuv-convert")
        .property("n-threads", threads)
        .build()
        .ok()?;
    let formats = gstreamer::List::new(["NV12", "P010_10LE"]);
    appsink.set_property("caps", gstreamer::Caps::builder("video/x-raw").field("format", formats).build());
    let bin = gstreamer::Bin::with_name("servo-media-yuv");
    bin.add_many([&convert, appsink]).ok()?;
    convert.link(appsink).ok()?;
    let ghost = gstreamer::GhostPad::with_target(&convert.static_pad("sink")?).ok()?;
    bin.add_pad(&ghost).ok()?;
    log::info!("servo-media: YUV video path (GPU conversion in the browser process)");
    Some(bin.upcast())
}

pub fn build_cpu_threaded_sink(appsink: &gstreamer::Element) -> Option<gstreamer::Element> {
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 8) as u32;
    let convert = gstreamer::ElementFactory::make("videoconvert")
        .name("servo-media-cpu-convert")
        .property("n-threads", threads)
        .build()
        .ok()?;
    appsink.set_property(
        "caps",
        gstreamer::Caps::builder("video/x-raw").field("format", gstreamer_video::VideoFormat::Bgra.to_str()).build(),
    );
    let bin = gstreamer::Bin::with_name("servo-media-cpu-threaded");
    bin.add_many([&convert, appsink]).ok()?;
    convert.link(appsink).ok()?;
    let ghost = gstreamer::GhostPad::with_target(&convert.static_pad("sink")?).ok()?;
    bin.add_pad(&ghost).ok()?;
    log::info!("servo-media: CPU convert video path with {threads} threads (sandboxed content process)");
    Some(bin.upcast())
}

pub fn build_gpu_download_sink(appsink: &gstreamer::Element) -> Option<gstreamer::Element> {
    for f in ["glupload", "glcolorconvert", "glshader", "gldownload"] {
        gstreamer::ElementFactory::find(f)?;
    }
    let make = |f: &str, name: &str| gstreamer::ElementFactory::make(f).name(name).build().ok();
    let upload = make("glupload", "servo-media-dl-upload")?;
    let convert_in = make("glcolorconvert", "servo-media-dl-convert-in")?;
    let shader = gstreamer::ElementFactory::make("glshader")
        .name("servo-media-hdr-dl")
        .property("vertex", HDR_VERTEX_SHADER)
        .property("fragment", HDR_FRAGMENT_SHADER)
        .build()
        .ok()?;
    set_hdr_uniforms(&shader, HdrMode::Sdr, 1000.0);
    let convert_out = make("glcolorconvert", "servo-media-dl-convert-out")?;
    let gl_bgra = gstreamer::ElementFactory::make("capsfilter")
        .property(
            "caps",
            gstreamer::Caps::builder("video/x-raw")
                .features([gstreamer_gl::CAPS_FEATURE_MEMORY_GL_MEMORY])
                .field("format", gstreamer_video::VideoFormat::Bgra.to_str())
                .build(),
        )
        .build()
        .ok()?;
    let download = make("gldownload", "servo-media-dl-download")?;
    appsink.set_property(
        "caps",
        gstreamer::Caps::builder("video/x-raw").field("format", gstreamer_video::VideoFormat::Bgra.to_str()).build(),
    );
    let bin = gstreamer::Bin::with_name("servo-media-gpu-download");
    let chain = [&upload, &convert_in, &shader, &convert_out, &gl_bgra, &download, appsink];
    bin.add_many(chain).ok()?;
    gstreamer::Element::link_many(chain).ok()?;
    let ghost = gstreamer::GhostPad::with_target(&upload.static_pad("sink")?).ok()?;
    bin.add_pad(&ghost).ok()?;
    // Pick PQ/HLG tone mapping from the incoming caps, as on the texture path.
    let shader2 = shader.clone();
    ghost.add_probe(gstreamer::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
        if let Some(gstreamer::EventView::Caps(c)) = info.event().map(|e| e.view()) {
            let (mode, peak) = hdr_mode_from_caps(c.caps());
            set_hdr_uniforms(&shader2, mode, peak);
        }
        gstreamer::PadProbeReturn::Ok
    });
    log::info!("servo-media: GPU convert + download video path (no shared GL context)");
    Some(bin.upcast())
}
