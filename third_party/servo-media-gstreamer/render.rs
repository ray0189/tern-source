/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::Arc;

use glib::prelude::*;
use gstreamer_video::prelude::*;
use servo_media_gstreamer_render::Render;
use servo_media_player::PlayerError;
use servo_media_player::context::PlayerGLContext;
use servo_media_player::video::{Buffer, VideoFrame, VideoFrameData, YuvFormat, YuvPlanes};

#[cfg(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd"
))]
mod platform {
    extern crate servo_media_gstreamer_render_unix;
    pub use self::servo_media_gstreamer_render_unix::RenderUnix as Render;
    use super::*;

    pub fn create_render(gl_context: Box<dyn PlayerGLContext>) -> Option<Render> {
        Render::new(gl_context)
    }
}

#[cfg(target_os = "android")]
mod platform {
    extern crate servo_media_gstreamer_render_android;
    pub use self::servo_media_gstreamer_render_android::RenderAndroid as Render;
    use super::*;

    pub fn create_render(gl_context: Box<dyn PlayerGLContext>) -> Option<Render> {
        Render::new(gl_context)
    }
}

#[cfg(target_os = "macos")]
mod platform {
    pub use crate::render_macos::RenderMacOS as Render;
    use super::*;

    pub fn create_render(gl_context: Box<dyn PlayerGLContext>) -> Option<Render> {
        Render::new(gl_context)
    }
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "android",
    target_os = "macos",
)))]
mod platform {
    use servo_media_gstreamer_render::Render as RenderTrait;
    use servo_media_player::PlayerError;
    use servo_media_player::context::PlayerGLContext;
    use servo_media_player::video::VideoFrame;

    pub struct RenderDummy();
    pub type Render = RenderDummy;

    pub fn create_render(_: Box<dyn PlayerGLContext>) -> Option<RenderDummy> {
        None
    }

    impl RenderTrait for RenderDummy {
        fn is_gl(&self) -> bool {
            false
        }

        fn build_frame(&self, _: gstreamer::Sample) -> Option<VideoFrame> {
            None
        }

        fn build_video_sink(
            &self,
            _: &gstreamer::Element,
            _: &gstreamer::Element,
        ) -> Result<(), PlayerError> {
            Err(PlayerError::Backend(
                "Not available videosink decorator".to_owned(),
            ))
        }
    }
}

struct GStreamerBuffer {
    frame: gstreamer_video::VideoFrame<gstreamer_video::video_frame::Readable>,
    stride: usize,
    row_bytes: usize,
}

impl Buffer for GStreamerBuffer {
    fn to_vec(&self) -> Option<VideoFrameData> {
        let data = self.frame.plane_data(0).ok()?;
        if self.stride == self.row_bytes {
            return Some(VideoFrameData::Raw(Arc::new(data.to_vec())));
        }
        // Whatever consumes VideoFrame expects packed lines, so we discard the
        // padding at the end of each line.
        let mut packed = Vec::with_capacity(self.row_bytes * self.frame.height() as usize);
        for row in data.chunks_exact(self.stride) {
            packed.extend_from_slice(&row[..self.row_bytes]);
        }
        Some(VideoFrameData::Raw(Arc::new(packed)))
    }
}

/// Tern patch: a decoded NV12/P010 frame packed for GPU conversion in the browser process
/// (see `render_macos::build_yuv_sink` and servo-media-thread's remote presenter).
struct YuvBuffer {
    planes: Arc<YuvPlanes>,
}

impl Buffer for YuvBuffer {
    fn to_vec(&self) -> Option<VideoFrameData> {
        Some(VideoFrameData::Yuv(self.planes.clone()))
    }
}

/// Pack a mapped NV12/P010 frame's two planes into one tight buffer (drops row padding).
fn pack_yuv(frame: &gstreamer_video::VideoFrame<gstreamer_video::video_frame::Readable>, format: YuvFormat) -> Option<Vec<u8>> {
    let (w, h) = (frame.width() as usize, frame.height() as usize);
    let s = format.bytes_per_sample();
    let mut out = Vec::with_capacity(YuvPlanes::expected_len(format, w, h));
    let rows = [(w * s, h), (w.div_ceil(2) * 2 * s, h.div_ceil(2))];
    for (plane, (row_bytes, row_count)) in rows.into_iter().enumerate() {
        let stride = usize::try_from(*frame.plane_stride().get(plane)?).ok()?;
        let data = frame.plane_data(plane as u32).ok()?;
        if stride < row_bytes || data.len() < stride * (row_count - 1) + row_bytes {
            return None;
        }
        for r in 0..row_count {
            out.extend_from_slice(&data[r * stride..r * stride + row_bytes]);
        }
    }
    Some(out)
}

