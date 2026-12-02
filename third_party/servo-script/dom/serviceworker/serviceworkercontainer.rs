/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::default::Default;
use std::sync::Mutex;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsval::UndefinedValue;
use js::realm::CurrentRealm;
use net_traits::service_worker::ServiceWorkerControllerInfo;
use script_bindings::cell::DomRefCell;
use script_bindings::inheritance::Castable;
use script_bindings::reflector::reflect_dom_object;
use servo_base::generic_channel::GenericCallback;
use servo_base::id::ServiceWorkerId;
use servo_constellation_traits::{
    Job, JobError, JobResult, JobResultValue, JobType, ScriptToConstellationMessage,
    ServiceWorkerAlgorithm, ServiceWorkerAlgorithmResult, ServiceWorkerRegistrationInfo,
    StructuredSerializedData,
};
use servo_url::{ImmutableOrigin, ServoUrl};

use crate::dom::bindings::codegen::Bindings::ServiceWorkerContainerBinding::{
    RegistrationOptions, ServiceWorkerContainerMethods,
};
use crate::dom::bindings::codegen::Bindings::ServiceWorkerRegistrationBinding::ServiceWorkerUpdateViaCache;
use crate::dom::bindings::error::Error;
use crate::dom::bindings::refcounted::{Trusted, TrustedPromise};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::codegen::UnionTypes::WindowProxyOrMessagePortOrServiceWorker;
use crate::dom::bindings::str::USVString;
use crate::dom::event::Event;
use crate::dom::bindings::structuredclone;
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::Promise;
use crate::dom::serviceworker::ServiceWorker;
use crate::dom::serviceworkerregistration::ServiceWorkerRegistration;
use crate::dom::types::MessageEvent;
use crate::dom::{RootedPromise, TracedPromise};

/// <https://w3c.github.io/ServiceWorker/#serviceworkercontainer>
#[dom_struct]
pub(crate) struct ServiceWorkerContainer {
    eventtarget: EventTarget,
    controller: MutNullableDom<ServiceWorker>,
    /// <https://w3c.github.io/ServiceWorker/#serviceworkercontainer-ready-promise>
    ready: DomRefCell<Option<TracedPromise>>,
    ready_resolved: Cell<bool>,
    /// A `MatchServiceWorkerRegistration` for `ready` is in flight.
    ready_query_pending: Cell<bool>,
}

/// What an algorithm result is for.
#[derive(Clone, Copy, PartialEq)]
enum Pending {
    Job,
    Match,
    Ready,
    Registrations,
}

fn update_via_cache_string(value: ServiceWorkerUpdateViaCache) -> String {
    match value {
        ServiceWorkerUpdateViaCache::Imports => "imports",
        ServiceWorkerUpdateViaCache::All => "all",
        ServiceWorkerUpdateViaCache::None => "none",
    }
    .to_owned()
}

impl ServiceWorkerContainer {
    fn new_inherited() -> ServiceWorkerContainer {
        ServiceWorkerContainer {
            eventtarget: EventTarget::new_inherited(),
            controller: Default::default(),
            ready: Default::default(),
            ready_resolved: Cell::new(false),
            ready_query_pending: Cell::new(false),
        }
    }

    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<ServiceWorkerContainer> {
        reflect_dom_object(
            cx,
            Box::new(ServiceWorkerContainer::new_inherited()),
            global,
        )
    }

    fn registration_object(
        &self,
        cx: &mut JSContext,
        info: &ServiceWorkerRegistrationInfo,
    ) -> DomRoot<ServiceWorkerRegistration> {
        self.global().get_serviceworker_registration(
            cx,
            &info.script_url,
            &info.scope_url,
            info.id,
            info.installing_worker,
            info.waiting_worker,
            info.active_worker,
        )
    }

