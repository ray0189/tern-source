/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

#![cfg_attr(crown, allow(crown::jscontext_first_arg))]

//! <https://w3c.github.io/ServiceWorker/#serviceworkerglobalscope-interface>
//!
//! Tern: a worker runs the script bytes its manager hands it (fetched by the Update algorithm, or
//! stored with a persisted registration), dispatches `install`, `activate`, `fetch` and `message`
//! events, and reports back to the manager (`WorkerToManager`) when extendable events settle.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, after};
#[cfg(feature = "devtools")]
use devtools_traits::DevtoolScriptControlMsg;
use dom_struct::dom_struct;
use fonts::FontContext;
use js::context::{JSContext, RawJSContext};
use js::jsapi::JS_AddInterruptCallback;
use js::jsval::UndefinedValue;
use js::realm::CurrentRealm;
use net_traits::request::InsecureRequestsPolicy;
use net_traits::service_worker::{
    ServiceWorkerControllerInfo, ServiceWorkerFetchReply, ServiceWorkerFetchRequest,
    ServiceWorkerScriptResource,
};
use rand::random;
use script_bindings::cell::DomRefCell;
use script_bindings::interfaces::HasOrigin;
use servo_base::generic_channel::{GenericCallback, RoutedReceiver};
use servo_base::id::{PipelineId, ServiceWorkerId, ServiceWorkerRegistrationId};
use servo_config::pref;
use servo_constellation_traits::{
    ServiceWorkerRegistrationInfo, ServiceWorkerState, StructuredSerializedData,
    WorkerGlobalScopeInit,
};
use servo_url::{MutableOrigin, ServoUrl};
use style::thread_state::{self, ThreadState};

use crate::dom::abstractworker::{MessageData, WorkerScriptMsg};
use crate::dom::abstractworkerglobalscope::{WorkerEventLoopMethods, run_worker_event_loop};
use crate::dom::bindings::codegen::Bindings::ServiceWorkerGlobalScopeBinding;
use crate::dom::bindings::codegen::Bindings::ServiceWorkerGlobalScopeBinding::ServiceWorkerGlobalScopeMethods;
use crate::dom::bindings::codegen::Bindings::WorkerBinding::WorkerType;
use crate::dom::bindings::codegen::UnionTypes::ClientOrServiceWorkerOrMessagePort;
use crate::dom::bindings::error::Error;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::structuredclone;
use crate::dom::bindings::trace::CustomTraceable;
use crate::dom::bindings::utils::define_all_exposed_interfaces;
use crate::dom::client::Client;
use crate::dom::clients::Clients;
use crate::dom::dedicatedworkerglobalscope::AutoWorkerReset;
use crate::dom::event::Event;
use crate::dom::eventtarget::EventTarget;
use crate::dom::extendableevent::{ExtendableEvent, LifetimeKind};
use crate::dom::extendablemessageevent::ExtendableMessageEvent;
use crate::dom::fetchevent::FetchEvent;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::serviceworker::ServiceWorker;
use crate::dom::serviceworker_manager::Internal;
use crate::dom::serviceworkerregistration::ServiceWorkerRegistration;
#[cfg(feature = "webgpu")]
use crate::dom::webgpu::identityhub::IdentityHub;
use crate::dom::windowclient::WindowClient;
use crate::dom::worker::TrustedWorkerAddress;
use crate::dom::workerglobalscope::{
    WorkerDebuggerGlobalScope, WorkerDevtoolsControlMsg, WorkerGlobalScope,
};
use crate::messaging::{CommonScriptMsg, ScriptEventLoopSender};
use crate::realms::enter_auto_realm;
use crate::runtime::script_runtime::{IntroductionType, Runtime, ThreadSafeJSContext};
use crate::scripting::fetching_options::ScriptFetchOptions;
use crate::scripting::script_execution::{RethrowErrors, ScriptOptions};
use crate::tasks::task_queue::{QueuedTask, QueuedTaskConversion, TaskQueue};

