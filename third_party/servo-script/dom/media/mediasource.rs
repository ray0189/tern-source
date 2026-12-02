/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Tern patch: Media Source Extensions (<https://w3c.github.io/media-source/>).
//!
//! The DOM objects wrap `tern_mse`, which drives GStreamer's MSE library (`GstMediaSource`,
//! `msesrc`). Events from GStreamer threads are queued as tasks on the media element task
//! source and fired on the script thread.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::reflector::reflect_dom_object_with_proto;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::MediaSourceBinding::{
    EndOfStreamError, MediaSourceMethods, ReadyState,
};
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::eventtarget::EventTarget;
use crate::dom::sourcebuffer::SourceBuffer;
use crate::dom::sourcebufferlist::SourceBufferList;
use crate::dom::window::Window;

thread_local! {
    /// Object URLs created for media sources on this script thread: URL -> registry id.
    static OBJECT_URLS: RefCell<HashMap<String, u64>> = RefCell::new(HashMap::new());
}

/// The `tern_mse` registry id for a `blob:` URL made by `URL.createObjectURL(mediaSource)`.
pub(crate) fn lookup_object_url(url: &str) -> Option<u64> {
    OBJECT_URLS.with(|m| m.borrow().get(url).copied())
}

pub(crate) fn revoke_object_url(url: &str) -> bool {
    OBJECT_URLS.with(|m| m.borrow_mut().remove(url).is_some())
}

pub(crate) fn type_error(msg: &str) -> Error {
    Error::Type(std::ffi::CString::new(msg).unwrap_or_default())
}

pub(crate) fn mse_error(e: tern_mse::MseError) -> Error {
    match e.dom_name() {
        "InvalidStateError" => Error::InvalidState(Some(e.message().to_owned())),
        "NotSupportedError" => Error::NotSupported(Some(e.message().to_owned())),
        "QuotaExceededError" => Error::QuotaExceeded { quota: None, requested: None },
        "TypeError" => type_error(e.message()),
        _ => Error::Operation(Some(e.message().to_owned())),
    }
}

type Slot = Arc<Mutex<Option<Trusted<MediaSource>>>>;

#[dom_struct]
pub(crate) struct MediaSource {
    eventtarget: EventTarget,
    #[no_trace]
    #[ignore_malloc_size_of = "GStreamer object"]
    inner: tern_mse::MediaSource,
    registry_id: Cell<u64>,
    source_buffers: Dom<SourceBufferList>,
}

impl MediaSource {
    fn new_inherited(inner: tern_mse::MediaSource, list: &SourceBufferList) -> Self {
        Self {
            eventtarget: EventTarget::new_inherited(),
            inner,
            registry_id: Cell::new(0),
            source_buffers: Dom::from_ref(list),
        }
    }

    pub(crate) fn registry_id(&self) -> u64 {
        self.registry_id.get()
    }

    /// Remember `url` as an object URL for this media source.
    pub(crate) fn register_object_url(&self, url: &str) {
        OBJECT_URLS.with(|m| m.borrow_mut().insert(url.to_owned(), self.registry_id.get()));
    }

    fn handle(&self, cx: &mut JSContext, event: tern_mse::Event) {
        use tern_mse::Event as E;
        let name = match event {
            E::SourceOpen => "sourceopen",
            E::SourceEnded => "sourceended",
            E::SourceClose => "sourceclose",
            E::UpdateStart(id) | E::Update(id) | E::UpdateEnd(id) | E::Error(id) | E::Abort(id) => {
                let name = match event {
                    E::UpdateStart(_) => "updatestart",
                    E::Update(_) => "update",
                    E::UpdateEnd(_) => "updateend",
                    E::Error(_) => "error",
                    _ => "abort",
                };
                if let Some(sb) = self.source_buffers.find(id) {
                    sb.upcast::<EventTarget>().fire_event(cx, Atom::from(name));
                }
                return;
            },
        };
        self.upcast::<EventTarget>().fire_event(cx, Atom::from(name));
    }
}

