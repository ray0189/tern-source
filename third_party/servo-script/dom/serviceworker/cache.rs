/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Tern patch: complete `Cache` (match, matchAll, add, addAll, put, delete, keys) on top of the
//! storage thread's request/response store (`storage_traits::cache_storage`).

use std::cell::RefCell;
use std::collections::VecDeque;

use bytes::Bytes;
use dom_struct::dom_struct;
use http::HeaderMap;
use http::header::{HeaderName, HeaderValue};
use js::context::JSContext;
use js::realm::CurrentRealm;
use js::rust::HandleValue;
use js::typedarray::ArrayBuffer;
use net_traits::http_status::HttpStatus;
use script_bindings::domstring::TracedDOMString;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::root::DomRoot;
use servo_base::generic_channel::{GenericCallback, GenericSend};
use servo_url::ServoUrl;
use storage_traits::cache_storage::{
    CacheQuery, CacheStorageThreadMessage, CacheStorageThreadResponse, CachedRequest,
    CachedResponse,
};

use crate::dom::bindings::codegen::Bindings::CacheBinding::CacheMethods;
use crate::dom::bindings::codegen::Bindings::RequestBinding::{RequestInit, RequestMethods};
use crate::dom::bindings::codegen::Bindings::ResponseBinding::{
    ResponseMethods, ResponseType as DOMResponseType,
};
use crate::dom::bindings::codegen::GenericBindings::CacheBinding::CacheQueryOptions;
use crate::dom::bindings::codegen::UnionTypes::RequestOrUSVString;
use crate::dom::bindings::error::Error;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::Dom;
use crate::dom::bindings::str::DOMString;
use crate::dom::fetch::request::Request;
use crate::dom::fetch::response::Response;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::promisenativehandler::{Callback, PromiseNativeHandler};
use crate::dom::{Promise, RootedPromise, TracedPromise};
use crate::realms::enter_auto_realm;

/// What a pending backend promise resolves to.
#[derive(Clone, Copy, JSTraceable, MallocSizeOf, PartialEq)]
pub(crate) enum PendingKind {
    Keys,
    MatchFirst,
    MatchAll,
    Done,
    Deleted,
}

/// <https://w3c.github.io/ServiceWorker/#cache>
#[dom_struct]
pub(crate) struct Cache {
    reflector_: Reflector,
    /// The name used to identify
    /// <https://w3c.github.io/ServiceWorker/#dfn-relevant-request-response-list>
    name: TracedDOMString,
    #[no_trace]
    callback: RefCell<Option<GenericCallback<CacheStorageThreadResponse>>>,
    // Dequeue of pending promises for backend operations (the backend answers in order).
    pending_promises: RefCell<VecDeque<(TracedPromise, PendingKind)>>,
}

/// Header list as stored by the backend.
pub(crate) fn header_pairs(headers: &HeaderMap) -> Vec<(String, Vec<u8>)> {
    headers.iter().map(|(n, v)| (n.as_str().to_owned(), v.as_bytes().to_vec())).collect()
}

fn header_map(pairs: &[(String, Vec<u8>)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in pairs {
        if let (Ok(n), Ok(v)) = (HeaderName::from_bytes(name.as_bytes()), HeaderValue::from_bytes(value)) {
            map.append(n, v);
        }
    }
    map
}

/// The stored form of a request object (URL, method, headers).
pub(crate) fn cached_request(cx: &mut JSContext, request: &Request) -> CachedRequest {
    CachedRequest {
        url: request.Url().to_string(),
        method: String::from_utf8_lossy(&request.Method()).into_owned(),
        headers: header_pairs(&request.Headers(cx).get_headers_list()),
    }
}

/// <https://fetch.spec.whatwg.org/#dom-request> applied to a `RequestInfo` (resolves relative
/// URLs against the global's API base URL, validates the input).
pub(crate) fn request_from_info(
    cx: &mut JSContext,
    global: &GlobalScope,
    info: RequestOrUSVString,
) -> Result<DomRoot<Request>, Error> {
    <Request as crate::dom::bindings::codegen::Bindings::RequestBinding::RequestMethods<crate::DomTypeHolder>>::Constructor(
        cx,
        global,
        None,
        info,
        &RequestInit::empty(),
    )
}

pub(crate) fn query_for(cx: &mut JSContext, request: &Request, options: &CacheQueryOptions) -> CacheQuery {
    CacheQuery {
        request: cached_request(cx, request),
        ignore_search: options.ignoreSearch,
        ignore_method: options.ignoreMethod,
        ignore_vary: options.ignoreVary,
    }
}

fn response_type_name(t: DOMResponseType) -> &'static str {
    match t {
        DOMResponseType::Basic => "basic",
        DOMResponseType::Cors => "cors",
        DOMResponseType::Opaque => "opaque",
        DOMResponseType::Opaqueredirect => "opaqueredirect",
        DOMResponseType::Error => "error",
        DOMResponseType::Default => "default",
    }
}