/// A window client, as reported by the manager.
#[derive(Clone, Debug, MallocSizeOf)]
pub(crate) struct ClientData {
    pub(crate) pipeline_id: PipelineId,
    pub(crate) url: ServoUrl,
    pub(crate) top_level: bool,
    pub(crate) controlled: bool,
}

/// Answer to a `Clients` query.
#[derive(MallocSizeOf)]
pub(crate) enum ClientsResult {
    Clients(Vec<ClientData>),
    InvalidState,
}

/// A `Clients` method waiting for the manager.
#[derive(Clone, JSTraceable, MallocSizeOf)]
pub(crate) enum ClientsQuery {
    Get(String),
    MatchAll { include_uncontrolled: bool },
    Claim,
}

/// A request forwarded by net, to dispatch as a `fetch` event.
pub(crate) struct FetchEventData {
    pub(crate) request: ServiceWorkerFetchRequest,
    pub(crate) reply: GenericCallback<ServiceWorkerFetchReply>,
    pub(crate) controller: Option<ServiceWorkerControllerInfo>,
}

/// Everything a worker thread needs to start.
pub(crate) struct WorkerStart {
    pub(crate) script_url: ServoUrl,
    pub(crate) source: Vec<u8>,
    pub(crate) imported_scripts: Vec<ServiceWorkerScriptResource>,
    pub(crate) installed: bool,
    pub(crate) state: ServiceWorkerState,
    pub(crate) scope_url: ServoUrl,
    pub(crate) registration_info: ServiceWorkerRegistrationInfo,
    pub(crate) worker_id: ServiceWorkerId,
    pub(crate) init: WorkerGlobalScopeInit,
    pub(crate) manager_sender: Sender<Internal>,
}

/// Messages from a worker to its manager.
pub(crate) enum WorkerToManager {
    Noop,
    ScriptEvaluated {
        worker_id: ServiceWorkerId,
        ok: bool,
    },
    InstallFinished {
        worker_id: ServiceWorkerId,
        ok: bool,
        imported_scripts: Vec<ServiceWorkerScriptResource>,
    },
    ActivateFinished {
        worker_id: ServiceWorkerId,
    },
    SkipWaiting {
        worker_id: ServiceWorkerId,
    },
    Claim {
        worker_id: ServiceWorkerId,
        promise_id: u64,
    },
    MatchAll {
        worker_id: ServiceWorkerId,
        promise_id: u64,
        include_uncontrolled: bool,
    },
    PostMessage {
        client: PipelineId,
        data: StructuredSerializedData,
        source: ServiceWorkerId,
    },
    Update {
        worker_id: ServiceWorkerId,
    },
    /// The worker thread ended (normally or by a panic).
    WorkerExited {
        worker_id: ServiceWorkerId,
    },
}

/// Tells the manager when a worker thread ends, including by a panic.
struct ExitGuard {
    sender: Sender<Internal>,
    worker_id: ServiceWorkerId,
}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        let _ = self.sender.send(Internal::FromWorker(WorkerToManager::WorkerExited {
            worker_id: self.worker_id,
        }));
    }
}

