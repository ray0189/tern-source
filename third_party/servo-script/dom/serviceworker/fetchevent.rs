/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Tern: <https://w3c.github.io/ServiceWorker/#fetchevent-interface>.

use std::cell::{Cell, RefCell};

use dom_struct::dom_struct;
use js::context::JSContext;
use js::realm::CurrentRealm;
use js::rust::{HandleObject, HandleValue};
use js::typedarray::ArrayBuffer;
use net_traits::service_worker::{
    ServiceWorkerControllerInfo, ServiceWorkerFetchOutcome, ServiceWorkerFetchReply,
    ServiceWorkerFetchRequest, ServiceWorkerResponse, ServiceWorkerResponseType,
};
use script_bindings::reflector::reflect_dom_object_with_proto;
use servo_base::generic_channel::GenericCallback;
use servo_url::ServoUrl;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::FetchEventBinding::{FetchEventInit, FetchEventMethods};
use crate::dom::bindings::codegen::Bindings::ResponseBinding::{
    ResponseMethods, ResponseType as DOMResponseType,
};
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::extendableevent::ExtendableEvent;
use crate::dom::fetch::request::Request;
use crate::dom::fetch::response::Response;
use crate::dom::promise::promisenativehandler::{Callback, PromiseNativeHandler};
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::serviceworkerglobalscope::ServiceWorkerGlobalScope;
use crate::realms::enter_auto_realm;

/// The answer to net, sent at most once.
type ReplySlot = RefCell<Option<(GenericCallback<ServiceWorkerFetchReply>, Option<ServiceWorkerControllerInfo>)>>;

#[dom_struct]
pub(crate) struct FetchEvent {
    extendableevent: ExtendableEvent,
    request: Dom<Request>,
    preload_response: TracedPromise,
    handled: TracedPromise,
    client_id: DOMString,
    resulting_client_id: DOMString,
    replaces_client_id: DOMString,
    /// <https://w3c.github.io/ServiceWorker/#fetchevent-respond-with-entered-flag>
    respond_with_entered: Cell<bool>,
    /// The user agent is dispatching this event (respondWith() is only allowed then).
    dispatching: Cell<bool>,
    #[no_trace]
    #[ignore_malloc_size_of = "channels"]
    reply: ReplySlot,
}

impl FetchEvent {
    #[allow(clippy::too_many_arguments)]
    fn new_with_proto(
        cx: &mut JSContext,
        global: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: Atom,
        request: &Request,
        client_id: DOMString,
        resulting_client_id: DOMString,
        replaces_client_id: DOMString,
        cancelable: bool,
    ) -> DomRoot<FetchEvent> {
        let global_scope = global.upcast();
        let preload_response = Promise::new_resolved(cx, global_scope, ());
        let handled = Promise::new(cx, global_scope);
        let event = reflect_dom_object_with_proto(
            cx,
            Box::new(FetchEvent {
                extendableevent: ExtendableEvent::new_inherited(),
                request: Dom::from_ref(request),
                preload_response: preload_response.to_traced(),
                handled: handled.to_traced(),
                client_id,
                resulting_client_id,
                replaces_client_id,
                respond_with_entered: Cell::new(false),
                dispatching: Cell::new(false),
                reply: RefCell::new(None),
            }),
            global,
            proto,
        );
        event
            .upcast::<Event>()
            .init_event(type_, false, cancelable);
        event
    }

