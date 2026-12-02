/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::Arc;

use malloc_size_of_derive::MallocSizeOf;

#[derive(Clone, MallocSizeOf)]
pub enum VideoFrameData {
    Raw(#[conditional_malloc_size_of] Arc<Vec<u8>>),
    Texture(u32),
    OESTexture(u32),
    /// Tern patch: a decoded YUV frame (tightly packed planes) that the browser process
    /// colour-converts on the GPU. Used by sandboxed content processes, which have no GL.
    Yuv(#[conditional_malloc_size_of] Arc<YuvPlanes>),
}

/// Pixel layout of [`VideoFrameData::Yuv`].
#[derive(Clone, Copy, Debug, MallocSizeOf, PartialEq, Eq)]
pub enum YuvFormat {
    /// 8-bit Y plane + interleaved UV plane at half resolution.
    Nv12,
    /// 10-bit (in 16-bit little-endian words) Y plane + interleaved UV plane.
    P010,
}

impl YuvFormat {
    pub fn bytes_per_sample(self) -> usize {
        match self {
            YuvFormat::Nv12 => 1,
            YuvFormat::P010 => 2,
        }
    }

    pub fn gst_name(self) -> &'static str {
        match self {
            YuvFormat::Nv12 => "NV12",
            YuvFormat::P010 => "P010_10LE",
        }
    }
}

/// Tightly packed planes: Y (`width * height` samples) followed by UV
/// (`ceil(width / 2) * 2 * ceil(height / 2)` samples).
#[derive(MallocSizeOf)]
pub struct YuvPlanes {
    pub format: YuvFormat,
    /// GStreamer colorimetry string (e.g. "bt709", "bt2100-pq"), used for matrix and transfer.
    pub colorimetry: String,
    pub data: Vec<u8>,
}

impl YuvPlanes {
    pub fn expected_len(format: YuvFormat, width: usize, height: usize) -> usize {
        let s = format.bytes_per_sample();
        width * height * s + width.div_ceil(2) * 2 * height.div_ceil(2) * s
    }
}

pub trait Buffer: Send + Sync {
    fn to_vec(&self) -> Option<VideoFrameData>;
}

#[derive(Clone, MallocSizeOf)]
pub struct VideoFrame {
    width: i32,
    height: i32,
    data: VideoFrameData,
    #[ignore_malloc_size_of = "Difficult"]
    _buffer: Arc<dyn Buffer>,
}

impl VideoFrame {
    pub fn new(width: i32, height: i32, buffer: Arc<dyn Buffer>) -> Option<Self> {
        let data = buffer.to_vec()?;
        Some(VideoFrame {
            width,
            height,
            data,
            _buffer: buffer,
        })
    }

    pub fn get_width(&self) -> i32 {
        self.width
    }

    pub fn get_height(&self) -> i32 {
        self.height
    }

    pub fn get_data(&self) -> Arc<Vec<u8>> {
        match self.data {
            VideoFrameData::Raw(ref data) => data.clone(),
            _ => unreachable!("invalid raw data request for texture frame"),
        }
    }

    pub fn get_texture_id(&self) -> u32 {
        match self.data {
            VideoFrameData::Texture(data) | VideoFrameData::OESTexture(data) => data,
            _ => unreachable!("invalid texture id request for raw data frame"),
        }
    }

    pub fn is_gl_texture(&self) -> bool {
        matches!(
            self.data,
            VideoFrameData::Texture(_) | VideoFrameData::OESTexture(_)
        )
    }

    /// Tern patch: a YUV frame for GPU conversion in the browser process.
    pub fn is_yuv(&self) -> bool {
        matches!(self.data, VideoFrameData::Yuv(_))
    }

    pub fn get_yuv(&self) -> Option<Arc<YuvPlanes>> {
        match self.data {
            VideoFrameData::Yuv(ref planes) => Some(planes.clone()),
            _ => None,
        }
    }

    pub fn is_external_oes(&self) -> bool {
        matches!(self.data, VideoFrameData::OESTexture(_))
    }
}

pub trait VideoFrameRenderer: Send + 'static {
    fn render(&mut self, frame: VideoFrame);
}
