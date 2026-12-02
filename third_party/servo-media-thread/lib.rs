/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

#![deny(unsafe_code)]
//! Tern patch: remote video presentation (see `RemoteVideoFrame`).
#![allow(clippy::type_complexity)]

mod media_thread;

use std::sync::Mutex;

use euclid::default::Size2D;
use log::warn;
use malloc_size_of_derive::MallocSizeOf;
use paint_api::{
    ExternalImageSource, WebRenderExternalImageApi, WebRenderExternalImageHandlers,
    WebRenderImageHandlerType,
};
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{self, GenericCallback, GenericReceiver, GenericSender, GenericSharedMemory};
use servo_config::pref;
pub use servo_media::player::context::{GlApi, GlContext, NativeDisplay, PlayerGLContext};

use crate::media_thread::GLPlayerThread;

/// A global version of the [`WindowGLContext`] to be shared between the embedder and the
/// constellation. This is only okay to do because OpenGL contexts cannot be used across processes
/// anyway.
///
/// This avoid having to establish a depenency on `media` in `*_traits` crates.
static WINDOW_GL_CONTEXT: Mutex<WindowGLContext> = Mutex::new(WindowGLContext::inactive());

/// These are the messages that the GLPlayer thread will forward to
/// the video player which lives in htmlmediaelement
#[derive(Debug, Deserialize, Serialize)]
pub enum GLPlayerMsgForward {
    /// Tern patch: the player id and a random secret; `RemoteFrame` must carry the secret, so a
    /// content process can only present frames for players it registered.
    PlayerId(u64, u64),
    Lock(GenericSender<(u32, Size2D<i32>, usize)>),
    Unlock(),
}

/// Tern patch: a decoded YUV frame from a (sandboxed, GL-less) content process, to be colour
/// converted on the GPU in the browser process. `data` holds tightly packed planes.
#[derive(Deserialize, Serialize)]
pub struct RemoteVideoFrame {
    pub width: i32,
    pub height: i32,
    /// GStreamer format name: "NV12" or "P010_10LE".
    pub format: String,
    /// GStreamer colorimetry string (matrix, range, transfer, primaries).
    pub colorimetry: String,
    pub data: GenericSharedMemory,
}

impl std::fmt::Debug for RemoteVideoFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RemoteVideoFrame({}x{} {} {})", self.width, self.height, self.format, self.colorimetry)
    }
}

/// Browser-process GL context for remote video presentation (CGL handle, GL 3+).
static REMOTE_GL: Mutex<Option<(usize, bool)>> = Mutex::new(None);

/// GLPlayer thread Message API
///
/// These are the messages that the thread will receive from the
/// constellation, the webrender::ExternalImageHandle demultiplexor
/// implementation, or a htmlmediaelement
#[derive(Debug, Deserialize, Serialize)]
pub enum GLPlayerMsg {
    /// Registers an instantiated player in DOM
    RegisterPlayer(GenericCallback<GLPlayerMsgForward>),
    /// Tern patch: present a frame for player `id` (see [`RemoteVideoFrame`]).
    RemoteFrame(u64, u64, RemoteVideoFrame),
    /// Unregisters a player's ID
    UnregisterPlayer(u64),
    /// Locks a specific texture from a player. Lock messages are used
    /// for a correct synchronization with WebRender external image
    /// API.
    ///
    /// WR locks a external texture when it wants to use the shared
    /// texture contents.
    ///
    /// The WR client should not change the shared texture content
    /// until the Unlock call.
    ///
    /// Currently OpenGL Sync Objects are used to implement the
    /// synchronization mechanism.
    Lock(u64, GenericSender<(u32, Size2D<i32>, usize)>),
    /// Unlocks a specific texture from a player. Unlock messages are
    /// used for a correct synchronization with WebRender external
    /// image API.
    ///
    /// The WR unlocks a context when it finished reading the shared
    /// texture contents.
    ///
    /// Unlock messages are always sent after a Lock message.
    Unlock(u64),
    /// Frees all resources and closes the thread.
    Exit,
}