/// Build a DOM `Response` from a stored response (body is a fresh, readable stream).
pub(crate) fn response_from_cached(cx: &mut JSContext, global: &GlobalScope, cached: &CachedResponse) -> DomRoot<Response> {
    let response = Response::new_fetch_response(cx, global);
    if let Ok(url) = ServoUrl::parse(&cached.url) {
        response.set_final_url(url);
    }
    response.set_status(&HttpStatus::new_raw(cached.status, cached.status_text.clone()));
    response.Headers(cx).set_headers(header_map(&cached.headers));
    let response_type = match cached.response_type.as_str() {
        "basic" => DOMResponseType::Basic,
        "cors" => DOMResponseType::Cors,
        "opaque" => DOMResponseType::Opaque,
        _ => DOMResponseType::Default,
    };
    response.set_type(cx, response_type);
    if response_type != DOMResponseType::Opaque {
        response.stream_chunk(cx, Bytes::from(cached.body.clone()));
    }
    response.finish(cx);
    response
}

/// Steps shared by put/add: is this request/response pair storable?
/// <https://w3c.github.io/ServiceWorker/#cache-put> steps 3-6.
fn check_storable(request: &CachedRequest, response: &Response, cx: &mut JSContext) -> Result<(), Error> {
    let scheme_ok = ServoUrl::parse(&request.url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"));
    if !scheme_ok || !request.method.eq_ignore_ascii_case("GET") {
        return Err(Error::Type(c"Cache only stores GET requests for http(s) URLs".to_owned()));
    }
    if response.Status() == 206 {
        return Err(Error::Type(c"Cache cannot store partial (206) responses".to_owned()));
    }
    let headers = response.Headers(cx).get_headers_list();
    let vary_star = headers
        .get_all(http::header::VARY)
        .iter()
        .any(|v| String::from_utf8_lossy(v.as_bytes()).split(',').any(|t| t.trim() == "*"));
    if vary_star {
        return Err(Error::Type(c"Cache cannot store a response with Vary: *".to_owned()));
    }
    if response.is_disturbed() || response.is_locked() {
        return Err(Error::Type(c"Response body is already used".to_owned()));
    }
    Ok(())
}

/// Response metadata captured before its body is read.
fn response_meta(cx: &mut JSContext, response: &Response) -> CachedResponse {
    CachedResponse {
        url: response.Url().to_string(),
        response_type: response_type_name(response.Type()).to_owned(),
        status: response.Status(),
        status_text: response.StatusText().to_vec(),
        headers: header_pairs(&response.Headers(cx).get_headers_list()),
        body: Vec::new(),
    }
}

/// Continuation for put/add/addAll: gathers entries, then stores them in one batch.
#[derive(JSTraceable, MallocSizeOf)]
struct BatchState {
    #[ignore_malloc_size_of = "Trusted"]
    cache: Trusted<Cache>,
    promise: TracedPromise,
    /// Requests still to fetch (add/addAll).
    remaining: Vec<Dom<Request>>,
    #[no_trace]
    #[ignore_malloc_size_of = "plain data"]
    entries: Vec<(CachedRequest, CachedResponse)>,
}

/// Body of the current response was read: record the entry, continue the batch.
#[derive(JSTraceable, MallocSizeOf)]
struct BodyRead {
    state: RefCell<Option<BatchState>>,
    #[no_trace]
    #[ignore_malloc_size_of = "plain data"]
    entry: RefCell<Option<(CachedRequest, CachedResponse)>>,
}

impl Callback for BodyRead {
    fn callback(&self, cx: &mut CurrentRealm, v: HandleValue) {
        let (Some(mut state), Some((request, mut response))) = (self.state.borrow_mut().take(), self.entry.borrow_mut().take()) else {
            return;
        };
        if v.is_object() {
            if let Ok(buffer) = ArrayBuffer::from(v.to_object()) {
                response.body = buffer.to_vec().unwrap_or_default();
            }
        }
        state.entries.push((request, response));
        continue_batch(cx, state);
    }
}

/// A fetch for add/addAll completed: validate the response and read its body.
#[derive(JSTraceable, MallocSizeOf)]
struct Fetched {
    state: RefCell<Option<BatchState>>,
    #[no_trace]
    #[ignore_malloc_size_of = "plain data"]
    request: RefCell<Option<CachedRequest>>,
}

impl Callback for Fetched {
    fn callback(&self, cx: &mut CurrentRealm, v: HandleValue) {
        let (Some(state), Some(request)) = (self.state.borrow_mut().take(), self.request.borrow_mut().take()) else {
            return;
        };
        let promise = state.promise.root(cx);
        let response = match crate::dom::bindings::conversions::root_from_handlevalue::<Response>(cx, v) {
            Ok(response) => response,
            Err(()) => {
                promise.reject_error(cx, Error::Type(c"add() fetch did not produce a Response".to_owned()));
                return;
            },
        };
        // https://w3c.github.io/ServiceWorker/#cache-addAll step 5.5: not ok -> TypeError.
        if !(200..300).contains(&response.Status()) || response.Type() == DOMResponseType::Opaque {
            promise.reject_error(cx, Error::Type(c"add() received a non-OK response".to_owned()));
            return;
        }
        read_body_then(cx, state, request, &response);
    }
}

/// Rejection handler shared by fetch/body reads.
#[derive(JSTraceable, MallocSizeOf)]
struct Rejected {
    promise: TracedPromise,
}

impl Callback for Rejected {
    fn callback(&self, cx: &mut CurrentRealm, _v: HandleValue) {
        self.promise.root(cx).reject_error(cx, Error::Type(c"Cache operation failed".to_owned()));
    }
}

fn read_body_then(cx: &mut CurrentRealm, state: BatchState, request: CachedRequest, response: &Response) {
    let promise = state.promise.root(cx);
    if let Err(e) = check_storable(&request, response, cx) {
        promise.reject_error(cx, e);
        return;
    }
    let meta = response_meta(cx, response);
    let global = response.global();
    let body_promise = response.ArrayBuffer(cx);
    let handler = PromiseNativeHandler::new(
        cx,
        &global,
        Some(Box::new(BodyRead { state: RefCell::new(Some(state)), entry: RefCell::new(Some((request, meta))) })),
        Some(Box::new(Rejected { promise: promise.to_traced() })),
    );
    body_promise.append_native_handler(cx, &handler);
}

/// Fetch the next request of add/addAll, or store everything when done.
fn continue_batch(cx: &mut CurrentRealm, mut state: BatchState) {
    if let Some(next) = state.remaining.pop() {
        let request: DomRoot<Request> = DomRoot::from_ref(&*next);
        let cached = cached_request(cx, &request);
        let cache = state.cache.root();
        let global = cache.global();
        let promise = state.promise.root(cx).to_traced();
        let fetch_promise = crate::fetch::fetch::Fetch(&global, RequestOrUSVString::Request(request), &RequestInit::empty(), cx);
        let handler = PromiseNativeHandler::new(
            cx,
            &global,
            Some(Box::new(Fetched { state: RefCell::new(Some(state)), request: RefCell::new(Some(cached)) })),
            Some(Box::new(Rejected { promise })),
        );
        fetch_promise.append_native_handler(cx, &handler);
        return;
    }
    let cache = state.cache.root();
    let global = cache.global();
    let promise = state.promise.root(cx);
    let callback = cache.get_or_setup_callback();
    if global
        .storage_threads()
        .send(CacheStorageThreadMessage::PutAll {
            cache_name: cache.name.to_string(),
            entries: std::mem::take(&mut state.entries),
            callback,
            origin: global.origin().immutable().clone(),
        })
        .is_err()
    {
        promise.reject_error(cx, Error::Operation(Some("Could not run the parallel steps.".to_string())));
        return;
    }
    cache.pending_promises.borrow_mut().push_back((promise.to_traced(), PendingKind::Done));
}

impl Cache {
    fn new_inherited(name: DOMString) -> Cache {
        Cache {
            reflector_: Reflector::new(),
            name: name.traced(),
            callback: Default::default(),
            pending_promises: Default::default(),
        }
    }

    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope, name: DOMString) -> DomRoot<Cache> {
        reflect_dom_object(cx, Box::new(Cache::new_inherited(name)), global)
    }

    /// Setup the callback to the backend service, if this hasn't been done already.
    pub(crate) fn get_or_setup_callback(&self) -> GenericCallback<CacheStorageThreadResponse> {
        if let Some(cb) = self.callback.borrow().as_ref() {
            return cb.clone();
        }
        let global = self.global();
        let response_listener = Trusted::new(self);
        let task_source = global.task_manager().dom_manipulation_task_source().to_sendable();
        let callback = GenericCallback::new(move |message| {
            let response_listener = response_listener.clone();
            let response = match message {
                Ok(inner) => Some(inner),
                Err(err) => {
                    error!("Error in Cache callback {:?}.", err);
                    None
                },
            };
            task_source.queue(task!(set_request_result_to_database: move |cx| {
                let cache = response_listener.root();
                cache.handle_response(cx, response)
            }));
        })
        .expect("Could not create Cache callback");
        *self.callback.borrow_mut() = Some(callback.clone());
        callback
    }

    fn send(&self, cx: &mut JSContext, promise: &RootedPromise, kind: PendingKind, message: CacheStorageThreadMessage) {
        if self.global().storage_threads().send(message).is_err() {
            promise.reject_error(cx, Error::Operation(Some("Could not run the parallel steps.".to_string())));
            return;
        }
        self.pending_promises.borrow_mut().push_back((promise.to_traced(), kind));
    }

    fn handle_response(&self, cx: &mut JSContext, response: Option<CacheStorageThreadResponse>) {
        let Some((promise, kind)) = self.pending_promises.borrow_mut().pop_front() else {
            error!("No pending promise for Cache response.");
            return;
        };
        let promise = promise.root(cx);
        let Some(response) = response else {
            promise.reject_error(cx, Error::Operation(Some("No response from Cache backend.".to_string())));
            return;
        };
        let global = self.global();
        match (response, kind) {
            (CacheStorageThreadResponse::KeysResult(results), PendingKind::Keys) => {
                let mut request_list: Vec<DomRoot<Request>> = Vec::new();
                for url in results.unwrap_or_default() {
                    let Ok(url) = ServoUrl::parse(&url) else {
                        promise.reject_error(cx, Error::Type(c"Invalid URL".to_owned()));
                        return;
                    };
                    request_list.push(Request::new(cx, &global, None, url, None /* state */));
                }
                promise.resolve_native(cx, &request_list);
            },
            (CacheStorageThreadResponse::MatchAllResult(result), kind) => match result {
                Ok(responses) => {
                    let mut list: Vec<DomRoot<Response>> =
                        responses.iter().map(|r| response_from_cached(cx, &global, r)).collect();
                    if kind == PendingKind::MatchFirst {
                        match list.drain(..).next() {
                            Some(first) => promise.resolve_native(cx, &first),
                            None => promise.resolve_native(cx, &()),
                        }
                    } else {
                        promise.resolve_native(cx, &list);
                    }
                },
                Err(_) if kind == PendingKind::MatchFirst => promise.resolve_native(cx, &()),
                Err(_) => promise.resolve_native(cx, &Vec::<DomRoot<Response>>::new()),
            },
            (CacheStorageThreadResponse::PutAllResult(result), _) => match result {
                Ok(()) => promise.resolve_native(cx, &()),
                Err(e) if e.contains("Quota") => promise.reject_error(cx, Error::QuotaExceeded { quota: None, requested: None }),
                Err(e) => promise.reject_error(cx, Error::Operation(Some(e))),
            },
            (CacheStorageThreadResponse::DeleteEntriesResult(result), _) => {
                promise.resolve_native(cx, &result.unwrap_or(false));
            },
            (_, _) => promise.reject_error(cx, Error::Operation(Some("Unexpected Cache backend response".to_string()))),
        }
    }

    fn query_message(&self, query: Option<CacheQuery>, callback: GenericCallback<CacheStorageThreadResponse>) -> CacheStorageThreadMessage {
        CacheStorageThreadMessage::MatchAll {
            cache_name: Some(self.name.to_string()),
            query,
            callback,
            origin: self.global().origin().immutable().clone(),
        }
    }
}

