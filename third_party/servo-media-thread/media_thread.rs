/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::thread;

use log::{trace, warn};
use paint_api::{WebRenderExternalImageIdManager, WebRenderImageHandlerType};
use rustc_hash::FxHashMap;
use servo_base::generic_channel::{self, GenericCallback, GenericSender};
use webrender_api::ExternalImageId;

/// GL player threading API entry point that lives in the
/// constellation.
use crate::{GLPlayerMsg, GLPlayerMsgForward};

/// Tern patch: per-player GPU presentation pipelines, shared between the GLPlayer thread
/// (which feeds frames) and WebRender's external-image handler (which locks textures).
#[cfg(target_os = "macos")]
#[derive(Clone, Default)]
pub(crate) struct RemotePlayers(
    std::sync::Arc<std::sync::Mutex<FxHashMap<u64, servo_media_gstreamer::remote_present::RemotePlayer>>>,
);

#[cfg(target_os = "macos")]
impl RemotePlayers {
    pub(crate) fn latest(&self, id: u64) -> Option<std::sync::Arc<servo_media_gstreamer::remote_present::PresentedFrame>> {
        self.0.lock().unwrap().get(&id).and_then(|p| p.latest())
    }
}

/// A GLPlayerThread manages the life cycle and message demultiplexing of
/// a set of video players with GL render.
pub struct GLPlayerThread {
    /// Map of live players.
    players: FxHashMap<u64, GenericCallback<GLPlayerMsgForward>>,
    /// Tern patch: per-player secret handed to the registering content process.
    secrets: FxHashMap<u64, u64>,
    /// List of registered webrender external images.
    /// We use it to get an unique ID for new players.
    external_image_id_manager: WebRenderExternalImageIdManager,
    /// Tern patch: remote presentation (None on the original GL-video path).
    #[cfg(target_os = "macos")]
    remote: Option<(servo_media_gstreamer::remote_present::RemotePresenter, RemotePlayers)>,
}

impl GLPlayerThread {
    pub fn new(external_image_id_manager: WebRenderExternalImageIdManager) -> Self {
        GLPlayerThread {
            players: Default::default(),
            secrets: Default::default(),
            external_image_id_manager,
            #[cfg(target_os = "macos")]
            remote: None,
        }
    }

    pub fn start(
        external_image_id_manager: WebRenderExternalImageIdManager,
    ) -> GenericSender<GLPlayerMsg> {
        let (sender, receiver) = generic_channel::channel().unwrap();
        thread::Builder::new()
            .name("GLPlayer".to_owned())
            .spawn(move || {
                let mut renderer = GLPlayerThread::new(external_image_id_manager);
                loop {
                    let msg = receiver.recv().unwrap();
                    let exit = renderer.handle_msg(msg);
                    if exit {
                        return;
                    }
                }
            })
            .expect("Thread spawning failed");

        sender
    }

    /// Tern patch: start the thread in remote-presentation mode.
    #[cfg(target_os = "macos")]
    pub(crate) fn start_remote(
        external_image_id_manager: WebRenderExternalImageIdManager,
        presenter: servo_media_gstreamer::remote_present::RemotePresenter,
        remote: RemotePlayers,
    ) -> GenericSender<GLPlayerMsg> {
        let (sender, receiver) = generic_channel::channel().unwrap();
        thread::Builder::new()
            .name("GLPlayer".to_owned())
            .spawn(move || {
                let mut renderer = GLPlayerThread::new(external_image_id_manager);
                renderer.remote = Some((presenter, remote));
                loop {
                    let Ok(msg) = receiver.recv() else { return };
                    if renderer.handle_msg(msg) {
                        return;
                    }
                }
            })
            .expect("Thread spawning failed");
        sender
    }

    /// Handles a generic GLPlayerMsg message
    #[inline]
    fn handle_msg(&mut self, msg: GLPlayerMsg) -> bool {
        trace!("processing {:?}", msg);
        match msg {
            GLPlayerMsg::RegisterPlayer(sender) => {
                let id = self
                    .external_image_id_manager
                    .next_id(WebRenderImageHandlerType::Media);
                self.players.insert(id.0, sender.clone());
                let mut secret = [0u8; 8];
                if getrandom::getrandom(&mut secret).is_err() {
                    warn!("No randomness for a player secret; remote frames disabled for it");
                }
                let secret = u64::from_ne_bytes(secret);
                self.secrets.insert(id.0, secret);
                sender.send(GLPlayerMsgForward::PlayerId(id.0, secret)).unwrap();
            },
            GLPlayerMsg::RemoteFrame(id, secret, frame) => {
                #[cfg(target_os = "macos")]
                if let Some((presenter, remote)) = &self.remote {
                    // Only the content process that registered the player may present for it
                    // (ids are sequential; the secret is not guessable). A zero secret means
                    // no randomness was available: refuse.
                    if secret == 0 || self.secrets.get(&id) != Some(&secret) {
                        warn!("Remote frame for an unknown player or with a wrong secret");
                        return false;
                    }
                    // Colorimetry goes into GStreamer caps: short, plain tokens only.
                    if frame.colorimetry.len() > 64 ||
                        !frame.colorimetry.bytes().all(|b| b.is_ascii_alphanumeric() || b == b':' || b == b'-')
                    {
                        warn!("Rejected remote frame colorimetry");
                        return false;
                    }
                    let mut map = remote.0.lock().unwrap();
                    let needs_new = map
                        .get(&id)
                        .is_none_or(|p| !p.matches(&frame.format, frame.width, frame.height, &frame.colorimetry));
                    if needs_new {
                        // Bounded dimensions: a compromised content process must not make
                        // this process allocate unbounded GPU memory.
                        if !(1..=8192).contains(&frame.width) || !(1..=8192).contains(&frame.height) ||
                            !matches!(frame.format.as_str(), "NV12" | "P010_10LE")
                        {
                            warn!("Rejected remote frame {:?}", frame);
                            return false;
                        }
                        map.remove(&id);
                        match servo_media_gstreamer::remote_present::RemotePlayer::new(
                            presenter, &frame.format, frame.width, frame.height, &frame.colorimetry,
                        ) {
                            Some(p) => {
                                map.insert(id, p);
                            },
                            None => {
                                warn!("Could not create a remote video pipeline for {:?}", frame);
                                return false;
                            },
                        }
                    }
                    if let Some(p) = map.get(&id) {
                        p.push(&frame.data);
                    }
                }
                #[cfg(not(target_os = "macos"))]
                let _ = (id, secret, frame);
            },
            GLPlayerMsg::UnregisterPlayer(id) => {
                #[cfg(target_os = "macos")]
                if let Some((_, remote)) = &self.remote {
                    remote.0.lock().unwrap().remove(&id);
                }
                self.external_image_id_manager.remove(&ExternalImageId(id));
                self.secrets.remove(&id);
                if self.players.remove(&id).is_none() {
                    warn!("Tried to remove an unknown player");
                }
            },
            GLPlayerMsg::Lock(id, handler_sender) => {
                if let Some(sender) = self.players.get(&id) {
                    sender.send(GLPlayerMsgForward::Lock(handler_sender)).ok();
                }
            },
            GLPlayerMsg::Unlock(id) => {
                if let Some(sender) = self.players.get(&id) {
                    sender.send(GLPlayerMsgForward::Unlock()).ok();
                }
            },
            GLPlayerMsg::Exit => return true,
        }

        false
    }
}