/// A [`PlayerGLContext`] that renders to a window. Note that if the background
/// thread is not started for this context, then it is inactive (returning
/// `Unknown` values in the trait implementation).
#[derive(Clone, Debug, Deserialize, Serialize, MallocSizeOf)]
pub struct WindowGLContext {
    /// Application's GL Context
    pub context: GlContext,
    /// Application's GL Api
    pub api: GlApi,
    /// Application's native display
    pub display: NativeDisplay,
    /// A channel to the GLPlayer thread.
    pub glplayer_thread_sender: Option<GenericSender<GLPlayerMsg>>,
}

impl WindowGLContext {
    /// Create an inactive [`WindowGLContext`].
    pub const fn inactive() -> Self {
        WindowGLContext {
            context: GlContext::Unknown,
            api: GlApi::None,
            display: NativeDisplay::Unknown,
            glplayer_thread_sender: None,
        }
    }

    pub fn register(context: Self) {
        *WINDOW_GL_CONTEXT.lock().unwrap() = context;
    }

    pub fn get() -> Self {
        WINDOW_GL_CONTEXT.lock().unwrap().clone()
    }

    /// Sends an exit message to close the GLPlayerThread.
    pub fn exit(&self) {
        self.send(GLPlayerMsg::Exit);
    }

    #[inline]
    pub fn send(&self, message: GLPlayerMsg) {
        // Don't do anything if GL accelerated playback is disabled.
        let Some(sender) = self.glplayer_thread_sender.as_ref() else {
            return;
        };

        if let Err(error) = sender.send(message) {
            warn!("Could no longer communicate with GL accelerated media threads: {error}")
        }
    }

    pub fn initialize(display: NativeDisplay, api: GlApi, context: GlContext) {
        if matches!(display, NativeDisplay::Unknown) || matches!(context, GlContext::Unknown) {
            return;
        }

        let mut window_gl_context = WINDOW_GL_CONTEXT.lock().unwrap();
        if window_gl_context.glplayer_thread_sender.is_some() {
            warn!("Not going to initialize GL accelerated media playback more than once.");
            return;
        }

        window_gl_context.context = context;
        window_gl_context.display = display;
        window_gl_context.api = api;
    }

    /// Tern patch: present video from content processes on the GPU of this (browser) process.
    /// Call before Servo is built, with the embedder's CGL context. Content processes keep
    /// software output (`GlContext::Unknown`) and send YUV frames instead.
    pub fn initialize_remote_presentation(cgl: usize, gl3: bool) {
        *REMOTE_GL.lock().unwrap() = Some((cgl, gl3));
    }

    pub fn initialize_image_handler(external_image_handlers: &mut WebRenderExternalImageHandlers) {
        #[cfg(target_os = "macos")]
        if let Some((cgl, gl3)) = *REMOTE_GL.lock().unwrap() {
            let mut window_gl_context = WINDOW_GL_CONTEXT.lock().unwrap();
            if window_gl_context.glplayer_thread_sender.is_some() {
                return;
            }
            let Some(presenter) = servo_media_gstreamer::remote_present::RemotePresenter::new(cgl, gl3) else {
                warn!("Remote video presentation unavailable (GStreamer GL missing)");
                return;
            };
            let remote = media_thread::RemotePlayers::default();
            let thread_sender =
                GLPlayerThread::start_remote(external_image_handlers.id_manager(), presenter, remote.clone());
            let image_handler = Box::new(GLPlayerExternalImages::new_remote(thread_sender.clone(), remote));
            external_image_handlers.set_handler(image_handler, WebRenderImageHandlerType::Media);
            window_gl_context.glplayer_thread_sender = Some(thread_sender);
            return;
        }
        if !pref!(media_glvideo_enabled) {
            return;
        }

        let mut window_gl_context = WINDOW_GL_CONTEXT.lock().unwrap();
        if window_gl_context.glplayer_thread_sender.is_some() {
            warn!("Not going to initialize GL accelerated media playback more than once.");
            return;
        }

        if matches!(window_gl_context.display, NativeDisplay::Unknown) ||
            matches!(window_gl_context.context, GlContext::Unknown)
        {
            return;
        }

        let thread_sender = GLPlayerThread::start(external_image_handlers.id_manager());
        let image_handler = Box::new(GLPlayerExternalImages::new(thread_sender.clone()));
        external_image_handlers.set_handler(image_handler, WebRenderImageHandlerType::Media);
        window_gl_context.glplayer_thread_sender = Some(thread_sender);
    }
}