/// Build a [`VideoFrame`] carrying YUV planes, if the sample is NV12 or P010.
pub(crate) fn yuv_frame_from_sample(sample: &gstreamer::Sample) -> Option<VideoFrame> {
    let caps = sample.caps()?;
    let info = gstreamer_video::VideoInfo::from_caps(caps).ok()?;
    let format = match info.format() {
        gstreamer_video::VideoFormat::Nv12 => YuvFormat::Nv12,
        gstreamer_video::VideoFormat::P01010le => YuvFormat::P010,
        _ => return None,
    };
    let buffer = sample.buffer_owned()?;
    let frame = gstreamer_video::VideoFrame::from_buffer_readable(buffer, &info).ok()?;
    let data = pack_yuv(&frame, format)?;
    let planes = YuvPlanes { format, colorimetry: info.colorimetry().to_string(), data };
    VideoFrame::new(info.width() as i32, info.height() as i32, Arc::new(YuvBuffer { planes: Arc::new(planes) }))
}

/// Tern patch: the browser process converts video on the GPU (TERN_REMOTE_VIDEO=1, set for
/// multiprocess content processes); frames are sent as YUV instead of BGRA.
pub(crate) fn remote_video() -> bool {
    std::env::var_os("TERN_REMOTE_VIDEO").is_some_and(|v| v == "1")
}

pub struct GStreamerRender {
    render: Option<platform::Render>,
}

impl GStreamerRender {
    pub fn new(gl_context: Box<dyn PlayerGLContext>) -> Self {
        GStreamerRender {
            render: platform::create_render(gl_context),
        }
    }

    pub fn is_gl(&self) -> bool {
        if let Some(render) = self.render.as_ref() {
            render.is_gl()
        } else {
            false
        }
    }

    pub fn get_frame_from_sample(&self, sample: gstreamer::Sample) -> Option<VideoFrame> {
        if let Some(render) = self.render.as_ref() {
            render.build_frame(sample)
        } else if remote_video() {
            yuv_frame_from_sample(&sample)
        } else {
            let buffer = sample.buffer_owned()?;
            let caps = sample.caps()?;
            let info = gstreamer_video::VideoInfo::from_caps(caps).ok()?;
            let frame = gstreamer_video::VideoFrame::from_buffer_readable(buffer, &info).ok()?;
            let row_bytes = info.width() as usize * 4; // BGRA => 4
            // This comes from the mapped frame, that respects GstVideoMeta.
            // Caps understate it when the decoder aligns rows, as VideoToolbox
            // does on macOS.
            let stride = usize::try_from(*frame.plane_stride().first()?)
                .ok()
                .filter(|stride| *stride >= row_bytes)?;

            VideoFrame::new(
                info.width() as i32,
                info.height() as i32,
                Arc::new(GStreamerBuffer {
                    frame,
                    stride,
                    row_bytes,
                }),
            )
        }
    }

    pub fn setup_video_sink(
        &self,
        pipeline: &gstreamer::Element,
    ) -> Result<gstreamer_app::AppSink, PlayerError> {
        let appsink = gstreamer::ElementFactory::make("appsink")
            .build()
            .map_err(|error| PlayerError::Backend(format!("appsink creation failed: {error:?}")))?
            .downcast::<gstreamer_app::AppSink>()
            .unwrap();

        if let Some(render) = self.render.as_ref() {
            render.build_video_sink(appsink.upcast_ref::<gstreamer::Element>(), pipeline)?
        } else {
            let caps = gstreamer::Caps::builder("video/x-raw")
                .field("format", gstreamer_video::VideoFormat::Bgra.to_str())
                .field("pixel-aspect-ratio", gstreamer::Fraction::from((1, 1)))
                .build();

            // Tern patch (macOS): without a shared GL context (multiprocess content
            // processes), convert on the GPU and download once instead of `videoconvert`.
            // Sandboxed content processes (TERN_SANDBOX=1) have no window-server access, so
            // no GL: decode stays on VideoToolbox, conversion runs on the CPU.
            // Order: (1) YUV to the browser process, which converts on its GPU (works
            // sandboxed); (2) GPU convert + download here (needs GL, so never sandboxed);
            // (3) multithreaded CPU conversion.
            #[cfg(target_os = "macos")]
            {
                let sandboxed = std::env::var_os("TERN_SANDBOX").is_some_and(|v| v == "1");
                let sink = if remote_video() {
                    crate::render_macos::build_yuv_sink(appsink.upcast_ref())
                } else {
                    None
                }
                .or_else(|| {
                    (!sandboxed && std::env::var_os("TERN_NO_GPU_DOWNLOAD").is_none())
                        .then(|| crate::render_macos::build_gpu_download_sink(appsink.upcast_ref()))
                        .flatten()
                })
                .or_else(|| crate::render_macos::build_cpu_threaded_sink(appsink.upcast_ref()));
                if let Some(sink) = sink {
                    pipeline.set_property("video-sink", &sink);
                    return Ok(appsink);
                }
            }
            appsink.set_caps(Some(&caps));
            pipeline.set_property("video-sink", &appsink);
        };

        Ok(appsink)
    }
}