    /// <https://w3c.github.io/ServiceWorker/#reject-job-promise>
    /// <https://w3c.github.io/ServiceWorker/#resolve-job-promise>
    fn handle_job_result(&self, cx: &mut JSContext, result: JobResult, promise: &RootedPromise) {
        match result {
            JobResult::RejectPromise(JobError::TypeError) => {
                promise.reject_error(
                    cx,
                    Error::Type(c"Failed to register a ServiceWorker".to_owned()),
                );
            },
            JobResult::RejectPromise(JobError::SecurityError) => {
                promise.reject_error(cx, Error::Security(None));
            },
            JobResult::ResolvePromise(JobResultValue::Unregister(success)) => {
                promise.resolve_native(cx, &success);
            },
            JobResult::ResolvePromise(JobResultValue::Register(info)) => {
                // Step 2.2: the service worker registration object that represents value.
                let registration = self.registration_object(cx, &info);
                promise.resolve_native(cx, &*registration);
                if info.active_worker.is_some() {
                    self.service_worker_became_active(cx, &info.scope_url);
                }
            },
        }
    }

    fn handle_algorithm_result(
        &self,
        cx: &mut JSContext,
        pending: Pending,
        promise: Option<RootedPromise>,
        result: ServiceWorkerAlgorithmResult,
    ) {
        match (result, promise) {
            (ServiceWorkerAlgorithmResult::Job(job_result), Some(promise)) => {
                self.handle_job_result(cx, job_result, &promise)
            },
            (ServiceWorkerAlgorithmResult::MatchServiceWorkerRegistration(info), promise) => {
                if pending == Pending::Ready {
                    self.ready_query_pending.set(false);
                    if let Some(info) = info &&
                        info.active_worker.is_some()
                    {
                        self.resolve_ready(cx, &info);
                    }
                    return;
                }
                let Some(promise) = promise else { return };
                // Step 8.2: If registration is null, resolve promise with undefined.
                match info {
                    None => promise.resolve_native(cx, &()),
                    Some(info) => {
                        let registration = self.registration_object(cx, &info);
                        promise.resolve_native(cx, &*registration);
                    },
                }
            },
            (ServiceWorkerAlgorithmResult::Registrations(infos), Some(promise)) => {
                let registrations: Vec<_> = infos
                    .iter()
                    .map(|info| self.registration_object(cx, info))
                    .collect();
                promise.resolve_native(cx, &registrations);
            },
            (
                ServiceWorkerAlgorithmResult::MessageFromWorker {
                    message,
                    source,
                    scope_url,
                    script_url,
                    origin,
                },
                _,
            ) => self.dispatch_message_from_worker(cx, message, source, &scope_url, &script_url, &origin),
            (ServiceWorkerAlgorithmResult::RegistrationStateChanged(_), _) => {},
            (_, None) => {},
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-client-postmessage-message-options> step 4.5,
    /// in this client.
    pub(crate) fn dispatch_message_from_worker(
        &self,
        cx: &mut JSContext,
        message: StructuredSerializedData,
        source: ServiceWorkerId,
        scope_url: &ServoUrl,
        script_url: &ServoUrl,
        origin: &ImmutableOrigin,
    ) {
        let global = self.global();
        let source = global.get_serviceworker(cx, script_url, scope_url, source);
        rooted!(&in(cx) let mut message_val = UndefinedValue());
        let Ok(ports) = structuredclone::read(cx, &global, message, message_val.handle_mut())
        else {
            self.upcast::<EventTarget>().fire_event(cx, atom!("messageerror"));
            return;
        };
        // Step 4.5.6: Dispatch an event named message at destination, using MessageEvent, with
        // its origin, source, data and ports.
        let event = MessageEvent::new(
            cx,
            &global,
            atom!("message"),
            false,
            false,
            message_val.handle(),
            origin.ascii_serialization().into(),
            Some(&WindowProxyOrMessagePortOrServiceWorker::ServiceWorker(source)),
            Default::default(),
            ports,
        );
        event.upcast::<Event>().fire(cx, self.upcast());
    }

    /// A callback for one algorithm; it resolves `promise` (if any) on this container's event
    /// loop. Callbacks given to register jobs also carry later `Client.postMessage()` messages.
    fn callback_for(
        &self,
        pending: Pending,
        promise: Option<&RootedPromise>,
    ) -> GenericCallback<ServiceWorkerAlgorithmResult> {
        let global = self.global();
        let container = Trusted::new(self);
        let promise = Mutex::new(promise.map(TrustedPromise::new));
        let task_source = global
            .task_manager()
            .dom_manipulation_task_source()
            .to_sendable();
        GenericCallback::new(move |message| {
            let result = match message {
                Ok(inner) => inner,
                Err(err) => {
                    return error!("Error in service worker algorithm result: {:?}", err);
                },
            };
            let promise = match &result {
                ServiceWorkerAlgorithmResult::MessageFromWorker { .. } |
                ServiceWorkerAlgorithmResult::RegistrationStateChanged(_) => None,
                _ => promise.lock().ok().and_then(|mut p| p.take()),
            };
            let container = container.clone();
            task_source.queue(task!(service_worker_algorithm_result: move |cx| {
                let promise = promise.map(|p| p.root(cx));
                container.root().handle_algorithm_result(cx, pending, promise, result);
            }));
        })
        .expect("Could not create callback")
    }

    fn send_algorithm(&self, algorithm: ServiceWorkerAlgorithm) -> bool {
        self.global()
            .script_to_constellation_chan()
            .send(ScriptToConstellationMessage::ServiceWorkerAlgorithm(algorithm))
            .is_ok()
    }

    /// Continuation for
    /// <https://w3c.github.io/ServiceWorker/#dom-serviceworkerregistration-unregister>
    pub(crate) fn create_and_schedule_unregister_job(
        &self,
        cx: &mut JSContext,
        storage_key: ImmutableOrigin,
        scope: ServoUrl,
        script_url: ServoUrl,
        promise: &RootedPromise,
    ) {
        let global = self.global();
        let job = Job::create_job(
            JobType::Unregister,
            scope,
            script_url,
            self.callback_for(Pending::Job, Some(promise)),
            global.creation_url(),
            None,
            storage_key,
        );
        if !self.send_algorithm(ServiceWorkerAlgorithm::Unregister(job)) {
            promise.reject_error(cx, Error::Type(c"Failed to unregister".to_owned()));
        }
    }

    /// Continuation for <https://w3c.github.io/ServiceWorker/#dom-serviceworkerregistration-update>
    pub(crate) fn create_and_schedule_update_job(
        &self,
        cx: &mut JSContext,
        storage_key: ImmutableOrigin,
        scope: ServoUrl,
        script_url: ServoUrl,
        update_via_cache: String,
        promise: &RootedPromise,
    ) {
        let global = self.global();
        let mut job = Job::create_job(
            JobType::Update,
            scope,
            script_url,
            self.callback_for(Pending::Job, Some(promise)),
            global.creation_url(),
            None,
            storage_key,
        );
        job.update_via_cache = update_via_cache;
        if !self.send_algorithm(ServiceWorkerAlgorithm::Update(job)) {
            promise.reject_error(cx, Error::Type(c"Failed to update".to_owned()));
        }
    }

    /// Tern: the client is now controlled by `controller` (navigation response or
    /// `clients.claim()`). <https://w3c.github.io/ServiceWorker/#dom-clients-claim> step 3.1.3
    /// fires `controllerchange`.
    pub(crate) fn set_controller(
        &self,
        cx: &mut JSContext,
        controller: &ServiceWorkerControllerInfo,
        fire_event: bool,
    ) {
        let worker = self.global().get_serviceworker(
            cx,
            &controller.script_url,
            &controller.scope,
            controller.worker_id,
        );
        if self
            .controller
            .get()
            .is_some_and(|current| std::ptr::eq(&*current, &*worker))
        {
            return;
        }
        worker.set_state(servo_constellation_traits::ServiceWorkerState::Activated);
        self.controller.set(Some(&worker));
        if fire_event {
            self.upcast::<EventTarget>()
                .fire_event(cx, atom!("controllerchange"));
        }
    }

    /// A worker of a registration with `scope` became active: `ready` may resolve.
    pub(crate) fn service_worker_became_active(&self, cx: &mut JSContext, scope: &ServoUrl) {
        if self.ready_resolved.get() || self.ready.borrow().is_none() {
            return;
        }
        let client_url = self.global().creation_url();
        if !client_url.as_str().starts_with(scope.as_str()) {
            return;
        }
        self.query_ready(cx);
    }

    fn query_ready(&self, _cx: &mut JSContext) {
        if self.ready_query_pending.get() {
            return;
        }
        let global = self.global();
        let Some(storage_key) = global.obtain_storage_key() else {
            return;
        };
        self.ready_query_pending.set(true);
        let mut client_url = global.creation_url();
        client_url.set_fragment(None);
        let sent = self.send_algorithm(ServiceWorkerAlgorithm::MatchServiceWorkerRegistration {
            storage_key,
            client_url,
            result_handler: self.callback_for(Pending::Ready, None),
        });
        if !sent {
            self.ready_query_pending.set(false);
        }
    }

    fn resolve_ready(&self, cx: &mut JSContext, info: &ServiceWorkerRegistrationInfo) {
        let Some(promise) = self.ready.borrow().as_ref().map(|p| p.root(cx)) else {
            return;
        };
        self.ready_resolved.set(true);
        let registration = self.registration_object(cx, info);
        promise.resolve_native(cx, &*registration);
    }
}

impl ServiceWorkerContainerMethods<crate::DomTypeHolder> for ServiceWorkerContainer {
    /// <https://w3c.github.io/ServiceWorker/#service-worker-container-controller-attribute>
    fn GetController(&self) -> Option<DomRoot<ServiceWorker>> {
        self.controller.get()
    }

    /// <https://w3c.github.io/ServiceWorker/#navigator-service-worker-ready>
    fn Ready(&self, cx: &mut JSContext) -> RootedPromise {
        if let Some(promise) = self.ready.borrow().as_ref() {
            return promise.root(cx);
        }
        let promise = Promise::new(cx, &self.global());
        *self.ready.borrow_mut() = Some(promise.to_traced());
        // Step 3: resolve once the matching registration has an active worker.
        self.query_ready(cx);
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-serviceworkercontainer-register> - A
    /// and <https://w3c.github.io/ServiceWorker/#start-register> - B
    fn Register(
        &self,
        realm: &mut CurrentRealm,
        script_url: USVString,
        options: &RegistrationOptions,
    ) -> RootedPromise {
        let global = self.global();
        let promise = Promise::new_in_realm(realm);
        let USVString(ref script_url) = script_url;

        // Tern: module service workers are not supported yet; say so instead of running the
        // script as a classic script.
        if options.type_ == crate::dom::bindings::codegen::Bindings::WorkerBinding::WorkerType::Module {
            promise.reject_error(
                realm,
                Error::Type(c"Module service workers are not supported".to_owned()),
            );
            return promise;
        }

        // A: Step 3
        let api_base_url = global.api_base_url();
        let script_url = match api_base_url.join(script_url) {
            Ok(url) => url,
            Err(_) => {
                promise.reject_error(realm, Error::Type(c"Invalid script URL".to_owned()));
                return promise;
            },
        };

        // A: Step 4-5
        let scope = match options.scope {
            Some(ref scope) => match api_base_url.join(&scope.0) {
                Ok(url) => url,
                Err(_) => {
                    promise.reject_error(realm, Error::Type(c"Invalid scope URL".to_owned()));
                    return promise;
                },
            },
            None => script_url.join("./").unwrap(),
        };
        let mut scope = scope;
        // B: Step 8: Set scopeURL's query and fragment to null.
        scope.set_fragment(None);
        scope.as_mut_url().set_query(None);
        let mut script_url = script_url;
        // B: Step 2: Set scriptURL's fragment to null.
        script_url.set_fragment(None);

        for (url, what) in [(&script_url, "Script"), (&scope, "Scope")] {
            // B: Step 3 and 6
            if !matches!(url.scheme(), "https" | "http") {
                promise.reject_error(
                    realm,
                    Error::Type(c"Only http(s) URLs can be registered".to_owned()),
                );
                return promise;
            }
            // B: Step 4 and 7
            let path = url.path().to_ascii_lowercase();
            if path.contains("%2f") || path.contains("%5c") {
                let message = if what == "Script" {
                    c"Script URL contains forbidden characters"
                } else {
                    c"Scope URL contains forbidden characters"
                };
                promise.reject_error(realm, Error::Type(message.to_owned()));
                return promise;
            }
        }

        // Step 10: Let storage key be the result of running obtain a storage key given client.
        let Some(storage_key) = global.obtain_storage_key() else {
            promise.reject_error(realm, Error::Security(None));
            return promise;
        };

        let scope_things =
            ServiceWorkerRegistration::create_scope_things(&global, script_url.clone());
        let mut job = Job::create_job(
            JobType::Register,
            scope,
            script_url,
            self.callback_for(Pending::Job, Some(&promise)),
            global.creation_url(),
            Some(scope_things),
            storage_key,
        );
        job.update_via_cache = update_via_cache_string(options.updateViaCache);

        // B: Step 14: schedule job.
        if !self.send_algorithm(ServiceWorkerAlgorithm::StartRegister(job)) {
            promise.reject_error(
                realm,
                Error::Type(c"Failed to register a ServiceWorker".to_owned()),
            );
        }
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#navigator-service-worker-getRegistration>
    fn GetRegistration(&self, realm: &mut CurrentRealm, client_url: USVString) -> RootedPromise {
        let global = self.global();
        let promise = Promise::new_in_realm(realm);
        let Some(storage_key) = global.obtain_storage_key() else {
            promise.reject_error(realm, Error::Security(None));
            return promise;
        };
        let mut client_url = match global.api_base_url().join(&client_url.0) {
            Ok(url) => url,
            Err(_) => {
                promise.reject_error(realm, Error::Type(c"Failed to parse clientURL".to_owned()));
                return promise;
            },
        };
        client_url.set_fragment(None);
        if &client_url.origin() != global.origin().immutable() {
            promise.reject_error(realm, Error::Security(None));
            return promise;
        }
        let sent = self.send_algorithm(ServiceWorkerAlgorithm::MatchServiceWorkerRegistration {
            client_url,
            storage_key,
            result_handler: self.callback_for(Pending::Match, Some(&promise)),
        });
        if !sent {
            promise.reject_error(realm, Error::Type(c"Failed to get the registration".to_owned()));
        }
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#navigator-service-worker-getRegistrations>
    fn GetRegistrations(&self, realm: &mut CurrentRealm) -> RootedPromise {
        let global = self.global();
        let promise = Promise::new_in_realm(realm);
        let Some(storage_key) = global.obtain_storage_key() else {
            promise.reject_error(realm, Error::Security(None));
            return promise;
        };
        let sent = self.send_algorithm(ServiceWorkerAlgorithm::GetRegistrations {
            storage_key,
            result_handler: self.callback_for(Pending::Registrations, Some(&promise)),
        });
        if !sent {
            promise.reject_error(realm, Error::Type(c"Failed to get registrations".to_owned()));
        }
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-serviceworkercontainer-startmessages>
    /// Tern: messages are delivered as they arrive (the client message queue is always enabled).
    fn StartMessages(&self, _cx: &mut JSContext) {}

    // <https://w3c.github.io/ServiceWorker/#dom-serviceworkercontainer-oncontrollerchange>
    event_handler!(controllerchange, GetOncontrollerchange, SetOncontrollerchange);

    // <https://w3c.github.io/ServiceWorker/#dom-serviceworkercontainer-onmessage>
    event_handler!(message, GetOnmessage, SetOnmessage);

    // <https://w3c.github.io/ServiceWorker/#dom-serviceworkercontainer-onmessageerror>
    event_handler!(messageerror, GetOnmessageerror, SetOnmessageerror);
}