/// Messages used to control service worker event loop
#[derive(MallocSizeOf)]
pub(crate) enum ServiceWorkerScriptMsg {
    /// Message common to all workers
    CommonWorker(WorkerScriptMsg),
    /// `postMessage()` from a page.
    Message {
        #[ignore_malloc_size_of = "message data"]
        data: MessageData,
        client: ClientData,
    },
    /// A request to dispatch as a `fetch` event.
    Fetch(#[ignore_malloc_size_of = "request"] Box<FetchEventData>),
    /// Run the `install` event.
    Install,
    /// Run the `activate` event.
    Activate,
    /// The worker's state changed.
    StateChanged(#[ignore_malloc_size_of = "plain enum"] ServiceWorkerState),
    /// A `Clients` query was answered.
    ClientsResult(u64, ClientsResult),
    /// Wake-up call from the task queue.
    WakeUp,
    /// Message to set online state on service worker
    SetNetworkOnlineState(bool),
}

impl QueuedTaskConversion for ServiceWorkerScriptMsg {
    fn pipeline_id(&self) -> Option<PipelineId> {
        // Workers always return None, since the pipeline_id is only used to check for document activity,
        // and this check does not apply to worker event-loops.
        None
    }

    fn into_queued_task(self) -> Option<QueuedTask> {
        let script_msg = match self {
            ServiceWorkerScriptMsg::CommonWorker(WorkerScriptMsg::Common(script_msg)) => script_msg,
            _ => return None,
        };
        let (event_category, task, pipeline_id, task_source) = match script_msg {
            CommonScriptMsg::Task(category, boxed, pipeline_id, task_source) => {
                (category, boxed, pipeline_id, task_source)
            },
            _ => return None,
        };
        Some(QueuedTask {
            worker: None,
            event_category,
            task,
            pipeline_id,
            task_source,
        })
    }

    fn from_queued_task(queued_task: QueuedTask) -> Self {
        let script_msg = CommonScriptMsg::Task(
            queued_task.event_category,
            queued_task.task,
            queued_task.pipeline_id,
            queued_task.task_source,
        );
        ServiceWorkerScriptMsg::CommonWorker(WorkerScriptMsg::Common(script_msg))
    }

    fn inactive_msg() -> Self {
        // Inactive is only relevant in the context of a browsing-context event-loop.
        panic!("Workers should never receive messages marked as inactive");
    }

    fn wake_up_msg() -> Self {
        ServiceWorkerScriptMsg::WakeUp
    }

    fn is_wake_up(&self) -> bool {
        matches!(self, ServiceWorkerScriptMsg::WakeUp)
    }
}

/// Messages sent from the owning registration.
pub(crate) enum ServiceWorkerControlMsg {
    /// Shutdown.
    Exit,
}

pub(crate) enum MixedMessage {
    ServiceWorker(ServiceWorkerScriptMsg),
    #[cfg(feature = "devtools")]
    Devtools(DevtoolScriptControlMsg),
    Control(ServiceWorkerControlMsg),
    Timer,
}

#[dom_struct]
pub(crate) struct ServiceWorkerGlobalScope {
    workerglobalscope: WorkerGlobalScope,

    #[no_trace]
    task_queue: TaskQueue<ServiceWorkerScriptMsg>,

    own_sender: Sender<ServiceWorkerScriptMsg>,

    /// A port on which a single "time-out" message can be received,
    /// indicating the sw should stop running,
    /// while still draining the task-queue
    // and running all enqueued, and not cancelled, tasks.
    #[no_trace]
    time_out_port: Receiver<Instant>,

    #[no_trace]
    #[ignore_malloc_size_of = "channel"]
    manager_sender: Sender<Internal>,

    #[no_trace]
    scope_url: ServoUrl,

    /// A receiver of control messages,
    /// currently only used to signal shutdown.
    #[no_trace]
    control_receiver: Receiver<ServiceWorkerControlMsg>,

    #[no_trace]
    worker_id: ServiceWorkerId,

    #[no_trace]
    registration_info: ServiceWorkerRegistrationInfo,

    #[no_trace]
    #[ignore_malloc_size_of = "plain enum"]
    state: DomRefCell<ServiceWorkerState>,

    /// The worker was installed: `importScripts()` uses the stored scripts.
    installed: Cell<bool>,

    /// <https://w3c.github.io/ServiceWorker/#dfn-script-resource-map> (imported scripts).
    #[no_trace]
    #[ignore_malloc_size_of = "script bytes"]
    imported_scripts: DomRefCell<Vec<ServiceWorkerScriptResource>>,

    clients: MutNullableDom<Clients>,
    registration: MutNullableDom<ServiceWorkerRegistration>,
    service_worker: MutNullableDom<ServiceWorker>,

    /// `Clients` promises waiting for the manager.
    pending_client_queries: DomRefCell<HashMap<u64, (TracedPromise, ClientsQuery)>>,
    next_query_id: Cell<u64>,
}

impl WorkerEventLoopMethods for ServiceWorkerGlobalScope {
    type WorkerMsg = ServiceWorkerScriptMsg;
    type ControlMsg = ServiceWorkerControlMsg;
    type Event = MixedMessage;

    fn task_queue(&self) -> &TaskQueue<ServiceWorkerScriptMsg> {
        &self.task_queue
    }

    fn handle_event(&self, event: MixedMessage, cx: &mut JSContext) -> bool {
        self.handle_mixed_message(event, cx)
    }

    fn handle_worker_post_event(
        &self,
        _worker: &TrustedWorkerAddress,
    ) -> Option<AutoWorkerReset<'_>> {
        None
    }

    fn from_control_msg(msg: ServiceWorkerControlMsg) -> MixedMessage {
        MixedMessage::Control(msg)
    }

    fn from_worker_msg(msg: ServiceWorkerScriptMsg) -> MixedMessage {
        MixedMessage::ServiceWorker(msg)
    }

    #[cfg(feature = "devtools")]
    fn from_devtools_msg(msg: DevtoolScriptControlMsg) -> MixedMessage {
        MixedMessage::Devtools(msg)
    }

    fn from_timer_msg() -> MixedMessage {
        MixedMessage::Timer
    }

    fn control_receiver(&self) -> &Receiver<ServiceWorkerControlMsg> {
        &self.control_receiver
    }
}

impl ServiceWorkerGlobalScope {
    #[allow(clippy::too_many_arguments)]
    fn new_inherited(
        start: &WorkerStart,
        init: WorkerGlobalScopeInit,
        runtime: Runtime,
        own_sender: Sender<ServiceWorkerScriptMsg>,
        receiver: Receiver<ServiceWorkerScriptMsg>,
        time_out_port: Receiver<Instant>,
        control_receiver: Receiver<ServiceWorkerControlMsg>,
        closing: Arc<AtomicBool>,
        font_context: Arc<FontContext>,
    ) -> ServiceWorkerGlobalScope {
        ServiceWorkerGlobalScope {
            workerglobalscope: WorkerGlobalScope::new_inherited(
                init,
                DOMString::new(),
                WorkerType::Classic,
                start.script_url.clone(),
                runtime,
                None::<RoutedReceiver<WorkerDevtoolsControlMsg>>,
                closing,
                #[cfg(feature = "webgpu")]
                Arc::new(IdentityHub::default()),
                InsecureRequestsPolicy::DoNotUpgrade,
                font_context,
                Some(ScriptEventLoopSender::ServiceWorker(own_sender.clone())),
            ),
            task_queue: TaskQueue::new(receiver),
            own_sender,
            time_out_port,
            manager_sender: start.manager_sender.clone(),
            scope_url: start.scope_url.clone(),
            control_receiver,
            worker_id: start.worker_id,
            registration_info: start.registration_info.clone(),
            state: DomRefCell::new(start.state.clone()),
            installed: Cell::new(start.installed),
            imported_scripts: DomRefCell::new(start.imported_scripts.clone()),
            clients: Default::default(),
            registration: Default::default(),
            service_worker: Default::default(),
            pending_client_queries: Default::default(),
            next_query_id: Cell::new(1),
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#run-service-worker-algorithm>
    #[expect(unsafe_code)]
    pub(crate) fn run_serviceworker_scope(
        start: WorkerStart,
        own_sender: Sender<ServiceWorkerScriptMsg>,
        receiver: Receiver<ServiceWorkerScriptMsg>,
        control_receiver: Receiver<ServiceWorkerControlMsg>,
        context_sender: Sender<ThreadSafeJSContext>,
        closing: Arc<AtomicBool>,
        font_context: Arc<FontContext>,
    ) -> JoinHandle<()> {
        thread::Builder::new()
            .name(format!("SW:{}", start.script_url.debug_compact()))
            .spawn(move || {
                let _exit_guard = ExitGuard {
                    sender: start.manager_sender.clone(),
                    worker_id: start.worker_id,
                };
                thread_state::initialize(ThreadState::SCRIPT | ThreadState::IN_WORKER);
                let runtime = Runtime::new(None);
                // SAFETY: We are in a new thread, so this first cx.
                // It is OK to have it separated of runtime here,
                // because it will never outlive it (runtime destruction happens at the end of this function
                let mut cx = unsafe { runtime.cx() };
                let cx = &mut cx;
                let context_for_interrupt = runtime.thread_safe_js_context();
                let _ = context_sender.send(context_for_interrupt);

                // Service workers are time limited
                // https://w3c.github.io/ServiceWorker/#service-worker-lifetime
                let sw_lifetime_timeout = pref!(dom_serviceworker_timeout_seconds) as u64;
                let time_out_port = after(Duration::new(sw_lifetime_timeout, 0));

                let mut init = start.init.clone();
                init.origin = start.scope_url.origin();
                let worker_id = start.worker_id;
                let manager_sender = start.manager_sender.clone();
                let script_url = start.script_url.clone();
                let source = String::from_utf8_lossy(&start.source).into_owned();

                let scope = Box::new(ServiceWorkerGlobalScope::new_inherited(
                    &start,
                    init,
                    runtime,
                    own_sender,
                    receiver,
                    time_out_port,
                    control_receiver,
                    closing,
                    font_context,
                ));
                let origin = scope.origin();
                let service_worker_global_scope =
                    ServiceWorkerGlobalScopeBinding::Wrap::<crate::DomTypeHolder>(cx, &origin, scope);
                #[cfg(feature = "devtools")]
                service_worker_global_scope
                    .upcast::<WorkerGlobalScope>()
                    .init_debugger_global(None::<&WorkerDebuggerGlobalScope>, cx);

                let worker_global_scope = service_worker_global_scope.upcast::<WorkerGlobalScope>();
                let global_scope = service_worker_global_scope.upcast::<GlobalScope>();

                unsafe {
                    // Handle interrupt requests
                    JS_AddInterruptCallback(cx.raw_cx(), Some(interrupt_callback));
                }

                let evaluated = {
                    let mut realm = enter_auto_realm(cx, worker_global_scope);
                    let mut realm = realm.current_realm();
                    define_all_exposed_interfaces(&mut realm, global_scope);

                    let script = global_scope.create_a_classic_script(
                        &mut realm,
                        source.into(),
                        script_url,
                        ScriptOptions::External,
                        ScriptFetchOptions::default_classic_script(),
                        Some(IntroductionType::WORKER),
                        1,
                    );
                    global_scope
                        .run_a_classic_script(&mut realm, script, RethrowErrors::No, None)
                        .is_ok()
                };
                let _ = manager_sender.send(Internal::FromWorker(WorkerToManager::ScriptEvaluated {
                    worker_id,
                    ok: evaluated,
                }));

                if evaluated {
                    let reporter_name = format!("service-worker-reporter-{}", random::<u64>());
                    global_scope.mem_profiler_chan().run_with_memory_reporting(
                        || {
                            // Run the responsible event loop until it is destroyed, which
                            // happens after the closing flag is set to true.
                            while !worker_global_scope.is_closing() &&
                                !service_worker_global_scope.has_timed_out()
                            {
                                run_worker_event_loop(&*service_worker_global_scope, None, cx);
                            }
                        },
                        reporter_name,
                        service_worker_global_scope.event_loop_sender(),
                        CommonScriptMsg::CollectReports,
                    );
                }

                global_scope.tear_down();
                worker_global_scope.clear_js_runtime();
            })
            .expect("Thread spawning failed")
    }

    fn handle_mixed_message(&self, msg: MixedMessage, cx: &mut JSContext) -> bool {
        match msg {
            #[cfg(feature = "devtools")]
            MixedMessage::Devtools(msg) => self
                .upcast::<WorkerGlobalScope>()
                .handle_devtools_message(msg, cx),
            MixedMessage::ServiceWorker(msg) => {
                self.handle_script_event(msg, cx);
            },
            MixedMessage::Control(ServiceWorkerControlMsg::Exit) => {
                return false;
            },
            MixedMessage::Timer => {},
        }
        true
    }

    fn has_timed_out(&self) -> bool {
        // TODO: https://w3c.github.io/ServiceWorker/#service-worker-lifetime
        false
    }

    fn send_to_manager(&self, msg: WorkerToManager) {
        let _ = self.manager_sender.send(Internal::FromWorker(msg));
    }

    fn handle_script_event(&self, msg: ServiceWorkerScriptMsg, cx: &mut JSContext) {
        use self::ServiceWorkerScriptMsg::*;

        match msg {
            Message { data, client } => {
                let scope = self.upcast::<WorkerGlobalScope>();
                let target = self.upcast();

                let mut realm = enter_auto_realm(cx, scope);
                let cx = &mut realm.current_realm();

                rooted!(&in(cx) let mut message = UndefinedValue());
                let client = WindowClient::new(
                    cx,
                    scope.upcast(),
                    self.manager_sender.clone(),
                    client,
                    self.worker_id,
                );
                let client = DomRoot::upcast::<Client>(client);
                if let Ok(ports) =
                    structuredclone::read(cx, scope.upcast(), *data.data, message.handle_mut())
                {
                    ExtendableMessageEvent::dispatch_jsval(
                        cx,
                        target,
                        scope.upcast(),
                        message.handle(),
                        Some(&ClientOrServiceWorkerOrMessagePort::Client(client)),
                        ports,
                    );
                } else {
                    ExtendableMessageEvent::dispatch_error(cx, target, scope.upcast());
                }
            },
            CommonWorker(WorkerScriptMsg::DOMMessage(_)) => {
                // Page messages arrive as `Message` (with their client).
            },
            CommonWorker(WorkerScriptMsg::Common(msg)) => {
                self.upcast::<WorkerGlobalScope>().process_event(msg, cx);
            },
            Fetch(data) => {
                let data = *data;
                let mut realm = enter_auto_realm(cx, self.upcast::<WorkerGlobalScope>());
                let cx = &mut realm.current_realm();
                FetchEvent::dispatch_for_request(cx, self, data.request, data.reply, data.controller);
            },
            Install => self.dispatch_lifecycle_event(cx, stylo_atoms::Atom::from("install"), LifetimeKind::Install),
            Activate => {
                self.dispatch_lifecycle_event(cx, stylo_atoms::Atom::from("activate"), LifetimeKind::Activate)
            },
            StateChanged(state) => {
                *self.state.borrow_mut() = state.clone();
                if let Some(worker) = self.service_worker.get() {
                    worker.set_state(state);
                    worker.upcast::<EventTarget>().fire_event(cx, atom!("statechange"));
                }
            },
            ClientsResult(id, result) => self.handle_clients_result(cx, id, result),
            WakeUp => {},
            SetNetworkOnlineState(online) => {
                self.upcast::<WorkerGlobalScope>()
                    .set_network_online_state(online);
            },
        }
    }

    pub(crate) fn event_loop_sender(&self) -> ScriptEventLoopSender {
        ScriptEventLoopSender::ServiceWorker(self.own_sender.clone())
    }

    /// <https://w3c.github.io/ServiceWorker/#installation-algorithm> step 11 and
    /// <https://w3c.github.io/ServiceWorker/#activation-algorithm> step 10.
    fn dispatch_lifecycle_event(&self, cx: &mut JSContext, name: stylo_atoms::Atom, kind: LifetimeKind) {
        let mut realm = enter_auto_realm(cx, self.upcast::<WorkerGlobalScope>());
        let cx = &mut realm.current_realm();
        let event = ExtendableEvent::new(cx, self, name, false, false);
        event.set_lifetime(kind);
        let as_event = event.upcast::<Event>();
        as_event.set_trusted(true);
        as_event.dispatch(cx, self.upcast(), false);
        event.finish_dispatch(cx);
    }

    /// All lifetime promises of an `install` / `activate` event settled.
    pub(crate) fn lifetime_settled(&self, _cx: &mut JSContext, kind: LifetimeKind, ok: bool) {
        match kind {
            LifetimeKind::Install => {
                self.installed.set(true);
                self.send_to_manager(WorkerToManager::InstallFinished {
                    worker_id: self.worker_id,
                    ok,
                    imported_scripts: self.imported_scripts.borrow().clone(),
                });
            },
            LifetimeKind::Activate => {
                self.send_to_manager(WorkerToManager::ActivateFinished {
                    worker_id: self.worker_id,
                });
            },
        }
    }

    /// Tern: once installed, `importScripts()` uses the stored scripts
    /// (<https://w3c.github.io/ServiceWorker/#importscripts>).
    pub(crate) fn stored_import(&self, url: &ServoUrl) -> Option<Vec<u8>> {
        if !self.installed.get() {
            return None;
        }
        self.imported_scripts
            .borrow()
            .iter()
            .find(|script| &script.url == url)
            .map(|script| script.source.clone())
    }

    /// Records a script imported before installation completed.
    pub(crate) fn record_import(&self, url: &ServoUrl, source: &[u8]) {
        if self.installed.get() {
            return;
        }
        let mut scripts = self.imported_scripts.borrow_mut();
        if scripts.iter().any(|script| &script.url == url) {
            return;
        }
        scripts.push(ServiceWorkerScriptResource {
            url: url.clone(),
            source: source.to_vec(),
        });
    }

    /// Asks the manager about clients; the answer resolves `promise`.
    pub(crate) fn query_clients(&self, promise: &RootedPromise, query: ClientsQuery) {
        let id = self.next_query_id.get();
        self.next_query_id.set(id + 1);
        self.pending_client_queries
            .borrow_mut()
            .insert(id, (promise.to_traced(), query.clone()));
        let msg = match query {
            ClientsQuery::Claim => WorkerToManager::Claim {
                worker_id: self.worker_id,
                promise_id: id,
            },
            ClientsQuery::Get(_) => WorkerToManager::MatchAll {
                worker_id: self.worker_id,
                promise_id: id,
                include_uncontrolled: true,
            },
            ClientsQuery::MatchAll {
                include_uncontrolled,
            } => WorkerToManager::MatchAll {
                worker_id: self.worker_id,
                promise_id: id,
                include_uncontrolled,
            },
        };
        self.send_to_manager(msg);
    }

    fn handle_clients_result(&self, cx: &mut JSContext, id: u64, result: ClientsResult) {
        let Some((promise, query)) = self.pending_client_queries.borrow_mut().remove(&id) else {
            return;
        };
        let promise = promise.root(cx);
        let mut realm = enter_auto_realm(cx, self.upcast::<WorkerGlobalScope>());
        let cx = &mut realm.current_realm();
        let clients = match result {
            ClientsResult::InvalidState => {
                promise.reject_error(cx, Error::InvalidState(None));
                return;
            },
            ClientsResult::Clients(clients) => clients,
        };
        let make = |cx: &mut CurrentRealm, data: ClientData| {
            WindowClient::new(
                cx,
                self.upcast(),
                self.manager_sender.clone(),
                data,
                self.worker_id,
            )
        };
        match query {
            ClientsQuery::Claim => promise.resolve_native(cx, &()),
            ClientsQuery::Get(wanted) => {
                match clients
                    .into_iter()
                    .find(|client| client.pipeline_id.to_string() == wanted)
                {
                    Some(client) => {
                        let client = make(cx, client);
                        promise.resolve_native(cx, &client);
                    },
                    None => promise.resolve_native(cx, &()),
                }
            },
            ClientsQuery::MatchAll { .. } => {
                let objects: Vec<DomRoot<WindowClient>> =
                    clients.into_iter().map(|client| make(cx, client)).collect();
                promise.resolve_native(cx, &objects);
            },
        }
    }

    pub(crate) fn request_update(&self) {
        self.send_to_manager(WorkerToManager::Update {
            worker_id: self.worker_id,
        });
    }
}

#[expect(unsafe_code)]
unsafe extern "C" fn interrupt_callback(cx: *mut RawJSContext) -> bool {
    // SAFETY: it is safe to construct a JSContext from engine hook.
    let mut cx = unsafe { JSContext::from_ptr(std::ptr::NonNull::new(cx).unwrap()) };
    let mut realm = CurrentRealm::assert(&mut cx);

    let global = GlobalScope::from_current_realm(&mut realm);
    let worker =
        DomRoot::downcast::<WorkerGlobalScope>(global).expect("global is not a worker scope");
    assert!(worker.is::<ServiceWorkerGlobalScope>());

    // A false response causes the script to terminate
    !worker.is_closing()
}

impl ServiceWorkerGlobalScopeMethods<crate::DomTypeHolder> for ServiceWorkerGlobalScope {
    /// <https://w3c.github.io/ServiceWorker/#service-worker-global-scope-clients>
    fn Clients(&self, cx: &mut JSContext) -> DomRoot<Clients> {
        self.clients.or_init(|| Clients::new(cx, self.upcast()))
    }

    /// <https://w3c.github.io/ServiceWorker/#service-worker-global-scope-registration>
    fn Registration(&self, cx: &mut JSContext) -> DomRoot<ServiceWorkerRegistration> {
        if let Some(registration) = self.registration.get() {
            return registration;
        }
        let info = &self.registration_info;
        let registration = self.upcast::<GlobalScope>().get_serviceworker_registration(
            cx,
            &info.script_url,
            &self.scope_url,
            info.id,
            info.installing_worker,
            info.waiting_worker,
            info.active_worker,
        );
        self.registration.set(Some(&registration));
        registration
    }

    /// <https://w3c.github.io/ServiceWorker/#service-worker-global-scope-serviceworker>
    fn ServiceWorker(&self, cx: &mut JSContext) -> DomRoot<ServiceWorker> {
        if let Some(worker) = self.service_worker.get() {
            return worker;
        }
        let script_url = self.upcast::<WorkerGlobalScope>().get_url().clone();
        let worker = self.upcast::<GlobalScope>().get_serviceworker(
            cx,
            &script_url,
            &self.scope_url,
            self.worker_id,
        );
        worker.set_state(self.state.borrow().clone());
        self.service_worker.set(Some(&worker));
        worker
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-skipwaiting>
    fn SkipWaiting(&self, cx: &mut JSContext) -> RootedPromise {
        let promise = Promise::new(cx, self.upcast());
        self.send_to_manager(WorkerToManager::SkipWaiting {
            worker_id: self.worker_id,
        });
        promise.resolve_native(cx, &());
        promise
    }

    // https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-oninstall
    event_handler!(install, GetOninstall, SetOninstall);

    // https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-onactivate
    event_handler!(activate, GetOnactivate, SetOnactivate);

    // https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-onfetch
    event_handler!(fetch, GetOnfetch, SetOnfetch);

    // https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-onmessage
    event_handler!(message, GetOnmessage, SetOnmessage);

    // https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-onmessageerror
    event_handler!(messageerror, GetOnmessageerror, SetOnmessageerror);
}

impl HasOrigin for ServiceWorkerGlobalScope {
    fn origin(&self) -> MutableOrigin {
        self.upcast::<WorkerGlobalScope>().origin()
    }
}
