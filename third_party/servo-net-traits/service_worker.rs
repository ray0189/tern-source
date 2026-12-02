/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Tern: types used to route fetches to service workers.
//!
//! The resource thread ("net") decides whether a request is handled by a service worker
//! (<https://w3c.github.io/ServiceWorker/#handle-fetch>), forwards it to the service worker
//! manager of the controlling origin and waits for the outcome. The service worker manager runs in
//! an unprivileged process; everything it sends back is validated by net and by the constellation.

use http::{HeaderMap, Method};
use malloc_size_of_derive::MallocSizeOf;
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{GenericCallback, GenericSender};
use servo_base::id::{PipelineId, ServiceWorkerId, ServiceWorkerRegistrationId};
use servo_url::{ImmutableOrigin, ServoUrl};

use crate::ReferrerPolicy;
use crate::request::{CacheMode, CredentialsMode, Destination, RedirectMode, RequestMode};

/// Largest script (main or imported) kept in a persisted registration.
pub const MAX_PERSISTED_SCRIPT_BYTES: usize = 8 * 1024 * 1024;
/// Largest response body a service worker may hand back to net.
pub const MAX_SERVICE_WORKER_RESPONSE_BYTES: usize = 256 * 1024 * 1024;

/// The service worker that controls a client (`navigator.serviceWorker.controller`).
#[derive(Clone, Debug, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub struct ServiceWorkerControllerInfo {
    pub registration_id: ServiceWorkerRegistrationId,
    pub scope: ServoUrl,
    pub script_url: ServoUrl,
    pub worker_id: ServiceWorkerId,
}

/// The parts of a request that a service worker's `FetchEvent.request` exposes.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ServiceWorkerFetchRequest {
    pub url: ServoUrl,
    #[serde(
        deserialize_with = "::hyper_serde::deserialize",
        serialize_with = "::hyper_serde::serialize"
    )]
    pub method: Method,
    #[serde(
        deserialize_with = "::hyper_serde::deserialize",
        serialize_with = "::hyper_serde::serialize"
    )]
    pub headers: HeaderMap,
    pub mode: RequestMode,
    pub credentials_mode: CredentialsMode,
    pub cache_mode: CacheMode,
    pub redirect_mode: RedirectMode,
    pub destination: Destination,
    pub referrer: Option<ServoUrl>,
    pub referrer_policy: ReferrerPolicy,
    pub integrity: String,
    pub keep_alive: bool,
    pub is_reload: bool,
    /// The client making a subresource request.
    pub client_id: Option<PipelineId>,
    /// The client a navigation will create.
    pub resulting_client_id: Option<PipelineId>,
}

/// <https://fetch.spec.whatwg.org/#concept-response-type>
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub enum ServiceWorkerResponseType {
    Basic,
    Cors,
    Default,
    Opaque,
    OpaqueRedirect,
}

/// A response produced by `FetchEvent.respondWith()`, with its body read in full.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ServiceWorkerResponse {
    pub response_type: ServiceWorkerResponseType,
    pub url_list: Vec<ServoUrl>,
    pub status: u16,
    pub status_text: Vec<u8>,
    #[serde(
        deserialize_with = "::hyper_serde::deserialize",
        serialize_with = "::hyper_serde::serialize"
    )]
    pub headers: HeaderMap,
    #[serde(with = "serde_bytes")]
    pub body: Vec<u8>,
}

/// What the service worker decided.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum ServiceWorkerFetchOutcome {
    /// No `respondWith()`: fetch from the network as usual.
    Fallback,
    /// `respondWith()` was rejected or produced something that is not a `Response`.
    NetworkError(String),
    Response(ServiceWorkerResponse),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ServiceWorkerFetchReply {
    pub outcome: ServiceWorkerFetchOutcome,
    /// For navigations: the worker that controls the resulting client, if any.
    pub controller: Option<ServiceWorkerControllerInfo>,
}

/// A request forwarded from net to a service worker manager.
#[derive(Debug, Deserialize, Serialize)]
pub struct ServiceWorkerFetchDispatch {
    pub request: ServiceWorkerFetchRequest,
    /// For navigations: the scope of the matching registration.
    pub scope: Option<ServoUrl>,
    pub reply: GenericCallback<ServiceWorkerFetchReply>,
}

/// A script in the script resource map of a persisted service worker.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ServiceWorkerScriptResource {
    pub url: ServoUrl,
    #[serde(with = "serde_bytes")]
    pub source: Vec<u8>,
}

/// A registration as stored on disk (<https://w3c.github.io/ServiceWorker/#dfn-service-worker-registration>).
/// Only registrations with an active worker are persisted.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ServiceWorkerRegistrationRecord {
    pub scope: ServoUrl,
    pub script_url: ServoUrl,
    /// "imports", "all" or "none".
    pub update_via_cache: String,
    /// The active worker's main script.
    pub script: ServiceWorkerScriptResource,
    /// Scripts loaded with `importScripts()`.
    pub imported_scripts: Vec<ServiceWorkerScriptResource>,
    /// Seconds since the Unix epoch of the last update check.
    pub last_update_check: u64,
    pub navigation_preload_enabled: bool,
}

impl ServiceWorkerRegistrationRecord {
    /// A record is only accepted for the origin it belongs to.
    pub fn is_valid_for(&self, origin: &ImmutableOrigin) -> bool {
        let scheme_ok = |url: &ServoUrl| matches!(url.scheme(), "http" | "https");
        scheme_ok(&self.scope) &&
            scheme_ok(&self.script_url) &&
            &self.scope.origin() == origin &&
            &self.script_url.origin() == origin &&
            self.script.url.origin() == *origin &&
            self.script.source.len() <= MAX_PERSISTED_SCRIPT_BYTES &&
            self.imported_scripts.len() <= 256 &&
            self.imported_scripts
                .iter()
                .all(|s| s.source.len() <= MAX_PERSISTED_SCRIPT_BYTES) &&
            matches!(self.update_via_cache.as_str(), "imports" | "all" | "none")
    }
}

/// Starts the service worker manager of an origin (implemented by the constellation).
pub type ServiceWorkerManagerLauncher = Box<dyn Fn(ImmutableOrigin) + Send + Sync>;

/// The privileged interface to net's service worker state. Only the constellation holds it;
/// requests from service worker managers reach it through per-origin channels, so an origin can
/// only change its own registrations.
pub trait ServiceWorkerNetControl: Send + Sync {
    fn set_launcher(&self, launcher: ServiceWorkerManagerLauncher);
    /// The manager of `origin` is ready to receive fetches.
    fn register_manager(
        &self,
        origin: ImmutableOrigin,
        sender: GenericSender<ServiceWorkerFetchDispatch>,
    );
    fn manager_exited(&self, origin: &ImmutableOrigin);
    fn store_registration(&self, origin: ImmutableOrigin, record: ServiceWorkerRegistrationRecord);
    fn remove_registration(&self, origin: &ImmutableOrigin, scope: &ServoUrl);
    fn registrations(&self, origin: &ImmutableOrigin) -> Vec<ServiceWorkerRegistrationRecord>;
    /// `client` is now controlled by a worker of `origin` (after `clients.claim()`).
    fn set_controlled(&self, client: PipelineId, origin: ImmutableOrigin);
    fn client_closed(&self, client: PipelineId);
    /// Forget every registration (clear site data).
    fn clear_all(&self);
}
