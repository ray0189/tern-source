/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Tern: service worker state kept by the resource thread.
//!
//! - The registration store: registrations with an active worker, persisted in the profile at
//!   `<config_dir>/serviceworker/registrations.postcard` (write-then-rename), so that service
//!   workers keep working (and serve offline responses) after a restart.
//! - The fetch handlers of running service worker managers (one per origin).
//! - Which clients (pipelines) are controlled, so that their subresource requests are routed.
//! - <https://w3c.github.io/ServiceWorker/#handle-fetch>: decides whether a request goes to a
//!   service worker and turns the worker's answer into a [`Response`].
//!
//! Everything here is changed only through [`ServiceWorkerNetControl`], which only the
//! constellation holds; it tags each service worker manager's messages with that manager's
//! origin, so an origin can only change its own registrations.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use log::{debug, warn};
use net_traits::request::{Destination, Referrer, Request, RequestMode};
use net_traits::response::{Response, ResponseBody, ResponseType};
use net_traits::service_worker::{
    MAX_SERVICE_WORKER_RESPONSE_BYTES, ServiceWorkerControllerInfo, ServiceWorkerFetchDispatch,
    ServiceWorkerFetchOutcome, ServiceWorkerFetchReply, ServiceWorkerFetchRequest,
    ServiceWorkerManagerLauncher, ServiceWorkerNetControl, ServiceWorkerRegistrationRecord,
    ServiceWorkerResponse, ServiceWorkerResponseType,
};
use net_traits::{NetworkError, ResourceFetchTiming};
use parking_lot::Mutex;
use servo_base::generic_channel::{GenericCallback, GenericSender};
use servo_base::id::PipelineId;
use servo_url::{ImmutableOrigin, ServoUrl};
use tokio::sync::{Notify, oneshot};

use net_traits::http_status::HttpStatus;

/// How long a navigation waits for a stopped service worker manager to start.
const MANAGER_START_TIMEOUT: Duration = Duration::from_secs(10);
/// How long net waits for `respondWith()` to settle.
const FETCH_EVENT_TIMEOUT: Duration = Duration::from_secs(120);
/// Upper bound on the number of tracked controlled clients.
const MAX_CONTROLLED_CLIENTS: usize = 10_000;
const STORE_DIR: &str = "serviceworker";
const STORE_FILE: &str = "registrations.postcard";
const STORE_VERSION: u32 = 1;

#[derive(Default)]
struct State {
    registrations: HashMap<ImmutableOrigin, Vec<ServiceWorkerRegistrationRecord>>,
    managers: HashMap<ImmutableOrigin, GenericSender<ServiceWorkerFetchDispatch>>,
    launching: HashSet<ImmutableOrigin>,
    controlled: HashMap<PipelineId, ImmutableOrigin>,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct StoreFile {
    version: u32,
    registrations: Vec<ServiceWorkerRegistrationRecord>,
}

pub struct ServiceWorkerDispatcher {
    store_dir: Option<PathBuf>,
    state: Mutex<State>,
    launcher: Mutex<Option<Arc<ServiceWorkerManagerLauncher>>>,
    manager_ready: Notify,
}

/// The result of <https://w3c.github.io/ServiceWorker/#handle-fetch>.
#[derive(Default)]
pub(crate) struct HandledFetch {
    /// A response from the service worker, or `None` to fetch from the network.
    pub response: Option<Response>,
    /// For navigations: the worker that controls the resulting client.
    pub controller: Option<ServiceWorkerControllerInfo>,
}

impl ServiceWorkerDispatcher {
    /// `config_dir` is the profile directory; without one registrations live in memory only.
    pub fn new(config_dir: Option<PathBuf>) -> Self {
        let store_dir = config_dir.map(|dir| dir.join(STORE_DIR));
        let mut state = State::default();
        if let Some(dir) = &store_dir {
            for record in load_store(dir) {
                let origin = record.scope.origin();
                if record.is_valid_for(&origin) {
                    state.registrations.entry(origin).or_default().push(record);
                }
            }
        }
        ServiceWorkerDispatcher {
            store_dir,
            state: Mutex::new(state),
            launcher: Mutex::new(None),
            manager_ready: Notify::new(),
        }
    }

