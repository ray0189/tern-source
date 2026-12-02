/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::realm::CurrentRealm;
use js::rust::{HandleObject, HandleValue};
use script_bindings::reflector::reflect_dom_object_with_proto;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::ExtendableEventBinding::{
    ExtendableEventInit, ExtendableEventMethods,
};
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::promise::Promise;
use crate::dom::promise::promisenativehandler::{Callback, PromiseNativeHandler};
use crate::dom::serviceworkerglobalscope::ServiceWorkerGlobalScope;
use crate::realms::enter_auto_realm;

/// Tern: what the end of an extendable event's lifetime means to the service worker.
#[derive(Clone, Copy, Debug, JSTraceable, MallocSizeOf, PartialEq)]
pub(crate) enum LifetimeKind {
    Install,
    Activate,
}

// https://w3c.github.io/ServiceWorker/#extendable-event
#[dom_struct]
pub(crate) struct ExtendableEvent {
    event: Event,
    /// <https://w3c.github.io/ServiceWorker/#extendableevent-pending-promises-count>
    pending_promises: Cell<usize>,
    /// One of the extend lifetime promises was rejected.
    rejected: Cell<bool>,
    /// The event has been dispatched (waitUntil is only allowed during dispatch or while
    /// promises are pending).
    dispatched: Cell<bool>,
    /// Tern: who is told when all lifetime promises settled.
    lifetime: Cell<Option<LifetimeKind>>,
}

impl ExtendableEvent {
    pub(crate) fn new_inherited() -> ExtendableEvent {
        ExtendableEvent {
            event: Event::new_inherited(),
            pending_promises: Cell::new(0),
            rejected: Cell::new(false),
            dispatched: Cell::new(false),
            lifetime: Cell::new(None),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        type_: Atom,
        bubbles: bool,
        cancelable: bool,
    ) -> DomRoot<ExtendableEvent> {
        Self::new_with_proto(cx, worker, None, type_, bubbles, cancelable)
    }

    fn new_with_proto(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: Atom,
        bubbles: bool,
        cancelable: bool,
    ) -> DomRoot<ExtendableEvent> {
        let ev = reflect_dom_object_with_proto(
            cx,
            Box::new(ExtendableEvent::new_inherited()),
            worker,
            proto,
        );
        {
            let event = ev.upcast::<Event>();
            event.init_event(type_, bubbles, cancelable);
        }
        ev
    }

    pub(crate) fn set_lifetime(&self, kind: LifetimeKind) {
        self.lifetime.set(Some(kind));
    }

    /// <https://w3c.github.io/ServiceWorker/#extendableevent-active>
    fn is_active(&self) -> bool {
        !self.dispatched.get() || self.pending_promises.get() > 0
    }

    /// Called after the event was dispatched by the user agent.
    pub(crate) fn finish_dispatch(&self, cx: &mut JSContext) {
        self.dispatched.set(true);
        self.maybe_settled(cx);
    }

    /// <https://w3c.github.io/ServiceWorker/#add-lifetime-promise>
    pub(crate) fn add_lifetime_promise(&self, cx: &mut JSContext, promise: &Promise) {
        self.pending_promises.set(self.pending_promises.get() + 1);
        let global = self.global();
        let mut realm = enter_auto_realm(cx, &*global);
        let realm = &mut realm.current_realm();
        let handler = PromiseNativeHandler::new(
            realm,
            &global,
            Some(Box::new(LifetimeSettled {
                event: Trusted::new(self),
                rejected: false,
            })),
            Some(Box::new(LifetimeSettled {
                event: Trusted::new(self),
                rejected: true,
            })),
        );
        promise.append_native_handler(realm, &handler);
    }

    fn promise_settled(&self, cx: &mut JSContext, rejected: bool) {
        if rejected {
            self.rejected.set(true);
        }
        self.pending_promises
            .set(self.pending_promises.get().saturating_sub(1));
        self.maybe_settled(cx);
    }

    fn maybe_settled(&self, cx: &mut JSContext) {
        if self.is_active() {
            return;
        }
        let Some(kind) = self.lifetime.take() else {
            return;
        };
        let global = self.global();
        if let Some(scope) = global.downcast::<ServiceWorkerGlobalScope>() {
            scope.lifetime_settled(cx, kind, !self.rejected.get());
        }
    }
}

#[derive(JSTraceable, MallocSizeOf)]
struct LifetimeSettled {
    #[ignore_malloc_size_of = "Trusted"]
    event: Trusted<ExtendableEvent>,
    rejected: bool,
}

impl Callback for LifetimeSettled {
    fn callback(&self, cx: &mut CurrentRealm, _v: HandleValue) {
        self.event.root().promise_settled(cx, self.rejected);
    }
}

impl ExtendableEventMethods<crate::DomTypeHolder> for ExtendableEvent {
    /// <https://w3c.github.io/ServiceWorker/#dom-extendableevent-extendableevent>
    fn Constructor(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &ExtendableEventInit,
    ) -> Fallible<DomRoot<ExtendableEvent>> {
        Ok(ExtendableEvent::new_with_proto(
            cx,
            worker,
            proto,
            Atom::from(type_),
            init.parent.bubbles,
            init.parent.cancelable,
        ))
    }

    /// <https://w3c.github.io/ServiceWorker/#wait-until-method>
    fn WaitUntil(&self, cx: &mut JSContext, val: HandleValue) -> ErrorResult {
        // Step 1. If event's isTrusted attribute is false, throw an "InvalidStateError".
        if !self.event.IsTrusted() {
            return Err(Error::InvalidState(None));
        }
        // Step 2. If event is not active, throw an "InvalidStateError" DOMException.
        if !self.is_active() {
            return Err(Error::InvalidState(None));
        }
        // Step 3. Add lifetime promise f to event.
        let promise = Promise::resolve_or_wrap_promise(cx, val, &self.global());
        self.add_lifetime_promise(cx, &promise);
        Ok(())
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }
}