impl PlayerGLContext for WindowGLContext {
    fn get_gl_context(&self) -> GlContext {
        match self.glplayer_thread_sender {
            Some(..) => self.context.clone(),
            None => GlContext::Unknown,
        }
    }

    fn get_native_display(&self) -> NativeDisplay {
        match self.glplayer_thread_sender {
            Some(..) => self.display.clone(),
            None => NativeDisplay::Unknown,
        }
    }

    fn get_gl_api(&self) -> GlApi {
        self.api.clone()
    }
}

/// Bridge between the webrender::ExternalImage callbacks and the
/// GLPlayerThreads.
struct GLPlayerExternalImages {
    // @FIXME(victor): this should be added when GstGLSyncMeta is
    // added
    // webrender_gl: Rc<dyn gl::Gl>,
    glplayer_channel: GenericSender<GLPlayerMsg>,
    // Used to avoid creating a new channel on each received WebRender
    // request.
    lock_channel: (
        GenericSender<(u32, Size2D<i32>, usize)>,
        GenericReceiver<(u32, Size2D<i32>, usize)>,
    ),
    /// Tern patch: remotely presented players (frames converted in this process) and the
    /// frames WebRender currently holds locked (kept alive until `unlock`).
    #[cfg(target_os = "macos")]
    remote: Option<media_thread::RemotePlayers>,
    #[cfg(target_os = "macos")]
    locked: rustc_hash::FxHashMap<u64, std::sync::Arc<servo_media_gstreamer::remote_present::PresentedFrame>>,
}

impl GLPlayerExternalImages {
    fn new(sender: GenericSender<GLPlayerMsg>) -> Self {
        Self {
            glplayer_channel: sender,
            lock_channel: generic_channel::channel().unwrap(),
            #[cfg(target_os = "macos")]
            remote: None,
            #[cfg(target_os = "macos")]
            locked: Default::default(),
        }
    }

    #[cfg(target_os = "macos")]
    fn new_remote(sender: GenericSender<GLPlayerMsg>, remote: media_thread::RemotePlayers) -> Self {
        Self { remote: Some(remote), ..Self::new(sender) }
    }
}

impl WebRenderExternalImageApi for GLPlayerExternalImages {
    fn lock(&mut self, id: u64) -> (ExternalImageSource<'_>, Size2D<i32>) {
        // Tern patch: remote presentation answers from this process, no round trip to script.
        #[cfg(target_os = "macos")]
        if let Some(remote) = &self.remote {
            let frame = remote.latest(id);
            let (texture, size) = match &frame {
                Some(f) => (f.texture_id(), Size2D::new(f.size().0, f.size().1)),
                None => (0, Size2D::new(1, 1)),
            };
            match frame {
                Some(f) => {
                    self.locked.insert(id, f);
                },
                None => {
                    self.locked.remove(&id);
                },
            }
            return (ExternalImageSource::NativeTexture(texture), size);
        }
        // The GLPlayerMsgForward::Lock message inserts a fence in the
        // GLPlayer command queue.
        self.glplayer_channel
            .send(GLPlayerMsg::Lock(id, self.lock_channel.0.clone()))
            .unwrap();
        let (image_id, size, _gl_sync) = self.lock_channel.1.recv().unwrap();
        // The next glWaitSync call is run on the WR thread and it's
        // used to synchronize the two flows of OpenGL commands in
        // order to avoid WR using a semi-ready GLPlayer texture.
        // glWaitSync doesn't block WR thread, it affects only
        // internal OpenGL subsystem.
        // self.webrender_gl
        //    .wait_sync(gl_sync as gl::GLsync, 0, gl::TIMEOUT_IGNORED);
        (ExternalImageSource::NativeTexture(image_id), size)
    }

    fn unlock(&mut self, id: u64) {
        #[cfg(target_os = "macos")]
        if self.remote.is_some() {
            self.locked.remove(&id);
            return;
        }
        self.glplayer_channel.send(GLPlayerMsg::Unlock(id)).unwrap();
    }
}