    fn persist(&self, state: &State) {
        let Some(dir) = &self.store_dir else {
            return;
        };
        let file = StoreFile {
            version: STORE_VERSION,
            registrations: state.registrations.values().flatten().cloned().collect(),
        };
        if let Err(error) = write_store(dir, &file) {
            warn!("Failed to persist service worker registrations: {error}");
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#handle-fetch>
    pub(crate) async fn handle_fetch(&self, request: &Request) -> HandledFetch {
        if !servo_config::pref!(dom_serviceworker_enabled) {
            return HandledFetch::default();
        }
        let url = request.current_url();
        if !matches!(url.scheme(), "http" | "https") ||
            matches!(request.mode, RequestMode::WebSocket { .. }) ||
            request.destination == Destination::ServiceWorker ||
            // Requests with a body are not handed to service workers yet (the body is a
            // stream owned by the requesting script); they go to the network unchanged.
            request.body.is_some()
        {
            return HandledFetch::default();
        }

        let is_navigation =
            request.mode == RequestMode::Navigate && request.is_navigation_request();
        let (origin, scope) = if is_navigation {
            // Step 12 (non-subresource request): match a registration for the URL.
            let origin = url.origin();
            if !origin.is_potentially_trustworthy() {
                return HandledFetch::default();
            }
            let state = self.state.lock();
            let Some(scope) = state
                .registrations
                .get(&origin)
                .and_then(|records| longest_matching_scope(records, &url))
            else {
                return HandledFetch::default();
            };
            (origin, Some(scope))
        } else {
            // Step 13 (subresource request): the client's active service worker.
            let Some(origin) = request
                .pipeline_id
                .and_then(|pipeline| self.state.lock().controlled.get(&pipeline).cloned())
            else {
                return HandledFetch::default();
            };
            (origin, None)
        };

        let Some(manager) = self.manager_for(&origin, is_navigation).await else {
            return HandledFetch::default();
        };

        let fetch_request = ServiceWorkerFetchRequest {
            url: url.clone(),
            method: request.method.clone(),
            headers: request.headers.clone(),
            mode: request.mode.clone(),
            credentials_mode: request.credentials_mode,
            cache_mode: request.cache_mode,
            redirect_mode: request.redirect_mode,
            destination: request.destination,
            referrer: match &request.referrer {
                Referrer::ReferrerUrl(url) | Referrer::Client(url) => Some(url.clone()),
                Referrer::NoReferrer => None,
            },
            referrer_policy: request.referrer_policy,
            integrity: request.integrity_metadata.clone(),
            keep_alive: request.keep_alive,
            is_reload: request.reload_navigation,
            client_id: if is_navigation {
                None
            } else {
                request.pipeline_id
            },
            resulting_client_id: if is_navigation {
                request.pipeline_id
            } else {
                None
            },
        };

        let (sender, receiver) = oneshot::channel();
        let sender = Mutex::new(Some(sender));
        let Ok(reply) = GenericCallback::new(move |reply| {
            if let Some(sender) = sender.lock().take() {
                let _ = sender.send(reply.ok());
            }
        }) else {
            return HandledFetch::default();
        };
        let dispatch = ServiceWorkerFetchDispatch {
            request: fetch_request,
            scope,
            reply,
        };
        if manager.send(dispatch).is_err() {
            // The manager went away; it is started again by the next navigation.
            self.manager_exited(&origin);
            return HandledFetch::default();
        }

        let reply = match tokio::time::timeout(FETCH_EVENT_TIMEOUT, receiver).await {
            Ok(Ok(Some(reply))) => reply,
            _ => {
                warn!("Service worker did not answer a fetch for {url}");
                return HandledFetch::default();
            },
        };
        let ServiceWorkerFetchReply {
            outcome,
            controller,
        } = reply;

        let controller = if is_navigation {
            controller.filter(|info| {
                // The worker may only claim the client for its own origin and a scope that
                // contains the URL.
                info.scope.origin() == origin && scope_matches(&info.scope, &url)
            })
        } else {
            None
        };
        if let (Some(_), Some(pipeline)) = (&controller, request.pipeline_id) {
            self.set_controlled(pipeline, origin.clone());
        }

        let response = match outcome {
            ServiceWorkerFetchOutcome::Fallback => None,
            ServiceWorkerFetchOutcome::NetworkError(message) => {
                debug!("Service worker fetch for {url} failed: {message}");
                Some(Response::network_error(NetworkError::ResourceLoadError(
                    message,
                )))
            },
            ServiceWorkerFetchOutcome::Response(response) => {
                Some(response_from_service_worker(request, response))
            },
        };
        HandledFetch {
            response,
            controller,
        }
    }

    async fn manager_for(
        &self,
        origin: &ImmutableOrigin,
        may_launch: bool,
    ) -> Option<GenericSender<ServiceWorkerFetchDispatch>> {
        let deadline = tokio::time::Instant::now() + MANAGER_START_TIMEOUT;
        loop {
            let notified = self.manager_ready.notified();
            {
                let mut state = self.state.lock();
                if let Some(manager) = state.managers.get(origin) {
                    return Some(manager.clone());
                }
                if !may_launch {
                    return None;
                }
                if state.launching.insert(origin.clone()) {
                    let launcher = self.launcher.lock().clone();
                    drop(state);
                    match launcher {
                        Some(launcher) => launcher(origin.clone()),
                        None => return None,
                    }
                }
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                warn!("Service worker manager for {origin:?} did not start in time");
                self.state.lock().launching.remove(origin);
                return None;
            }
        }
    }
}

impl ServiceWorkerNetControl for ServiceWorkerDispatcher {
    fn set_launcher(&self, launcher: ServiceWorkerManagerLauncher) {
        *self.launcher.lock() = Some(Arc::new(launcher));
    }

    fn register_manager(
        &self,
        origin: ImmutableOrigin,
        sender: GenericSender<ServiceWorkerFetchDispatch>,
    ) {
        {
            let mut state = self.state.lock();
            state.launching.remove(&origin);
            state.managers.insert(origin, sender);
        }
        self.manager_ready.notify_waiters();
    }

    fn manager_exited(&self, origin: &ImmutableOrigin) {
        let mut state = self.state.lock();
        state.managers.remove(origin);
        state.launching.remove(origin);
        state.controlled.retain(|_, controller| controller != origin);
    }

    fn store_registration(&self, origin: ImmutableOrigin, record: ServiceWorkerRegistrationRecord) {
        if !record.is_valid_for(&origin) {
            warn!("Rejected an invalid service worker registration for {origin:?}");
            return;
        }
        let mut state = self.state.lock();
        let records = state.registrations.entry(origin).or_default();
        records.retain(|existing| existing.scope != record.scope);
        records.push(record);
        self.persist(&state);
    }

    fn remove_registration(&self, origin: &ImmutableOrigin, scope: &ServoUrl) {
        let mut state = self.state.lock();
        let Some(records) = state.registrations.get_mut(origin) else {
            return;
        };
        let before = records.len();
        records.retain(|record| &record.scope != scope);
        if records.len() == before {
            return;
        }
        if records.is_empty() {
            state.registrations.remove(origin);
        }
        self.persist(&state);
    }

    fn registrations(&self, origin: &ImmutableOrigin) -> Vec<ServiceWorkerRegistrationRecord> {
        self.state
            .lock()
            .registrations
            .get(origin)
            .cloned()
            .unwrap_or_default()
    }

    fn set_controlled(&self, client: PipelineId, origin: ImmutableOrigin) {
        let mut state = self.state.lock();
        if state.controlled.len() >= MAX_CONTROLLED_CLIENTS &&
            !state.controlled.contains_key(&client)
        {
            warn!("Too many service worker clients; not tracking {client:?}");
            return;
        }
        state.controlled.insert(client, origin);
    }

    fn client_closed(&self, client: PipelineId) {
        self.state.lock().controlled.remove(&client);
    }

    fn clear_all(&self) {
        let mut state = self.state.lock();
        state.registrations.clear();
        state.controlled.clear();
        self.persist(&state);
    }
}

/// <https://w3c.github.io/ServiceWorker/#scope-match-algorithm>, restricted to one origin.
pub(crate) fn scope_matches(scope: &ServoUrl, url: &ServoUrl) -> bool {
    let mut url = url.clone();
    url.set_fragment(None);
    scope.origin() == url.origin() && url.as_str().starts_with(scope.as_str())
}

fn longest_matching_scope(
    records: &[ServiceWorkerRegistrationRecord],
    url: &ServoUrl,
) -> Option<ServoUrl> {
    records
        .iter()
        .filter(|record| scope_matches(&record.scope, url))
        .max_by_key(|record| record.scope.as_str().len())
        .map(|record| record.scope.clone())
}

/// Builds the response net returns for a `respondWith()` answer.
fn response_from_service_worker(request: &Request, sw_response: ServiceWorkerResponse) -> Response {
    if sw_response.body.len() > MAX_SERVICE_WORKER_RESPONSE_BYTES {
        return Response::network_error(NetworkError::ResourceLoadError(
            "Service worker response too large".to_owned(),
        ));
    }
    let url = sw_response
        .url_list
        .last()
        .cloned()
        .unwrap_or_else(|| request.current_url());
    let mut response = Response::new(url, ResourceFetchTiming::new(request.timing_type()));
    response.url_list = sw_response.url_list;
    response.status = HttpStatus::new_raw(sw_response.status, sw_response.status_text);
    response.headers = sw_response.headers;
    *response.body.lock() = ResponseBody::Done(sw_response.body);
    match sw_response.response_type {
        // Filtered by main fetch according to the request's response tainting.
        ServiceWorkerResponseType::Default | ServiceWorkerResponseType::Basic => response,
        ServiceWorkerResponseType::Cors => response.to_filtered(ResponseType::Cors),
        ServiceWorkerResponseType::Opaque => response.to_filtered(ResponseType::Opaque),
        ServiceWorkerResponseType::OpaqueRedirect => {
            response.to_filtered(ResponseType::OpaqueRedirect)
        },
    }
}

fn load_store(dir: &std::path::Path) -> Vec<ServiceWorkerRegistrationRecord> {
    let Ok(bytes) = std::fs::read(dir.join(STORE_FILE)) else {
        return Vec::new();
    };
    match postcard::from_bytes::<StoreFile>(&bytes) {
        Ok(file) if file.version == STORE_VERSION => file.registrations,
        Ok(_) => Vec::new(),
        Err(error) => {
            warn!("Ignoring unreadable service worker store: {error}");
            Vec::new()
        },
    }
}

fn write_store(dir: &std::path::Path, file: &StoreFile) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let bytes = postcard::to_allocvec(file).map_err(std::io::Error::other)?;
    let tmp = dir.join(format!("{STORE_FILE}.tmp"));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(tmp, dir.join(STORE_FILE))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> ServoUrl {
        ServoUrl::parse(s).unwrap()
    }

    #[test]
    fn scope_matching() {
        assert!(scope_matches(&url("https://a.test/app/"), &url("https://a.test/app/x#f")));
        assert!(!scope_matches(&url("https://a.test/app/"), &url("https://a.test/apx")));
        assert!(!scope_matches(&url("https://a.test/"), &url("https://b.test/")));
        // A scope without a trailing slash is a string prefix.
        assert!(scope_matches(&url("https://a.test/app"), &url("https://a.test/apple")));
    }
}