    /// <https://w3c.github.io/ServiceWorker/#handle-fetch> step 24.3: create and dispatch a
    /// `fetch` event for a request forwarded by net.
    pub(crate) fn dispatch_for_request(
        cx: &mut JSContext,
        global: &ServiceWorkerGlobalScope,
        data: ServiceWorkerFetchRequest,
        reply: GenericCallback<ServiceWorkerFetchReply>,
        controller: Option<ServiceWorkerControllerInfo>,
    ) {
        let request = Request::new_for_fetch_event(cx, global.upcast(), &data);
        let id = |client: Option<servo_base::id::PipelineId>| {
            DOMString::from(client.map(|c| c.to_string()).unwrap_or_default())
        };
        let event = FetchEvent::new_with_proto(
            cx,
            global,
            None,
            atom!("fetch"),
            &request,
            id(data.client_id),
            id(data.resulting_client_id),
            DOMString::new(),
            true,
        );
        *event.reply.borrow_mut() = Some((reply, controller));
        let as_event = event.upcast::<Event>();
        as_event.set_trusted(true);
        event.dispatching.set(true);
        as_event.dispatch(cx, global.upcast(), false);
        event.dispatching.set(false);
        event.upcast::<ExtendableEvent>().finish_dispatch(cx);

        // Step 24.3.5-6: no respondWith(): a canceled event is a network error, otherwise the
        // request goes to the network.
        if !event.respond_with_entered.get() {
            if as_event.DefaultPrevented() {
                event.send_reply(ServiceWorkerFetchOutcome::NetworkError(
                    "fetch event canceled".to_owned(),
                ));
            } else {
                event.send_reply(ServiceWorkerFetchOutcome::Fallback);
            }
        }
    }

    fn send_reply(&self, outcome: ServiceWorkerFetchOutcome) {
        let Some((reply, controller)) = self.reply.borrow_mut().take() else {
            return;
        };
        let _ = reply.send(ServiceWorkerFetchReply {
            outcome,
            controller,
        });
    }

    /// <https://w3c.github.io/ServiceWorker/#fetch-event-respondwith> step 8.2: the promise
    /// fulfilled with `value`.
    fn response_settled(&self, cx: &mut CurrentRealm, value: HandleValue) {
        let response =
            match crate::dom::bindings::conversions::root_from_handlevalue::<Response>(cx, value) {
                Ok(response) => response,
                Err(()) => {
                    return self.send_reply(ServiceWorkerFetchOutcome::NetworkError(
                        "respondWith() was not given a Response".to_owned(),
                    ));
                },
            };
        let response_type = match response.Type() {
            DOMResponseType::Error => {
                return self.send_reply(ServiceWorkerFetchOutcome::NetworkError(
                    "respondWith() was given Response.error()".to_owned(),
                ));
            },
            // Tern: the bodies of opaque responses are not available to script, so they cannot
            // be handed back to net; the request goes to the network instead (same result for
            // pass-through fetches).
            DOMResponseType::Opaque | DOMResponseType::Opaqueredirect => {
                return self.send_reply(ServiceWorkerFetchOutcome::Fallback);
            },
            DOMResponseType::Basic => ServiceWorkerResponseType::Basic,
            DOMResponseType::Cors => ServiceWorkerResponseType::Cors,
            DOMResponseType::Default => ServiceWorkerResponseType::Default,
        };
        if response.is_disturbed() || response.is_locked() {
            return self.send_reply(ServiceWorkerFetchOutcome::NetworkError(
                "respondWith() was given a used Response".to_owned(),
            ));
        }
        let url_list = ServoUrl::parse(&response.Url().0)
            .map(|url| vec![url])
            .unwrap_or_default();
        let partial = ServiceWorkerResponse {
            response_type,
            url_list,
            status: response.Status(),
            status_text: response.StatusText().to_vec(),
            headers: response.Headers(cx).get_headers_list(),
            body: Vec::new(),
        };
        let global = self.global();
        let body = response.ArrayBuffer(cx);
        let handler = PromiseNativeHandler::new(
            cx,
            &global,
            Some(Box::new(BodyRead {
                event: Trusted::new(self),
                response: RefCell::new(Some(partial)),
            })),
            Some(Box::new(RespondWithRejected {
                event: Trusted::new(self),
            })),
        );
        body.append_native_handler(cx, &handler);
    }
}

#[derive(JSTraceable, MallocSizeOf)]
struct RespondWithFulfilled {
    #[ignore_malloc_size_of = "Trusted"]
    event: Trusted<FetchEvent>,
}

impl Callback for RespondWithFulfilled {
    fn callback(&self, cx: &mut CurrentRealm, v: HandleValue) {
        self.event.root().response_settled(cx, v);
    }
}

