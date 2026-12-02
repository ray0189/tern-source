/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The service worker manager of one origin (<https://w3c.github.io/ServiceWorker/#algorithms>).
//!
//! Tern rewrite. The manager runs in its own (unprivileged) process in multiprocess mode and owns:
//! - the registrations of its origin, their installing/waiting/active workers and the job queue
//!   (register, update, unregister) with the Update, Install, Try Activate and Activate
//!   algorithms;
//! - one script thread per running worker (started on demand, also from the scripts stored with a
//!   persisted registration, so that a service worker answers fetches after a restart and
//!   offline);
//! - the clients each registration controls, and the fetches net forwards
//!   (<https://w3c.github.io/ServiceWorker/#handle-fetch>).
//!
//! Messages to the constellation go through a per-origin callback created by the constellation,
//! which checks every request against this manager's origin.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::BytesMut;
use crossbeam_channel::{Receiver, Sender, select, unbounded};
use fonts::FontContext;
use http::HeaderValue;
use mime::Mime;
use net_traits::blob_url_store::UrlWithBlobClaim;
use net_traits::request::{
    CacheMode, CredentialsMode, Destination, RedirectMode, Referrer, RequestBuilder, RequestMode,
    ServiceWorkersMode,
};
use net_traits::service_worker::{
    MAX_PERSISTED_SCRIPT_BYTES, ServiceWorkerControllerInfo, ServiceWorkerFetchDispatch,
    ServiceWorkerFetchOutcome, ServiceWorkerFetchReply, ServiceWorkerRegistrationRecord,
    ServiceWorkerScriptResource,
};
use net_traits::{FetchMetadata, FetchResponseMsg, fetch_async};
use servo_base::generic_channel::{self, GenericCallback, GenericSender, RoutedReceiver};
use servo_base::id::{PipelineNamespace, ServiceWorkerId, ServiceWorkerRegistrationId, WorkerId};
use servo_config::pref;
use servo_constellation_traits::{
    DOMMessage, Job, JobError, JobResult, JobResultValue, JobType, SWManagerSenders,
    ServiceWorkerAlgorithm, ServiceWorkerAlgorithmResult, ServiceWorkerClientInfo,
    ServiceWorkerManagerFactory, ServiceWorkerManagerMsg, ServiceWorkerMsg,
    ServiceWorkerRegistrationInfo, ServiceWorkerState, StructuredSerializedData,
    WorkerGlobalScopeInit,
};
use servo_url::{ImmutableOrigin, ServoUrl};
use uuid::Uuid;

use crate::dom::abstractworker::MessageData;
use crate::dom::serviceworkerglobalscope::{
    ClientData, ClientsResult, FetchEventData, ServiceWorkerControlMsg, ServiceWorkerGlobalScope,
    ServiceWorkerScriptMsg, WorkerStart, WorkerToManager,
};
use crate::runtime::script_runtime::ThreadSafeJSContext;

/// <https://w3c.github.io/ServiceWorker/#soft-update>: at most one update check per day.
const UPDATE_CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;
/// How long the manager waits for the constellation to answer a clients query.
const CONSTELLATION_REPLY_TIMEOUT: Duration = Duration::from_secs(5);
const JS_MIME_ESSENCES: &[&str] = &[
    "application/ecmascript",
    "application/javascript",
    "application/x-ecmascript",
    "application/x-javascript",
    "text/ecmascript",
    "text/javascript",
    "text/javascript1.0",
    "text/javascript1.1",
    "text/javascript1.2",
    "text/javascript1.3",
    "text/javascript1.4",
    "text/javascript1.5",
    "text/jscript",
    "text/livescript",
    "text/x-ecmascript",
    "text/x-javascript",
];

enum Message {
    FromConstellation(Box<ServiceWorkerMsg>),
    Fetch(ServiceWorkerFetchDispatch),
    Internal(Internal),
}

/// Events produced inside this process.
pub(crate) enum Internal {
    FromWorker(WorkerToManager),
    ScriptFetched {
        scope: ServoUrl,
        result: Result<FetchedScript, JobError>,
    },
}

pub(crate) struct FetchedScript {
    url: ServoUrl,
    source: Vec<u8>,
    /// The `Service-Worker-Allowed` header.
    allowed_scope: Option<String>,
}

/// A running worker thread.
struct RunningWorker {
    sender: Sender<ServiceWorkerScriptMsg>,
    control_sender: Sender<ServiceWorkerControlMsg>,
    join_handle: Option<JoinHandle<()>>,
    context: ThreadSafeJSContext,
    closing: Arc<AtomicBool>,
    /// The script has been evaluated; events can be dispatched.
    ready: bool,
    /// Messages waiting for `ready`.
    queue: Vec<ServiceWorkerScriptMsg>,
}

impl Drop for RunningWorker {
    /// <https://html.spec.whatwg.org/multipage/#terminate-a-worker>
    fn drop(&mut self) {
        let _ = self.control_sender.send(ServiceWorkerControlMsg::Exit);
        self.closing.store(true, Ordering::SeqCst);
        self.context.request_interrupt_callback();
        if let Some(handle) = self.join_handle.take() &&
            handle.join().is_err()
        {
            warn!("Failed to join on service worker thread.");
        }
    }
}

/// <https://w3c.github.io/ServiceWorker/#dfn-service-worker>
struct Worker {
    id: ServiceWorkerId,
    script_url: ServoUrl,
    state: ServiceWorkerState,
    /// <https://w3c.github.io/ServiceWorker/#dfn-script-resource-map>
    script: Vec<u8>,
    imported_scripts: Vec<ServiceWorkerScriptResource>,
    /// The worker has been installed (its imported scripts are known).
    installed: bool,
    /// <https://w3c.github.io/ServiceWorker/#dfn-skip-waiting-flag>
    skip_waiting: bool,
    running: Option<RunningWorker>,
}

impl Worker {
    fn new(script_url: ServoUrl, script: Vec<u8>) -> Worker {
        Worker {
            id: ServiceWorkerId::new(),
            script_url,
            state: ServiceWorkerState::Parsed,
            script,
            imported_scripts: Vec::new(),
            installed: false,
            skip_waiting: false,
            running: None,
        }
    }
}

/// <https://w3c.github.io/ServiceWorker/#service-worker-registration-concept>
struct Registration {
    id: ServiceWorkerRegistrationId,
    scope: ServoUrl,
    update_via_cache: String,
    installing: Option<Worker>,
    waiting: Option<Worker>,
    active: Option<Worker>,
    /// Clients whose active service worker is `active`.
    clients: HashSet<servo_base::id::PipelineId>,
    /// Seconds since the epoch of the last update check.
    last_update_check: u64,
    navigation_preload_enabled: bool,
    /// The job being run (register/update), if any; others wait in `queue`.
    current_job: Option<Job>,
    queue: VecDeque<Job>,
    /// Fetches waiting for the active worker to be activated.
    pending_fetches: Vec<(ServiceWorkerFetchDispatch, Option<ServiceWorkerControllerInfo>)>,
    /// The page that registered it, for `Client.postMessage()` without a client id.
    registering_client: Option<GenericCallback<ServiceWorkerAlgorithmResult>>,
}

impl Registration {
    fn new(scope: ServoUrl, update_via_cache: String) -> Registration {
        Registration {
            id: ServiceWorkerRegistrationId::new(),
            scope,
            update_via_cache,
            installing: None,
            waiting: None,
            active: None,
            clients: HashSet::new(),
            last_update_check: 0,
            navigation_preload_enabled: false,
            current_job: None,
            queue: VecDeque::new(),
            pending_fetches: Vec::new(),
            registering_client: None,
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#get-newest-worker>
    fn newest_worker(&self) -> Option<&Worker> {
        self.installing
            .as_ref()
            .or(self.waiting.as_ref())
            .or(self.active.as_ref())
    }

    fn info(&self, storage_key: &ImmutableOrigin) -> ServiceWorkerRegistrationInfo {
        ServiceWorkerRegistrationInfo {
            id: self.id,
            installing_worker: self.installing.as_ref().map(|w| w.id),
            waiting_worker: self.waiting.as_ref().map(|w| w.id),
            active_worker: self.active.as_ref().map(|w| w.id),
            storage_key: storage_key.clone(),
            scope_url: self.scope.clone(),
            script_url: self
                .newest_worker()
                .map(|w| w.script_url.clone())
                .unwrap_or_else(|| self.scope.clone()),
            update_via_cache: self.update_via_cache.clone(),
        }
    }

    fn controller_info(&self) -> Option<ServiceWorkerControllerInfo> {
        let active = self.active.as_ref()?;
        Some(ServiceWorkerControllerInfo {
            registration_id: self.id,
            scope: self.scope.clone(),
            script_url: active.script_url.clone(),
            worker_id: active.id,
        })
    }

    fn worker_mut(&mut self, id: ServiceWorkerId) -> Option<&mut Worker> {
        [&mut self.installing, &mut self.waiting, &mut self.active]
            .into_iter()
            .flatten()
            .find(|w| w.id == id)
    }
}

/// A structure managing all registrations and workers for a given origin.
pub struct ServiceWorkerManager {
    origin: ImmutableOrigin,
    /// <https://w3c.github.io/ServiceWorker/#dfn-scope-to-registration-map>
    registrations: HashMap<ServoUrl, Registration>,
    constellation_sender: GenericCallback<ServiceWorkerManagerMsg>,
    own_port: RoutedReceiver<ServiceWorkerMsg>,
    fetch_port: RoutedReceiver<ServiceWorkerFetchDispatch>,
    internal_sender: Sender<Internal>,
    internal_port: Receiver<Internal>,
    worker_init: WorkerGlobalScopeInit,
    font_context: Arc<FontContext>,
    online: bool,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

fn send_job_result(job: &Job, result: JobResult) {
    if job
        .client
        .send(ServiceWorkerAlgorithmResult::Job(result))
        .is_err()
    {
        warn!("Failed to send a service worker job result to script.");
    }
}

/// <https://w3c.github.io/ServiceWorker/#scope-match-algorithm>
fn scope_matches(scope: &ServoUrl, url: &ServoUrl) -> bool {
    let mut url = url.clone();
    url.set_fragment(None);
    scope.origin() == url.origin() && url.as_str().starts_with(scope.as_str())
}

impl ServiceWorkerManager {
    #[allow(clippy::too_many_arguments)]
    fn new(
        origin: ImmutableOrigin,
        constellation_sender: GenericCallback<ServiceWorkerManagerMsg>,
        worker_init: WorkerGlobalScopeInit,
        persisted_registrations: Vec<ServiceWorkerRegistrationRecord>,
        own_port: RoutedReceiver<ServiceWorkerMsg>,
        fetch_port: RoutedReceiver<ServiceWorkerFetchDispatch>,
        font_context: Arc<FontContext>,
    ) -> ServiceWorkerManager {
        // Install a pipeline-namespace in the current thread.
        PipelineNamespace::auto_install();

        let (internal_sender, internal_port) = unbounded();
        let online = worker_init.online;
        let mut manager = ServiceWorkerManager {
            origin: origin.clone(),
            registrations: HashMap::new(),
            constellation_sender,
            own_port,
            fetch_port,
            internal_sender,
            internal_port,
            worker_init,
            font_context,
            online,
        };

        // Registrations persisted in the profile: their active worker runs from the stored
        // scripts (<https://w3c.github.io/ServiceWorker/#user-agent-shutdown>).
        for record in persisted_registrations {
            if !record.is_valid_for(&origin) {
                continue;
            }
            let mut registration = Registration::new(record.scope.clone(), record.update_via_cache);
            registration.last_update_check = record.last_update_check;
            registration.navigation_preload_enabled = record.navigation_preload_enabled;
            let mut worker = Worker::new(record.script_url, record.script.source);
            worker.imported_scripts = record.imported_scripts;
            worker.installed = true;
            worker.state = ServiceWorkerState::Activated;
            registration.active = Some(worker);
            manager.registrations.insert(record.scope, registration);
        }
        manager
    }

    fn handle_messages(&mut self) {
        while let Some(message) = self.receive_message() {
            let should_continue = match message {
                Message::FromConstellation(msg) => self.handle_message_from_constellation(*msg),
                Message::Fetch(dispatch) => {
                    self.handle_fetch(dispatch);
                    true
                },
                Message::Internal(event) => {
                    self.handle_internal(event);
                    true
                },
            };
            if !should_continue {
                break;
            }
        }
        // Signal shut-down to every worker, and join on their threads.
        self.registrations.clear();
    }

    fn receive_message(&mut self) -> Option<Message> {
        select! {
            recv(self.own_port) -> msg => match msg {
                Ok(Ok(msg)) => Some(Message::FromConstellation(Box::new(msg))),
                _ => None,
            },
            recv(self.fetch_port) -> msg => match msg {
                Ok(Ok(dispatch)) => Some(Message::Fetch(dispatch)),
                Ok(Err(error)) => {
                    warn!("Bad fetch dispatch: {error:?}");
                    Some(Message::Internal(Internal::FromWorker(WorkerToManager::Noop)))
                },
                Err(_) => None,
            },
            recv(self.internal_port) -> msg => msg.ok().map(Message::Internal),
        }
    }

    fn send_to_constellation(&self, msg: ServiceWorkerManagerMsg) {
        if self.constellation_sender.send(msg).is_err() {
            warn!("Failed to send a message from the service worker manager to the constellation.");
        }
    }

    fn handle_message_from_constellation(&mut self, msg: ServiceWorkerMsg) -> bool {
        match msg {
            ServiceWorkerMsg::Timeout(_scope) => {},
            ServiceWorkerMsg::ForwardDOMMessage(msg, scope_url) => {
                self.forward_dom_message(msg, scope_url);
            },
            ServiceWorkerMsg::ForwardWorkerMessage {
                data,
                url,
                source,
                origin: _,
                client,
            } => self.post_message_to_client(data, url, source, client),
            ServiceWorkerMsg::HandleAlgorithm(algorithm) => match algorithm {
                ServiceWorkerAlgorithm::StartRegister(job) => self.schedule_job(job),
                ServiceWorkerAlgorithm::Update(job) => self.schedule_job(job),
                ServiceWorkerAlgorithm::Unregister(job) => self.handle_unregister_job(job),
                ServiceWorkerAlgorithm::MatchServiceWorkerRegistration {
                    storage_key,
                    client_url,
                    result_handler,
                } => {
                    let info = self
                        .matching_registration(&storage_key, &client_url)
                        .map(|registration| registration.info(&self.origin));
                    let _ = result_handler
                        .send(ServiceWorkerAlgorithmResult::MatchServiceWorkerRegistration(info));
                },
                ServiceWorkerAlgorithm::GetRegistrations {
                    storage_key,
                    result_handler,
                } => {
                    let infos = if storage_key == self.origin {
                        self.registrations
                            .values()
                            .filter(|r| r.newest_worker().is_some())
                            .map(|r| r.info(&self.origin))
                            .collect()
                    } else {
                        Vec::new()
                    };
                    let _ =
                        result_handler.send(ServiceWorkerAlgorithmResult::Registrations(infos));
                },
            },
            ServiceWorkerMsg::Exit => return false,
            ServiceWorkerMsg::SetNetworkOnlineState(online) => {
                self.online = online;
                for worker in self.all_workers() {
                    if let Some(running) = &worker.running {
                        let _ = running
                            .sender
                            .send(ServiceWorkerScriptMsg::SetNetworkOnlineState(online));
                    }
                }
            },
            ServiceWorkerMsg::ClientClosed(client) => {
                let scopes: Vec<_> = self
                    .registrations
                    .iter_mut()
                    .filter_map(|(scope, registration)| {
                        registration.clients.remove(&client).then(|| scope.clone())
                    })
                    .collect();
                for scope in scopes {
                    // The active worker may have lost its last client.
                    self.try_activate(&scope);
                }
            },
        }
        true
    }

    fn all_workers(&self) -> impl Iterator<Item = &Worker> {
        self.registrations.values().flat_map(|r| {
            [r.installing.as_ref(), r.waiting.as_ref(), r.active.as_ref()]
                .into_iter()
                .flatten()
        })
    }

    /// <https://w3c.github.io/ServiceWorker/#match-service-worker-registration>
    fn matching_registration(
        &self,
        storage_key: &ImmutableOrigin,
        client_url: &ServoUrl,
    ) -> Option<&Registration> {
        if storage_key != &self.origin {
            return None;
        }
        self.registrations
            .values()
            .filter(|r| scope_matches(&r.scope, client_url) && r.newest_worker().is_some())
            .max_by_key(|r| r.scope.as_str().len())
    }

    // ---------------------------------------------------------------------------------------
    // Jobs.

    /// <https://w3c.github.io/ServiceWorker/#schedule-job>
    fn schedule_job(&mut self, job: Job) {
        // Register step 1-3 (security checks) run before the job enters a queue.
        if job.storage_key != self.origin ||
            !job.script_url.origin().is_potentially_trustworthy() ||
            job.script_url.origin() != job.referrer.origin() ||
            job.scope_url.origin() != job.referrer.origin() ||
            job.scope_url.origin() != self.origin
        {
            send_job_result(&job, JobResult::RejectPromise(JobError::SecurityError));
            return;
        }
        if !matches!(job.update_via_cache.as_str(), "imports" | "all" | "none") {
            send_job_result(&job, JobResult::RejectPromise(JobError::TypeError));
            return;
        }
        let registration = self
            .registrations
            .entry(job.scope_url.clone())
            .or_insert_with(|| Registration::new(job.scope_url.clone(), job.update_via_cache.clone()));
        if registration.current_job.is_some() {
            registration.queue.push_back(job);
            return;
        }
        self.run_job(job);
    }

    fn run_job(&mut self, job: Job) {
        let scope = job.scope_url.clone();
        let Some(registration) = self.registrations.get_mut(&scope) else {
            send_job_result(&job, JobResult::RejectPromise(JobError::TypeError));
            return;
        };
        match job.job_type {
            JobType::Register => {
                // <https://w3c.github.io/ServiceWorker/#register-algorithm> step 5: an existing
                // registration with the same script resolves without an update.
                if let Some(newest) = registration.newest_worker() &&
                    newest.script_url == job.script_url &&
                    registration.update_via_cache == job.update_via_cache
                {
                    send_job_result(
                        &job,
                        JobResult::ResolvePromise(JobResultValue::Register(
                            registration.info(&self.origin),
                        )),
                    );
                    self.finish_job(&scope);
                    return;
                }
                registration.update_via_cache = job.update_via_cache.clone();
                if registration.registering_client.is_none() {
                    registration.registering_client = Some(job.client.clone());
                }
            },
            JobType::Update => {
                // <https://w3c.github.io/ServiceWorker/#update-algorithm> steps 2-4.
                let Some(newest) = registration.newest_worker() else {
                    send_job_result(&job, JobResult::RejectPromise(JobError::TypeError));
                    self.finish_job(&scope);
                    return;
                };
                if newest.script_url != job.script_url {
                    send_job_result(&job, JobResult::RejectPromise(JobError::TypeError));
                    self.finish_job(&scope);
                    return;
                }
            },
            JobType::Unregister => {
                unreachable!("unregister jobs are not queued");
            },
        }
        let update_via_cache = registration.update_via_cache.clone();
        registration.current_job = Some(job.clone());
        self.fetch_script(scope, job, update_via_cache);
    }

    /// <https://w3c.github.io/ServiceWorker/#finish-job>
    fn finish_job(&mut self, scope: &ServoUrl) {
        let next = {
            let Some(registration) = self.registrations.get_mut(scope) else {
                return;
            };
            registration.current_job = None;
            registration.queue.pop_front()
        };
        // A registration whose first install failed is removed.
        if let Some(registration) = self.registrations.get(scope) &&
            registration.newest_worker().is_none() &&
            next.is_none()
        {
            self.registrations.remove(scope);
            return;
        }
        if let Some(job) = next {
            self.run_job(job);
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#update-algorithm> steps 5-8: fetch the main script
    /// (in a helper thread; the result comes back as `Internal::ScriptFetched`).
    fn fetch_script(&self, scope: ServoUrl, job: Job, update_via_cache: String) {
        let mut headers = http::HeaderMap::new();
        headers.insert("service-worker", HeaderValue::from_static("script"));
        let request = RequestBuilder::new(
            None,
            UrlWithBlobClaim::from_url_without_having_claimed_blob(job.script_url.clone()),
            Referrer::ReferrerUrl(job.referrer.clone()),
        )
        .destination(Destination::ServiceWorker)
        .credentials_mode(CredentialsMode::Include)
        .mode(RequestMode::SameOrigin)
        .redirect_mode(RedirectMode::Error)
        .service_workers_mode(ServiceWorkersMode::None)
        .origin(self.origin.clone())
        .pipeline_id(Some(self.worker_init.pipeline_id))
        .headers(headers)
        .cache_mode(if update_via_cache == "all" {
            CacheMode::Default
        } else {
            CacheMode::NoCache
        });

        let (chunk_sender, chunk_receiver) = unbounded();
        fetch_async(
            &self.worker_init.resource_threads.core_thread,
            request,
            None,
            Box::new(move |msg| {
                let _ = chunk_sender.send(msg);
            }),
        );
        let internal_sender = self.internal_sender.clone();
        let script_url = job.script_url;
        let spawned = thread::Builder::new()
            .name("SWScriptFetch".to_owned())
            .spawn(move || {
                let result = collect_script(chunk_receiver, script_url);
                let _ = internal_sender.send(Internal::ScriptFetched { scope, result });
            });
        if spawned.is_err() {
            warn!("Failed to spawn the service worker script fetch thread.");
        }
    }

    fn handle_internal(&mut self, event: Internal) {
        match event {
            Internal::ScriptFetched { scope, result } => self.script_fetched(scope, result),
            Internal::FromWorker(msg) => self.handle_worker_message(msg),
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#update-algorithm> steps 9-17.
    fn script_fetched(&mut self, scope: ServoUrl, result: Result<FetchedScript, JobError>) {
        let Some(registration) = self.registrations.get_mut(&scope) else {
            return;
        };
        let Some(job) = registration.current_job.clone() else {
            return;
        };
        registration.last_update_check = now_secs();
        let script = match result {
            Ok(script) => script,
            Err(error) => {
                send_job_result(&job, JobResult::RejectPromise(error));
                self.finish_job(&scope);
                return;
            },
        };

        // Step 9.7-9.9: the scope must be within the maximum scope (the script's directory, or
        // the `Service-Worker-Allowed` header).
        let max_scope = match &script.allowed_scope {
            Some(allowed) => script.url.join(allowed).ok(),
            None => script.url.join("./").ok(),
        };
        let Some(max_scope) = max_scope.filter(|max| max.origin() == self.origin) else {
            send_job_result(&job, JobResult::RejectPromise(JobError::SecurityError));
            self.finish_job(&scope);
            return;
        };
        if !scope.path().starts_with(max_scope.path()) {
            send_job_result(&job, JobResult::RejectPromise(JobError::SecurityError));
            self.finish_job(&scope);
            return;
        }

        // Step 12: a byte-for-byte identical script is not an update.
        let registration = self.registrations.get_mut(&scope).expect("checked above");
        if let Some(newest) = registration.newest_worker() &&
            newest.script_url == job.script_url &&
            newest.script == script.source
        {
            send_job_result(
                &job,
                JobResult::ResolvePromise(JobResultValue::Register(
                    registration.info(&self.origin),
                )),
            );
            self.persist(&scope);
            self.finish_job(&scope);
            return;
        }

        // Steps 13-17: a new worker; run its script, then install it.
        let worker = Worker::new(job.script_url.clone(), script.source);
        registration.installing = None;
        let worker_id = worker.id;
        // The worker is kept as installing while its script runs (state "parsed").
        registration.installing = Some(worker);
        if !self.start_worker(&scope, worker_id) {
            if let Some(registration) = self.registrations.get_mut(&scope) {
                registration.installing = None;
            }
            send_job_result(&job, JobResult::RejectPromise(JobError::TypeError));
            self.finish_job(&scope);
        }
    }

    /// Starts the thread of a worker; it reports `ScriptEvaluated` once the script ran.
    fn start_worker(&mut self, scope: &ServoUrl, worker_id: ServiceWorkerId) -> bool {
        let online = self.online;
        let mut init = self.worker_init.clone();
        init.worker_id = WorkerId(Uuid::new_v4());
        init.online = online;
        let internal_sender = self.internal_sender.clone();
        let font_context = self.font_context.clone();
        let Some(registration) = self.registrations.get_mut(scope) else {
            return false;
        };
        let registration_info = registration.info(&self.origin);
        let Some(worker) = registration.worker_mut(worker_id) else {
            return false;
        };
        if worker.running.is_some() {
            return true;
        }
        let (sender, receiver) = unbounded();
        let (control_sender, control_receiver) = unbounded();
        let (context_sender, context_receiver) = unbounded();
        let closing = Arc::new(AtomicBool::new(false));
        let start = WorkerStart {
            script_url: worker.script_url.clone(),
            source: worker.script.clone(),
            imported_scripts: worker.imported_scripts.clone(),
            installed: worker.installed,
            state: worker.state.clone(),
            scope_url: scope.clone(),
            registration_info,
            worker_id,
            init,
            manager_sender: internal_sender,
        };
        let join_handle = ServiceWorkerGlobalScope::run_serviceworker_scope(
            start,
            sender.clone(),
            receiver,
            control_receiver,
            context_sender,
            closing.clone(),
            font_context,
        );
        let Ok(context) = context_receiver.recv() else {
            return false;
        };
        worker.running = Some(RunningWorker {
            sender,
            control_sender,
            join_handle: Some(join_handle),
            context,
            closing,
            ready: false,
            queue: Vec::new(),
        });
        true
    }

    /// Sends a message to a worker, starting it (and queueing the message) if needed.
    fn send_to_worker(&mut self, scope: &ServoUrl, worker_id: ServiceWorkerId, msg: ServiceWorkerScriptMsg) {
        let needs_start = self
            .registrations
            .get_mut(scope)
            .and_then(|r| r.worker_mut(worker_id))
            .is_some_and(|w| w.running.is_none());
        if needs_start && !self.start_worker(scope, worker_id) {
            return;
        }
        let Some(running) = self
            .registrations
            .get_mut(scope)
            .and_then(|r| r.worker_mut(worker_id))
            .and_then(|w| w.running.as_mut())
        else {
            return;
        };
        if running.ready {
            let _ = running.sender.send(msg);
        } else {
            running.queue.push(msg);
        }
    }

    fn find_worker_scope(&self, worker_id: ServiceWorkerId) -> Option<ServoUrl> {
        self.registrations
            .iter()
            .find(|(_, r)| {
                [r.installing.as_ref(), r.waiting.as_ref(), r.active.as_ref()]
                    .into_iter()
                    .flatten()
                    .any(|w| w.id == worker_id)
            })
            .map(|(scope, _)| scope.clone())
    }

    fn handle_worker_message(&mut self, msg: WorkerToManager) {
        match msg {
            WorkerToManager::Noop => {},
            WorkerToManager::WorkerExited { worker_id } => {
                // A thread that ended without being asked to (a panic, or its script failed):
                // forget it, so the next event starts it again.
                if let Some(scope) = self.find_worker_scope(worker_id) &&
                    let Some(worker) = self
                        .registrations
                        .get_mut(&scope)
                        .and_then(|r| r.worker_mut(worker_id)) &&
                    let Some(running) = worker.running.as_ref() &&
                    !running.closing.load(Ordering::SeqCst)
                {
                    warn!("Service worker thread for {} ended", worker.script_url);
                    worker.running = None;
                }
            },
            WorkerToManager::ScriptEvaluated { worker_id, ok } => {
                self.script_evaluated(worker_id, ok)
            },
            WorkerToManager::InstallFinished {
                worker_id,
                ok,
                imported_scripts,
            } => self.install_finished(worker_id, ok, imported_scripts),
            WorkerToManager::ActivateFinished { worker_id } => {
                let Some(scope) = self.find_worker_scope(worker_id) else {
                    return;
                };
                // <https://w3c.github.io/ServiceWorker/#activation-algorithm> step 13.
                self.set_worker_state(&scope, worker_id, ServiceWorkerState::Activated);
                self.persist(&scope);
                let pending = self
                    .registrations
                    .get_mut(&scope)
                    .map(|r| std::mem::take(&mut r.pending_fetches))
                    .unwrap_or_default();
                for (dispatch, controller) in pending {
                    self.dispatch_fetch_to_active(&scope, dispatch, controller);
                }
            },
            WorkerToManager::SkipWaiting { worker_id } => {
                let Some(scope) = self.find_worker_scope(worker_id) else {
                    return;
                };
                if let Some(worker) = self
                    .registrations
                    .get_mut(&scope)
                    .and_then(|r| r.worker_mut(worker_id))
                {
                    worker.skip_waiting = true;
                }
                self.try_activate(&scope);
            },
            WorkerToManager::Claim {
                worker_id,
                promise_id,
            } => self.claim(worker_id, promise_id),
            WorkerToManager::MatchAll {
                worker_id,
                promise_id,
                include_uncontrolled,
            } => self.match_all(worker_id, promise_id, include_uncontrolled),
            WorkerToManager::PostMessage {
                client,
                data,
                source,
            } => {
                let Some(scope) = self.find_worker_scope(source) else {
                    return;
                };
                self.post_message_to_client(data, scope, source, Some(client));
            },
            WorkerToManager::Update { worker_id } => {
                let Some(scope) = self.find_worker_scope(worker_id) else {
                    return;
                };
                self.soft_update(&scope, true);
            },
        }
    }

    fn script_evaluated(&mut self, worker_id: ServiceWorkerId, ok: bool) {
        let Some(scope) = self.find_worker_scope(worker_id) else {
            return;
        };
        let registration = self.registrations.get_mut(&scope).expect("found above");
        let is_new_install = registration
            .installing
            .as_ref()
            .is_some_and(|w| w.id == worker_id && w.state == ServiceWorkerState::Parsed);

        if !ok {
            // Update step 17 ("If runResult is failure"): reject the job.
            if is_new_install {
                registration.installing = None;
                if let Some(job) = registration.current_job.clone() {
                    send_job_result(&job, JobResult::RejectPromise(JobError::TypeError));
                }
                self.finish_job(&scope);
            } else if let Some(worker) = registration.worker_mut(worker_id) {
                // A stored worker that no longer starts: answer its fetches from the network.
                worker.running = None;
                let pending = std::mem::take(&mut registration.pending_fetches);
                for (dispatch, controller) in pending {
                    reply_fetch(dispatch, ServiceWorkerFetchOutcome::Fallback, controller);
                }
            }
            return;
        }

        if let Some(running) = registration
            .worker_mut(worker_id)
            .and_then(|w| w.running.as_mut())
        {
            running.ready = true;
            for msg in running.queue.drain(..) {
                let _ = running.sender.send(msg);
            }
        }
        if is_new_install {
            self.install(&scope, worker_id);
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#installation-algorithm>
    fn install(&mut self, scope: &ServoUrl, worker_id: ServiceWorkerId) {
        // Step 4-5: registration's installing worker is the new worker, state "installing".
        self.set_worker_state(scope, worker_id, ServiceWorkerState::Installing);
        let Some(registration) = self.registrations.get(scope) else {
            return;
        };
        // Step 7: Invoke Resolve Job Promise with job and registration.
        if let Some(job) = registration.current_job.clone() {
            send_job_result(
                &job,
                JobResult::ResolvePromise(JobResultValue::Register(
                    registration.info(&self.origin),
                )),
            );
        }
        // Step 11: fire `install`; the worker answers with `InstallFinished`.
        self.send_to_worker(scope, worker_id, ServiceWorkerScriptMsg::Install);
    }

    /// <https://w3c.github.io/ServiceWorker/#installation-algorithm> steps 12-22.
    fn install_finished(
        &mut self,
        worker_id: ServiceWorkerId,
        ok: bool,
        imported_scripts: Vec<ServiceWorkerScriptResource>,
    ) {
        let Some(scope) = self.find_worker_scope(worker_id) else {
            return;
        };
        let registration = self.registrations.get_mut(&scope).expect("found above");
        if registration.installing.as_ref().map(|w| w.id) != Some(worker_id) {
            return;
        }
        if !ok {
            // Step 14: installation failed; the worker becomes redundant.
            self.set_worker_state(&scope, worker_id, ServiceWorkerState::Redundant);
            if let Some(registration) = self.registrations.get_mut(&scope) {
                registration.installing = None;
            }
            self.finish_job(&scope);
            return;
        }
        let mut worker = registration.installing.take().expect("checked above");
        worker.installed = true;
        worker.imported_scripts = imported_scripts
            .into_iter()
            .filter(|s| s.source.len() <= MAX_PERSISTED_SCRIPT_BYTES)
            .collect();
        // Step 16: an older waiting worker becomes redundant.
        if let Some(old) = registration.waiting.take() {
            let old_id = old.id;
            registration.waiting = Some(worker);
            drop(old);
            self.notify_state(&scope, old_id, ServiceWorkerState::Redundant, None);
        } else {
            registration.waiting = Some(worker);
        }
        // Step 19: "installed".
        self.set_worker_state(&scope, worker_id, ServiceWorkerState::Installed);
        self.finish_job(&scope);
        // Step 22: Try Activate.
        self.try_activate(&scope);
    }

    /// <https://w3c.github.io/ServiceWorker/#try-activate-algorithm>
    fn try_activate(&mut self, scope: &ServoUrl) {
        let Some(registration) = self.registrations.get(scope) else {
            return;
        };
        let Some(waiting) = registration.waiting.as_ref() else {
            return;
        };
        if registration
            .installing
            .as_ref()
            .is_some_and(|w| w.state != ServiceWorkerState::Parsed)
        {
            return;
        }
        let active_busy = registration
            .active
            .as_ref()
            .is_some_and(|a| a.state == ServiceWorkerState::Activating);
        if active_busy {
            return;
        }
        let can_activate = registration.active.is_none() ||
            waiting.skip_waiting ||
            registration.clients.is_empty();
        if can_activate {
            self.activate(scope);
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#activation-algorithm>
    fn activate(&mut self, scope: &ServoUrl) {
        let Some(registration) = self.registrations.get_mut(scope) else {
            return;
        };
        let Some(waiting) = registration.waiting.take() else {
            return;
        };
        let worker_id = waiting.id;
        // Steps 2-4: the old active worker becomes redundant.
        let old_active = registration.active.replace(waiting);
        let had_clients = !registration.clients.is_empty();
        if let Some(old) = old_active {
            let old_id = old.id;
            drop(old);
            self.notify_state(scope, old_id, ServiceWorkerState::Redundant, None);
        }
        // Step 7: "activating".
        self.set_worker_state(scope, worker_id, ServiceWorkerState::Activating);
        // Step 9: clients of the old worker now use the new one.
        if had_clients {
            self.claim_clients(scope);
        }
        // Step 10: fire `activate`; the worker answers with `ActivateFinished`.
        self.send_to_worker(scope, worker_id, ServiceWorkerScriptMsg::Activate);
    }

    /// <https://w3c.github.io/ServiceWorker/#update-worker-state>
    fn set_worker_state(&mut self, scope: &ServoUrl, worker_id: ServiceWorkerId, state: ServiceWorkerState) {
        let Some(worker) = self
            .registrations
            .get_mut(scope)
            .and_then(|r| r.worker_mut(worker_id))
        else {
            return;
        };
        worker.state = state.clone();
        let script_url = worker.script_url.clone();
        if let Some(running) = &worker.running {
            let _ = running
                .sender
                .send(ServiceWorkerScriptMsg::StateChanged(state.clone()));
        }
        self.notify_state(scope, worker_id, state, Some(script_url));
    }

    /// Step 3-4 of <https://w3c.github.io/ServiceWorker/#update-worker-state>: queue a task in
    /// every client of the origin (done by the constellation).
    fn notify_state(
        &self,
        scope: &ServoUrl,
        worker_id: ServiceWorkerId,
        state: ServiceWorkerState,
        script_url: Option<ServoUrl>,
    ) {
        self.send_to_constellation(ServiceWorkerManagerMsg::UpdateWorkerState {
            worker_id,
            state,
            origin: self.origin.clone(),
            scope_url: scope.clone(),
            script_url: script_url.unwrap_or_else(|| scope.clone()),
        });
    }

    /// Persists a registration with an active worker.
    fn persist(&self, scope: &ServoUrl) {
        let Some(registration) = self.registrations.get(scope) else {
            return;
        };
        let Some(active) = registration.active.as_ref() else {
            return;
        };
        if !active.installed || active.script.len() > MAX_PERSISTED_SCRIPT_BYTES {
            return;
        }
        self.send_to_constellation(ServiceWorkerManagerMsg::StoreRegistration(
            ServiceWorkerRegistrationRecord {
                scope: scope.clone(),
                script_url: active.script_url.clone(),
                update_via_cache: registration.update_via_cache.clone(),
                script: ServiceWorkerScriptResource {
                    url: active.script_url.clone(),
                    source: active.script.clone(),
                },
                imported_scripts: active.imported_scripts.clone(),
                last_update_check: registration.last_update_check,
                navigation_preload_enabled: registration.navigation_preload_enabled,
            },
        ));
    }

    /// <https://w3c.github.io/ServiceWorker/#unregister-algorithm>
    fn handle_unregister_job(&mut self, job: Job) {
        if job.scope_url.origin() != self.origin || job.storage_key != self.origin {
            send_job_result(&job, JobResult::RejectPromise(JobError::SecurityError));
            return;
        }
        let Some(registration) = self.registrations.remove(&job.scope_url) else {
            send_job_result(
                &job,
                JobResult::ResolvePromise(JobResultValue::Unregister(false)),
            );
            return;
        };
        self.send_to_constellation(ServiceWorkerManagerMsg::RemoveRegistration(
            job.scope_url.clone(),
        ));
        send_job_result(&job, JobResult::ResolvePromise(JobResultValue::Unregister(true)));
        // Try Clear Registration: every worker becomes redundant.
        let ids: Vec<_> = [&registration.installing, &registration.waiting, &registration.active]
            .into_iter()
            .flatten()
            .map(|w| w.id)
            .collect();
        for (dispatch, controller) in registration.pending_fetches {
            reply_fetch(dispatch, ServiceWorkerFetchOutcome::Fallback, controller);
        }
        drop(registration.installing);
        drop(registration.waiting);
        drop(registration.active);
        for id in ids {
            self.notify_state(&job.scope_url, id, ServiceWorkerState::Redundant, None);
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#soft-update>
    fn soft_update(&mut self, scope: &ServoUrl, force: bool) {
        let Some(registration) = self.registrations.get(scope) else {
            return;
        };
        if registration.current_job.is_some() {
            return;
        }
        if !force &&
            now_secs().saturating_sub(registration.last_update_check) < UPDATE_CHECK_INTERVAL_SECS
        {
            return;
        }
        let Some(newest) = registration.newest_worker() else {
            return;
        };
        // The job's client is a callback nobody listens to.
        let Ok(client) = GenericCallback::new(|_| {}) else {
            return;
        };
        let job = Job {
            job_type: JobType::Update,
            scope_url: scope.clone(),
            script_url: newest.script_url.clone(),
            client,
            referrer: newest.script_url.clone(),
            scope_things: None,
            storage_key: self.origin.clone(),
            update_via_cache: registration.update_via_cache.clone(),
        };
        self.schedule_job(job);
    }

    // ---------------------------------------------------------------------------------------
    // Fetch.

    /// <https://w3c.github.io/ServiceWorker/#handle-fetch>, the part that runs in the manager.
    fn handle_fetch(&mut self, dispatch: ServiceWorkerFetchDispatch) {
        if !pref!(dom_serviceworker_enabled) {
            reply_fetch(dispatch, ServiceWorkerFetchOutcome::Fallback, None);
            return;
        }
        let scope = if let Some(scope) = dispatch.scope.clone() {
            // A navigation: net matched `scope`; the new client becomes controlled.
            let Some(registration) = self.registrations.get_mut(&scope) else {
                reply_fetch(dispatch, ServiceWorkerFetchOutcome::Fallback, None);
                return;
            };
            if registration.active.is_none() || !scope_matches(&scope, &dispatch.request.url) {
                reply_fetch(dispatch, ServiceWorkerFetchOutcome::Fallback, None);
                return;
            }
            if let Some(client) = dispatch.request.resulting_client_id {
                registration.clients.insert(client);
            }
            scope
        } else {
            let Some(client) = dispatch.request.client_id else {
                reply_fetch(dispatch, ServiceWorkerFetchOutcome::Fallback, None);
                return;
            };
            let Some(scope) = self
                .registrations
                .iter()
                .find(|(_, r)| r.clients.contains(&client))
                .map(|(scope, _)| scope.clone())
            else {
                reply_fetch(dispatch, ServiceWorkerFetchOutcome::Fallback, None);
                return;
            };
            scope
        };
        let is_navigation = dispatch.scope.is_some();
        let controller = if is_navigation {
            self.registrations.get(&scope).and_then(|r| r.controller_info())
        } else {
            None
        };
        self.dispatch_fetch_to_active(&scope, dispatch, controller);
        if is_navigation {
            // Handle Fetch step 21: soft update after a navigation.
            self.soft_update(&scope, false);
        }
    }

    fn dispatch_fetch_to_active(
        &mut self,
        scope: &ServoUrl,
        dispatch: ServiceWorkerFetchDispatch,
        controller: Option<ServiceWorkerControllerInfo>,
    ) {
        let Some(registration) = self.registrations.get_mut(scope) else {
            reply_fetch(dispatch, ServiceWorkerFetchOutcome::Fallback, controller);
            return;
        };
        let Some(active) = registration.active.as_ref() else {
            reply_fetch(dispatch, ServiceWorkerFetchOutcome::Fallback, controller);
            return;
        };
        // Handle Fetch step 16: wait until the active worker is activated.
        if active.state == ServiceWorkerState::Activating {
            registration.pending_fetches.push((dispatch, controller));
            return;
        }
        let worker_id = active.id;
        let msg = ServiceWorkerScriptMsg::Fetch(Box::new(FetchEventData {
            request: dispatch.request,
            reply: dispatch.reply,
            controller,
        }));
        self.send_to_worker(scope, worker_id, msg);
    }

    // ---------------------------------------------------------------------------------------
    // Clients and messages.

    fn forward_dom_message(&mut self, msg: DOMMessage, scope_url: ServoUrl) {
        let Some(registration) = self.registrations.get(&scope_url) else {
            return;
        };
        let Some(worker_id) = registration.newest_worker().map(|w| w.id) else {
            return;
        };
        let DOMMessage {
            origin,
            data,
            pipeline_id,
        } = msg;
        let client = ClientData {
            pipeline_id,
            url: scope_url.clone(),
            top_level: true,
            controlled: registration.clients.contains(&pipeline_id),
        };
        let msg = ServiceWorkerScriptMsg::Message {
            data: MessageData {
                origin,
                pipeline_id,
                data: Box::new(data),
            },
            client,
        };
        // Prefer the active worker (the one pages talk to through `controller`).
        let target = registration.active.as_ref().map(|w| w.id).unwrap_or(worker_id);
        self.send_to_worker(&scope_url, target, msg);
    }

    fn post_message_to_client(
        &self,
        data: StructuredSerializedData,
        scope_url: ServoUrl,
        source: ServiceWorkerId,
        client: Option<servo_base::id::PipelineId>,
    ) {
        let Some(registration) = self.registrations.get(&scope_url) else {
            return;
        };
        let Some(script_url) = [&registration.installing, &registration.waiting, &registration.active]
            .into_iter()
            .flatten()
            .find(|w| w.id == source)
            .map(|w| w.script_url.clone())
        else {
            return;
        };
        match client {
            Some(client) => self.send_to_constellation(ServiceWorkerManagerMsg::PostMessageToClient {
                client,
                message: data,
                source,
                scope_url,
                script_url,
            }),
            None => {
                if let Some(callback) = &registration.registering_client {
                    let _ = callback.send(ServiceWorkerAlgorithmResult::MessageFromWorker {
                        message: data,
                        source,
                        scope_url,
                        script_url,
                        origin: self.origin.clone(),
                    });
                }
            },
        }
    }

    fn list_clients(&self) -> Vec<ServiceWorkerClientInfo> {
        let Some((sender, receiver)) = generic_channel::channel() else {
            return Vec::new();
        };
        self.send_to_constellation(ServiceWorkerManagerMsg::ListClients(sender));
        receiver
            .try_recv_timeout(CONSTELLATION_REPLY_TIMEOUT)
            .unwrap_or_default()
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-clients-matchall>
    fn match_all(&mut self, worker_id: ServiceWorkerId, promise_id: u64, include_uncontrolled: bool) {
        let Some(scope) = self.find_worker_scope(worker_id) else {
            return;
        };
        let controlled = self
            .registrations
            .get(&scope)
            .map(|r| r.clients.clone())
            .unwrap_or_default();
        let clients = self
            .list_clients()
            .into_iter()
            .map(|info| ClientData {
                controlled: controlled.contains(&info.pipeline_id),
                pipeline_id: info.pipeline_id,
                url: info.url,
                top_level: info.top_level,
            })
            .filter(|client| include_uncontrolled || client.controlled)
            .collect();
        self.send_to_worker(
            &scope,
            worker_id,
            ServiceWorkerScriptMsg::ClientsResult(promise_id, ClientsResult::Clients(clients)),
        );
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-clients-claim>
    fn claim(&mut self, worker_id: ServiceWorkerId, promise_id: u64) {
        let Some(scope) = self.find_worker_scope(worker_id) else {
            return;
        };
        let is_active = self
            .registrations
            .get(&scope)
            .and_then(|r| r.active.as_ref())
            .is_some_and(|a| a.id == worker_id);
        if !is_active {
            self.send_to_worker(
                &scope,
                worker_id,
                ServiceWorkerScriptMsg::ClientsResult(promise_id, ClientsResult::InvalidState),
            );
            return;
        }
        self.claim_clients(&scope);
        self.send_to_worker(
            &scope,
            worker_id,
            ServiceWorkerScriptMsg::ClientsResult(promise_id, ClientsResult::Clients(Vec::new())),
        );
    }

    fn claim_clients(&mut self, scope: &ServoUrl) {
        let Some(controller) = self.registrations.get(scope).and_then(|r| r.controller_info())
        else {
            return;
        };
        let Some((sender, receiver)) = generic_channel::channel() else {
            return;
        };
        self.send_to_constellation(ServiceWorkerManagerMsg::ClaimClients {
            controller,
            reply: sender,
        });
        let claimed: Vec<ServiceWorkerClientInfo> = receiver
            .try_recv_timeout(CONSTELLATION_REPLY_TIMEOUT)
            .unwrap_or_default();
        // A client belongs to the registration with the longest matching scope.
        let longest: Vec<_> = claimed
            .into_iter()
            .filter(|client| {
                !self.registrations.keys().any(|other| {
                    other != scope &&
                        other.as_str().len() > scope.as_str().len() &&
                        scope_matches(other, &client.url)
                })
            })
            .map(|client| client.pipeline_id)
            .collect();
        for registration in self.registrations.values_mut() {
            for client in &longest {
                registration.clients.remove(client);
            }
        }
        if let Some(registration) = self.registrations.get_mut(scope) {
            registration.clients.extend(longest);
        }
    }
}

fn reply_fetch(
    dispatch: ServiceWorkerFetchDispatch,
    outcome: ServiceWorkerFetchOutcome,
    controller: Option<ServiceWorkerControllerInfo>,
) {
    let _ = dispatch.reply.send(ServiceWorkerFetchReply {
        outcome,
        controller,
    });
}

/// Collects the main script response (<https://w3c.github.io/ServiceWorker/#update-algorithm>
/// step 9, "perform the fetch").
fn collect_script(
    receiver: Receiver<FetchResponseMsg>,
    script_url: ServoUrl,
) -> Result<FetchedScript, JobError> {
    let mut metadata = None;
    let mut body = BytesMut::new();
    loop {
        let Ok(msg) = receiver.recv_timeout(Duration::from_secs(60)) else {
            return Err(JobError::TypeError);
        };
        match msg {
            FetchResponseMsg::ProcessResponse(_, Ok(meta)) => {
                metadata = Some(match meta {
                    FetchMetadata::Unfiltered(m) => m,
                    FetchMetadata::Filtered { unsafe_, .. } => unsafe_,
                });
            },
            FetchResponseMsg::ProcessResponse(_, Err(_)) => return Err(JobError::TypeError),
            FetchResponseMsg::ProcessResponseChunk(_, chunk) => {
                if body.len() + chunk.len() > MAX_PERSISTED_SCRIPT_BYTES {
                    return Err(JobError::TypeError);
                }
                body.extend_from_slice(&chunk);
            },
            FetchResponseMsg::ProcessResponseEOF(_, result, _) => {
                if result.is_err() {
                    return Err(JobError::TypeError);
                }
                break;
            },
            _ => {},
        }
    }
    let metadata = metadata.ok_or(JobError::TypeError)?;
    // Step 9.4: the response must be ok.
    if !metadata.status.is_success() {
        return Err(JobError::TypeError);
    }
    // Step 9.5: a JavaScript MIME type.
    let is_js = metadata.content_type.as_ref().is_some_and(|ct| {
        let mime: Mime = ct.clone().into_inner().into();
        JS_MIME_ESSENCES.contains(&mime.essence_str())
    });
    if !is_js {
        return Err(JobError::SecurityError);
    }
    let allowed_scope = metadata
        .headers
        .as_ref()
        .and_then(|headers| headers.get("service-worker-allowed"))
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    Ok(FetchedScript {
        url: script_url,
        source: body.to_vec(),
        allowed_scope,
    })
}

impl ServiceWorkerManagerFactory for ServiceWorkerManager {
    fn create(
        sw_senders: SWManagerSenders,
        origin: ImmutableOrigin,
    ) -> Option<JoinHandle<()>> {
        let (fetch_chan, fetch_port) = generic_channel::channel().unwrap();
        let SWManagerSenders {
            constellation_sender,
            worker_init,
            persisted_registrations,
            namespace_request_sender,
            resource_threads,
            paint_api,
            system_font_service_sender,
            own_sender: _,
            receiver,
        } = sw_senders;
        // In a service worker process nothing else set up the namespace installer.
        PipelineNamespace::set_installer_sender(namespace_request_sender);
        let receiver = receiver.route_preserving_errors();
        let fetch_port = fetch_port.route_preserving_errors();
        let font_context = Arc::new(FontContext::new(
            Arc::new(system_font_service_sender.to_proxy()),
            paint_api,
            resource_threads,
        ));

        let swmanager_thread = move || {
            let manager = ServiceWorkerManager::new(
                origin,
                constellation_sender,
                worker_init,
                persisted_registrations,
                receiver,
                fetch_port,
                font_context,
            );
            // Net forwards fetches once the constellation registered this handler.
            manager.send_to_constellation(ServiceWorkerManagerMsg::RegisterFetchHandler(fetch_chan));
            let mut manager = manager;
            manager.handle_messages()
        };
        match thread::Builder::new()
            .name("SvcWorkerManager".to_owned())
            .spawn(swmanager_thread)
        {
            Ok(handle) => Some(handle),
            Err(_) => {
                warn!("ServiceWorkerManager thread spawning failed");
                None
            },
        }
    }
}