impl MediaSourceMethods<crate::DomTypeHolder> for MediaSource {
    fn Constructor(cx: &mut JSContext, window: &Window, proto: Option<HandleObject>) -> Fallible<DomRoot<MediaSource>> {
        let slot: Slot = Arc::new(Mutex::new(None));
        let task_source = Mutex::new(window.as_global_scope().task_manager().media_element_task_source().to_sendable());
        let slot_for_events = slot.clone();
        let events: tern_mse::EventSink = Arc::new(move |event| {
            if std::env::var_os("TERN_MSE_DEBUG").is_some() {
                eprintln!("tern-mse: event {event:?}");
            }
            let Some(target) = slot_for_events.lock().unwrap().as_ref().map(|t| t.clone()) else { return };
            task_source.lock().unwrap().queue(task!(mediasource_event: move |cx| {
                target.root().handle(cx, event);
            }));
        });
        let inner = tern_mse::MediaSource::new(events).map_err(mse_error)?;
        let list = SourceBufferList::new(cx, window);
        let ms = reflect_dom_object_with_proto(cx, Box::new(MediaSource::new_inherited(inner.clone(), &list)), window, proto);
        ms.registry_id.set(tern_mse::registry::register(inner));
        *slot.lock().unwrap() = Some(Trusted::new(&*ms));
        Ok(ms)
    }

    fn SourceBuffers(&self) -> DomRoot<SourceBufferList> {
        DomRoot::from_ref(&*self.source_buffers)
    }

    fn ActiveSourceBuffers(&self) -> DomRoot<SourceBufferList> {
        DomRoot::from_ref(&*self.source_buffers)
    }

    fn ReadyState(&self) -> ReadyState {
        match self.inner.ready_state() {
            tern_mse::ReadyState::Closed => ReadyState::Closed,
            tern_mse::ReadyState::Open => ReadyState::Open,
            tern_mse::ReadyState::Ended => ReadyState::Ended,
        }
    }

    fn Duration(&self) -> f64 {
        self.inner.duration()
    }

    fn SetDuration(&self, value: f64) -> ErrorResult {
        self.inner.set_duration(value).map_err(mse_error)
    }

    event_handler!(sourceopen, GetOnsourceopen, SetOnsourceopen);
    event_handler!(sourceended, GetOnsourceended, SetOnsourceended);
    event_handler!(sourceclose, GetOnsourceclose, SetOnsourceclose);

    fn CanConstructInDedicatedWorker(_window: &Window) -> bool {
        false
    }

    fn AddSourceBuffer(&self, cx: &mut JSContext, type_: DOMString) -> Fallible<DomRoot<SourceBuffer>> {
        if std::env::var_os("TERN_MSE_DEBUG").is_some() {
            eprintln!("tern-mse: addSourceBuffer({:?})", &*type_.str());
        }
        let sb = self.inner.add_source_buffer(&type_.str()).map_err(mse_error)?;
        let global = self.global();
        let dom = SourceBuffer::new(cx, global.as_window(), sb);
        self.source_buffers.push(&dom);
        Ok(dom)
    }

    fn RemoveSourceBuffer(&self, source_buffer: &SourceBuffer) -> ErrorResult {
        if !self.source_buffers.remove(source_buffer) {
            return Err(Error::NotFound(None));
        }
        self.inner.remove_source_buffer(source_buffer.inner()).map_err(mse_error)
    }

    fn EndOfStream(&self, error: Option<EndOfStreamError>) -> ErrorResult {
        let how = match error {
            None => tern_mse::EndOfStream::Complete,
            Some(EndOfStreamError::Network) => tern_mse::EndOfStream::Network,
            Some(EndOfStreamError::Decode) => tern_mse::EndOfStream::Decode,
        };
        self.inner.end_of_stream(how).map_err(mse_error)
    }

    fn SetLiveSeekableRange(&self, start: Finite<f64>, end: Finite<f64>) -> ErrorResult {
        let (start, end) = (*start, *end);
        if self.inner.ready_state() != tern_mse::ReadyState::Open {
            return Err(Error::InvalidState(None));
        }
        if start < 0.0 || start > end {
            return Err(type_error("invalid live seekable range"));
        }
        Ok(())
    }

    fn ClearLiveSeekableRange(&self) -> ErrorResult {
        if self.inner.ready_state() != tern_mse::ReadyState::Open {
            return Err(Error::InvalidState(None));
        }
        Ok(())
    }

    fn IsTypeSupported(_window: &Window, type_: DOMString) -> bool {
        let ok = tern_mse::is_type_supported(&type_.str());
        if std::env::var_os("TERN_MSE_DEBUG").is_some() {
            eprintln!("tern-mse: isTypeSupported({:?}) = {ok}", &*type_.str());
        }
        ok
    }
}