#[derive(JSTraceable, MallocSizeOf)]
struct RespondWithRejected {
    #[ignore_malloc_size_of = "Trusted"]
    event: Trusted<FetchEvent>,
}

impl Callback for RespondWithRejected {
    fn callback(&self, _cx: &mut CurrentRealm, _v: HandleValue) {
        self.event
            .root()
            .send_reply(ServiceWorkerFetchOutcome::NetworkError(
                "respondWith() promise rejected".to_owned(),
            ));
    }
}

#[derive(JSTraceable, MallocSizeOf)]
struct BodyRead {
    #[ignore_malloc_size_of = "Trusted"]
    event: Trusted<FetchEvent>,
    #[no_trace]
    #[ignore_malloc_size_of = "plain data"]
    response: RefCell<Option<ServiceWorkerResponse>>,
}

impl Callback for BodyRead {
    fn callback(&self, _cx: &mut CurrentRealm, v: HandleValue) {
        let Some(mut response) = self.response.borrow_mut().take() else {
            return;
        };
        if v.is_object() &&
            let Ok(buffer) = ArrayBuffer::from(v.to_object())
        {
            response.body = buffer.to_vec().unwrap_or_default();
        }
        self.event
            .root()
            .send_reply(ServiceWorkerFetchOutcome::Response(response));
    }
}

impl FetchEventMethods<crate::DomTypeHolder> for FetchEvent {
    /// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-fetchevent>
    fn Constructor(
        cx: &mut JSContext,
        global: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &FetchEventInit,
    ) -> Fallible<DomRoot<FetchEvent>> {
        let event = FetchEvent::new_with_proto(
            cx,
            global,
            proto,
            Atom::from(type_),
            &init.request,
            init.clientId.clone(),
            init.resultingClientId.clone(),
            init.replacesClientId.clone(),
            init.parent.parent.cancelable,
        );
        Ok(event)
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-request>
    fn Request(&self) -> DomRoot<Request> {
        DomRoot::from_ref(&*self.request)
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-preloadresponse>
    fn PreloadResponse(&self, cx: &mut JSContext) -> RootedPromise {
        self.preload_response.root(cx)
    }

    fn ClientId(&self) -> DOMString {
        self.client_id.clone()
    }

    fn ResultingClientId(&self) -> DOMString {
        self.resulting_client_id.clone()
    }

    fn ReplacesClientId(&self) -> DOMString {
        self.replaces_client_id.clone()
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-fetchevent-handled>
    fn Handled(&self, cx: &mut JSContext) -> RootedPromise {
        self.handled.root(cx)
    }

    /// <https://w3c.github.io/ServiceWorker/#fetch-event-respondwith>
    fn RespondWith(&self, cx: &mut JSContext, r: &Promise) -> ErrorResult {
        let event = self.upcast::<Event>();
        // Step 1. If event's dispatch flag is unset, throw an "InvalidStateError".
        // Step 2. If event's respond-with entered flag is set, throw an "InvalidStateError".
        if !self.dispatching.get() || self.respond_with_entered.get() {
            return Err(Error::InvalidState(None));
        }
        // Step 3. Add lifetime promise r to event.
        self.upcast::<ExtendableEvent>().add_lifetime_promise(cx, r);
        // Step 4-6. Stop propagation; set the respond-with entered and wait to respond flags.
        event.StopPropagation();
        event.StopImmediatePropagation();
        self.respond_with_entered.set(true);
        self.handled.resolve_native(cx, &());

        let global = self.global();
        let mut realm = enter_auto_realm(cx, &*global);
        let realm = &mut realm.current_realm();
        let handler = PromiseNativeHandler::new(
            realm,
            &global,
            Some(Box::new(RespondWithFulfilled {
                event: Trusted::new(self),
            })),
            Some(Box::new(RespondWithRejected {
                event: Trusted::new(self),
            })),
        );
        r.append_native_handler(realm, &handler);
        Ok(())
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.upcast::<Event>().IsTrusted()
    }
}