impl CacheMethods<crate::DomTypeHolder> for Cache {
    /// <https://w3c.github.io/ServiceWorker/#dom-cache-match>
    fn Match(&self, cx: &mut JSContext, request: RequestOrUSVString, options: &CacheQueryOptions) -> RootedPromise {
        let global = self.global();
        let promise = Promise::new(cx, &global);
        let request = match request_from_info(cx, &global, request) {
            Ok(r) => r,
            Err(e) => {
                promise.reject_error(cx, e);
                return promise;
            },
        };
        let query = query_for(cx, &request, options);
        if !query.ignore_method && !query.request.method.eq_ignore_ascii_case("GET") {
            promise.resolve_native(cx, &());
            return promise;
        }
        let callback = self.get_or_setup_callback();
        let message = self.query_message(Some(query), callback);
        self.send(cx, &promise, PendingKind::MatchFirst, message);
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-cache-matchall>
    fn MatchAll(&self, cx: &mut JSContext, request: Option<RequestOrUSVString>, options: &CacheQueryOptions) -> RootedPromise {
        let global = self.global();
        let promise = Promise::new(cx, &global);
        let query = match request {
            Some(info) => match request_from_info(cx, &global, info) {
                Ok(r) => {
                    let q = query_for(cx, &r, options);
                    if !q.ignore_method && !q.request.method.eq_ignore_ascii_case("GET") {
                        promise.resolve_native(cx, &Vec::<DomRoot<Response>>::new());
                        return promise;
                    }
                    Some(q)
                },
                Err(e) => {
                    promise.reject_error(cx, e);
                    return promise;
                },
            },
            None => None,
        };
        let callback = self.get_or_setup_callback();
        let message = self.query_message(query, callback);
        self.send(cx, &promise, PendingKind::MatchAll, message);
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-cache-add>
    fn Add(&self, cx: &mut JSContext, request: RequestOrUSVString) -> RootedPromise {
        self.AddAll(cx, vec![request])
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-cache-addall>
    fn AddAll(&self, cx: &mut JSContext, requests: Vec<RequestOrUSVString>) -> RootedPromise {
        let global = self.global();
        let promise = Promise::new(cx, &global);
        let mut remaining = Vec::new();
        for info in requests {
            match request_from_info(cx, &global, info) {
                Ok(r) => {
                    let c = cached_request(cx, &r);
                    let scheme_ok = ServoUrl::parse(&c.url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"));
                    if !scheme_ok || !c.method.eq_ignore_ascii_case("GET") {
                        promise.reject_error(cx, Error::Type(c"Cache only stores GET requests for http(s) URLs".to_owned()));
                        return promise;
                    }
                    remaining.push(Dom::from_ref(&*r));
                },
                Err(e) => {
                    promise.reject_error(cx, e);
                    return promise;
                },
            }
        }
        remaining.reverse(); // `pop` takes them in order
        let state = BatchState { cache: Trusted::new(self), promise: promise.to_traced(), remaining, entries: Vec::new() };
        let mut realm = enter_auto_realm(cx, &*global);
        continue_batch(&mut realm.current_realm(), state);
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-cache-put>
    fn Put(&self, cx: &mut JSContext, request: RequestOrUSVString, response: &Response) -> RootedPromise {
        let global = self.global();
        let promise = Promise::new(cx, &global);
        let request = match request_from_info(cx, &global, request) {
            Ok(r) => r,
            Err(e) => {
                promise.reject_error(cx, e);
                return promise;
            },
        };
        let cached = cached_request(cx, &request);
        let state = BatchState { cache: Trusted::new(self), promise: promise.to_traced(), remaining: Vec::new(), entries: Vec::new() };
        let mut realm = enter_auto_realm(cx, &*global);
        read_body_then(&mut realm.current_realm(), state, cached, response);
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-cache-delete>
    fn Delete(&self, cx: &mut JSContext, request: RequestOrUSVString, options: &CacheQueryOptions) -> RootedPromise {
        let global = self.global();
        let promise = Promise::new(cx, &global);
        let request = match request_from_info(cx, &global, request) {
            Ok(r) => r,
            Err(e) => {
                promise.reject_error(cx, e);
                return promise;
            },
        };
        let query = query_for(cx, &request, options);
        if !query.ignore_method && !query.request.method.eq_ignore_ascii_case("GET") {
            promise.resolve_native(cx, &false);
            return promise;
        }
        let callback = self.get_or_setup_callback();
        let message = CacheStorageThreadMessage::DeleteEntries {
            cache_name: self.name.to_string(),
            query,
            callback,
            origin: global.origin().immutable().clone(),
        };
        self.send(cx, &promise, PendingKind::Deleted, message);
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-cache-keys>
    fn Keys(&self, cx: &mut JSContext, request: Option<RequestOrUSVString>, options: &CacheQueryOptions) -> RootedPromise {
        let global = self.global();
        let promise = Promise::new(cx, &global);
        // With a request, keys are the requests of the matching entries.
        if let Some(info) = request {
            let request = match request_from_info(cx, &global, info) {
                Ok(r) => r,
                Err(e) => {
                    promise.reject_error(cx, e);
                    return promise;
                },
            };
            let _ = query_for(cx, &request, options);
        }
        let callback = self.get_or_setup_callback();
        let message = CacheStorageThreadMessage::Keys {
            cache_name: self.name.to_string(),
            callback,
            origin: global.origin().immutable().clone(),
        };
        self.send(cx, &promise, PendingKind::Keys, message);
        promise
    }
}
