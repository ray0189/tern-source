//! `chrome-extension://<id>/…` and `tern-ext://…` for Servo's network layer.
//!
//! The handler runs on Servo's network threads (in the browser process, also in multiprocess
//! mode), so it reads a snapshot of installed extensions through a lock instead of touching
//! browser state. Access rules:
//!
//! * a WebView that belongs to the extension (its background page, its popup, or a tab Tern
//!   opened on one of its pages) may load any file of that extension;
//! * anyone else only gets files listed in `web_accessible_resources` for their origin (or
//!   their extension ID); everything else is a 404, so pages cannot probe for extensions;
//! * HTML documents are served with the extension's Content-Security-Policy (MV3 default:
//!   `script-src 'self' 'wasm-unsafe-eval'; object-src 'self'`), which Servo enforces.
//!
//! `tern-ext://` is the JS↔Rust bridge. Bridge requests are answered by the embedder from
//! `load_web_resource` before they reach this handler; anything that falls through (a load
//! the embedder declined) gets a 404 here.

use std::collections::HashMap;
use std::future::{Future, ready};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, RwLock};

use http::{HeaderValue, header};
use net_traits::request::Origin;
use servo::WebViewId;
use servo::protocol_handler::{DoneChannel, FetchContext, HttpStatus, ProtocolHandler, Request, ResourceFetchTiming, Response, ResponseBody};
use tern_extensions::manifest::WebAccessible;
use url::Url;

/// What the network side needs to know about one extension.
pub struct ServedExt {
    pub root: PathBuf,
    pub csp: String,
    pub war: Vec<WebAccessible>,
    /// Generated background page (`/_tern/background.html`).
    pub background_page: Option<String>,
    /// Static `importScripts` targets hoisted into the background page.
    pub known_imports: String,
}

#[derive(Default)]
pub struct Served {
    pub exts: HashMap<String, ServedExt>,
    /// WebViews owned by an extension (background, popup, its pages opened in tabs).
    pub webviews: HashMap<WebViewId, String>,
}

pub type SharedServed = Arc<RwLock<Served>>;

pub struct ExtensionProtocol(pub SharedServed);

type FutureResponse<'a> = Pin<Box<dyn Future<Output = Response> + Send + 'a>>;

impl ProtocolHandler for ExtensionProtocol {
    fn load<'a>(&'a self, request: &'a mut Request, _done: &mut DoneChannel, _context: &FetchContext) -> FutureResponse<'a> {
        let url = request.current_url();
        let timing = ResourceFetchTiming::new(request.timing_type());
        let not_found = |url| {
            let mut r = Response::new(url, ResourceFetchTiming::new(request.timing_type()));
            r.status = HttpStatus::new_raw(404, b"Not Found".to_vec());
            *r.body.lock() = ResponseBody::Done(Vec::new());
            r
        };
        let Some(id) = url.host_str().map(str::to_owned) else { return Box::pin(ready(not_found(url))) };
        let path = url.path().to_owned();
        let served = self.0.read().unwrap_or_else(|e| e.into_inner());
        let Some(ext) = served.exts.get(&id) else { return Box::pin(ready(not_found(url))) };
        let owner = request.target_webview_id.and_then(|w| served.webviews.get(&w)).cloned();
        let own = owner.as_deref() == Some(id.as_str());

        // Generated files.
        let generated = match path.as_str() {
            "/_tern/background.html" if own => ext.background_page.clone().map(|p| (p.into_bytes(), "text/html; charset=utf-8")),
            "/_tern/importscripts.js" if own => Some((
                tern_extensions::shim::import_scripts_helper(&ext.known_imports).into_bytes(),
                "text/javascript; charset=utf-8",
            )),
            _ => None,
        };
        let (body, mime) = match generated {
            Some(g) => g,
            None => {
                let allowed = own || {
                    let origin = match &request.origin {
                        Origin::Origin(o) => Url::parse(&format!("{}/", o.ascii_serialization())).ok(),
                        Origin::Client => None,
                    };
                    let rel = path.trim_start_matches('/');
                    ext.war.iter().any(|war| {
                        war.resources.iter().any(|g| g.matches(rel))
                            && (origin.as_ref().is_some_and(|o| war.matches.matches(o))
                                || owner.as_ref().is_some_and(|other| war.extension_ids.iter().any(|e| e == "*" || e == other)))
                    })
                };
                if !allowed || path.starts_with("/_tern/") {
                    return Box::pin(ready(not_found(url)));
                }
                let Some(file) = tern_extensions::resolve_inside(&ext.root, &path) else { return Box::pin(ready(not_found(url))) };
                let mime = tern_extensions::mime_for(&file);
                match std::fs::read(&file) {
                    Ok(b) => (b, mime),
                    Err(_) => return Box::pin(ready(not_found(url))),
                }
            },
        };
        let mut response = Response::new(url, timing);
        response.status = HttpStatus::default();
        response.headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
        if mime.starts_with("text/html") {
            if let Ok(v) = HeaderValue::from_str(&ext.csp) {
                response.headers.insert(header::CONTENT_SECURITY_POLICY, v);
            }
        }
        response.headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        *response.body.lock() = ResponseBody::Done(body);
        Box::pin(ready(response))
    }

    fn is_fetchable(&self) -> bool {
        // Extension documents have opaque origins (non-special scheme); without this their own
        // module scripts and fetch() calls would be rejected as cross-origin.
        true
    }

    fn is_secure(&self) -> bool {
        true
    }
}

/// Fallback for `tern-ext://` loads the embedder did not answer.
pub struct BridgeProtocol;

impl ProtocolHandler for BridgeProtocol {
    fn load<'a>(&'a self, request: &'a mut Request, _done: &mut DoneChannel, _context: &FetchContext) -> FutureResponse<'a> {
        let mut r = Response::new(request.current_url(), ResourceFetchTiming::new(request.timing_type()));
        r.status = HttpStatus::new_raw(404, b"Not Found".to_vec());
        *r.body.lock() = ResponseBody::Done(Vec::new());
        Box::pin(ready(r))
    }

    fn is_fetchable(&self) -> bool {
        true
    }

    fn is_secure(&self) -> bool {
        true
    }
}
