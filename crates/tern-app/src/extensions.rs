//! The WebExtensions host: Tern's side of `chrome.*`.
//!
//! * **Bridge.** JS contexts talk to Rust with `fetch`/XHR requests to `tern-ext://bridge/…`,
//!   which Servo hands to [`Browser::filter_request`] through `load_web_resource` before any
//!   network or CORS step. No new Servo IPC is involved. Requests carry a context token; each
//!   token maps to one extension and one context (background, popup, extension page in a tab,
//!   content script in a frame) and every call is checked against that extension's granted
//!   permissions here, never in JS.
//! * **Events** reach JS through a long poll (`tern-ext://bridge/poll`) that stays pending
//!   until something happens; a content script's events never pass through page-visible
//!   globals.
//! * **Background.** The MV3 service worker runs in a hidden WebView on a generated page; it is
//!   started on browser start/install and on events it listens for, and stopped after
//!   [`IDLE_TIMEOUT`] without activity (like Chrome's 30 s service-worker idle limit).
//! * **Content scripts** are one Servo `UserScript` per extension (see
//!   `tern_extensions::shim`); they register per frame and Rust decides what runs.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use euclid::Scale;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use serde_json::{Map, Value, json};
use servo::{
    OffscreenRenderingContext, RenderingContext, UserContentManager, UserScript, WebResourceLoad, WebResourceResponse,
    WebView, WebViewBuilder, WebViewId,
};
use tern_extensions::dnr::{self, Decision, RequestInfo, ResourceType as DnrType};
use tern_extensions::manifest::Background as BgKind;
use tern_extensions::pattern::{MatchPattern, PatternSet};
use tern_extensions::permissions::{self, ApiPermission, Requirement};
use tern_extensions::storage::Area;
use tern_extensions::{Pending, Registry, id, shim};
use url::Url;

use crate::browser::{Browser, Tab};
use crate::ext_protocol::{ServedExt, SharedServed};

pub const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const POLL_TIMEOUT: Duration = Duration::from_secs(25);
const REPLY_TIMEOUT: Duration = Duration::from_secs(30);
const STALE_CONTEXT: Duration = Duration::from_secs(90);
const WINDOW_ID: i64 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Background,
    Popup,
    /// An extension page in a tab (options page, pages opened with tabs.create…).
    Page,
    Content,
}

struct Context {
    ext: String,
    kind: Kind,
    webview: WebViewId,
    tab: Option<u64>,
    frame_id: i64,
    url: String,
    listens: HashSet<String>,
    queue: VecDeque<Value>,
    poll: Option<(WebResourceLoad, Instant)>,
    last_seen: Instant,
}

pub struct Bg {
    pub webview: WebView,
    pub started: Instant,
    last_activity: Instant,
    token: Option<String>,
}

pub struct Popup {
    pub ext: String,
    pub webview: WebView,
    pub ctx: Rc<OffscreenRenderingContext>,
    /// Size in logical pixels.
    pub size: (f32, f32),
    pub opened: Instant,
}

#[derive(Clone, Debug, Default)]
pub struct ActionState {
    pub badge_text: String,
    pub badge_tab: HashMap<u64, String>,
    pub badge_color: [u8; 4],
    pub title: Option<String>,
    pub popup: Option<String>,
    pub icon: Option<String>,
    pub disabled: bool,
    pub disabled_tabs: HashSet<u64>,
}

impl ActionState {
    pub fn badge_for(&self, tab: Option<u64>) -> &str {
        tab.and_then(|t| self.badge_tab.get(&t)).map(String::as_str).unwrap_or(&self.badge_text)
    }
    pub fn enabled_for(&self, tab: Option<u64>) -> bool {
        !self.disabled && !tab.is_some_and(|t| self.disabled_tabs.contains(&t))
    }
}

#[derive(Clone, Debug)]
pub struct MenuItem {
    pub ext: String,
    pub id: String,
    pub title: String,
    pub contexts: Vec<String>,
    pub parent: Option<String>,
    pub kind: String,
    pub enabled: bool,
    pub visible: bool,
    pub checked: bool,
    pub document_patterns: PatternSet,
    pub target_patterns: PatternSet,
}

/// What the page under a context menu looks like.
#[derive(Clone, Debug, Default)]
pub struct MenuTarget {
    pub page_url: String,
    pub link_url: Option<String>,
    pub image_url: Option<String>,
    pub editable: bool,
    pub selection: bool,
}

#[derive(Clone, Debug)]
struct Alarm {
    ext: String,
    name: String,
    at: f64,
    period: Option<f64>,
}

pub enum Prompt {
    Install(Box<Pending>),
    Permissions { ext: String, name: String, apis: Vec<ApiPermission>, hosts: Vec<MatchPattern>, lines: Vec<String>, waiter: WebResourceLoad },
}

impl Prompt {
    pub fn title(&self) -> String {
        match self {
            Prompt::Install(p) if p.replaces => format!("Update “{}”?", p.manifest.name),
            Prompt::Install(p) => format!("Add “{}”?", p.manifest.name),
            Prompt::Permissions { name, .. } => format!("“{name}” requests additional permissions"),
        }
    }
    pub fn lines(&self) -> &[String] {
        match self {
            Prompt::Install(p) => &p.consent,
            Prompt::Permissions { lines, .. } => lines,
        }
    }
}

struct PendingReply {
    sender: Option<WebResourceLoad>,
    outstanding: usize,
    deadline: Instant,
    targets: Vec<String>,
}

struct ScriptRun {
    load: WebResourceLoad,
    ext: String,
    deadline: Instant,
}

enum Notice {
    ScriptFailed(u64, String),
}

#[derive(Clone, PartialEq)]
struct TabSnap {
    url: String,
    title: String,
    loading: bool,
}

#[derive(Default)]
pub struct ExtHost {
    /// False in private windows: extensions do not run there (Chrome's default too).
    pub active: bool,
    pub registry: Option<Registry>,
    served: SharedServed,
    ucm: Option<Rc<UserContentManager>>,
    scripts: HashMap<String, Vec<Rc<UserScript>>>,
    content_keys: HashMap<String, String>,
    page_keys: HashMap<String, String>,
    contexts: HashMap<String, Context>,
    pub backgrounds: HashMap<String, Bg>,
    bg_queue: HashMap<String, Vec<Value>>,
    replies: HashMap<u64, PendingReply>,
    runs: HashMap<u64, ScriptRun>,
    next_id: u64,
    pub prompt: Option<Prompt>,
    pub actions: HashMap<String, ActionState>,
    pub menus: Vec<MenuItem>,
    alarms: Vec<Alarm>,
    pub popup: Option<Popup>,
    /// Where the UI drew the popup (logical points), for input routing.
    pub popup_rect: Option<egui::Rect>,
    /// Event names each background listened for at least once (wakes it later).
    wake_events: HashMap<String, HashSet<String>>,
    snapshot: HashMap<u64, TabSnap>,
    active_snapshot: Option<u64>,
    notices: Rc<RefCell<Vec<Notice>>>,
    pub log: VecDeque<String>,
    idle_timeout: Duration,
    frame_counter: i64,
    pub dnr_blocked: u64,
}

impl ExtHost {
    pub fn registry(&self) -> Option<&Registry> {
        self.registry.as_ref()
    }

    pub fn ucm(&self) -> Option<Rc<UserContentManager>> {
        self.ucm.clone()
    }

    pub fn note(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        eprintln!("tern-ext: {msg}");
        self.log.push_back(msg);
        while self.log.len() > 50 {
            self.log.pop_front();
        }
    }

    pub fn context_count(&self, ext: &str) -> usize {
        self.contexts.values().filter(|c| c.ext == ext).count()
    }

    pub fn content_context_count(&self, ext: &str) -> usize {
        self.contexts.values().filter(|c| c.ext == ext && c.kind == Kind::Content).count()
    }

    fn next(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
}

// ----- small helpers -------------------------------------------------------------------------

fn respond(load: WebResourceLoad, status: u16, body: &Value) {
    let url = load.request.url.clone().into_url();
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    let response = WebResourceResponse::new(url).status_code(StatusCode::from_u16(status).unwrap_or(StatusCode::OK)).headers(headers);
    let mut intercepted = load.intercept(response);
    intercepted.send_body_data(body.to_string().into_bytes());
    intercepted.finish();
}

fn ok(load: WebResourceLoad, value: Value) {
    respond(load, 200, &json!({ "ok": true, "value": value }));
}

fn fail(load: WebResourceLoad, error: impl Into<String>) {
    respond(load, 200, &json!({ "ok": false, "error": error.into() }));
}

fn header_str<'a>(load: &'a WebResourceLoad, name: &str) -> Option<&'a str> {
    load.request.headers.get(name).and_then(|v| v.to_str().ok())
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| b.get(i + 1..i + 3)).flatten().and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(v) => {
                out.push(v);
                i += 3;
            },
            None => {
                out.push(b[i]);
                i += 1;
            },
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn call_payload(load: &WebResourceLoad) -> Value {
    header_str(load, "x-tern-call").map(percent_decode).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null)
}

fn now_ms() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

fn arg(args: &[Value], i: usize) -> &Value {
    args.get(i).unwrap_or(&Value::Null)
}

fn dnr_type(req: &servo::WebResourceRequest) -> DnrType {
    match format!("{:?}", req.destination).as_str() {
        "Document" if req.is_for_main_frame => DnrType::MainFrame,
        "Document" | "Frame" | "IFrame" => DnrType::SubFrame,
        "Script" | "Worker" | "SharedWorker" | "ServiceWorker" | "AudioWorklet" | "PaintWorklet" => DnrType::Script,
        "Style" => DnrType::Stylesheet,
        "Image" => DnrType::Image,
        "Font" => DnrType::Font,
        "Audio" | "Video" | "Track" => DnrType::Media,
        "Report" => DnrType::CspReport,
        "Object" | "Embed" => DnrType::Object,
        "None" | "Json" | "Text" => DnrType::XmlHttpRequest,
        _ => DnrType::Other,
    }
}

impl Browser {
    // ----- startup -------------------------------------------------------------------------

    /// Load installed extensions and start their background pages. `served` is shared with
    /// the `chrome-extension://` protocol handler registered in the Servo builder.
    pub fn init_extensions(&mut self, served: SharedServed) {
        self.ext.served = served;
        self.ext.idle_timeout = std::env::var("TERN_EXT_IDLE_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .map(Duration::from_secs)
            .unwrap_or(IDLE_TIMEOUT);
        if self.private {
            return;
        }
        self.ext.active = true;
        let dir = self.profile.dir().map(|d| d.join("Extensions"));
        let mut registry = Registry::new(dir);
        registry.load(&self.profile);
        for (id, why) in &registry.broken {
            eprintln!("tern-ext: could not load {id}: {why}");
        }
        self.ext.registry = Some(registry);
        self.ext.ucm = Some(Rc::new(UserContentManager::new(&self.servo)));
        let ids: Vec<String> = self.ext.registry.as_ref().unwrap().enabled().map(|e| e.id.clone()).collect();
        for id in &ids {
            self.ext_activate(id);
        }
        for id in ids {
            self.ext_queue_bg_event(&id, json!({ "e": "runtime.onStartup", "args": [] }));
        }
    }

    /// Publish an enabled extension: protocol handler entry, user scripts, background.
    fn ext_activate(&mut self, id: &str) {
        let Some(ext) = self.ext.registry.as_ref().and_then(|r| r.get(id)) else { return };
        let (background_page, known_imports) = match &ext.manifest.background {
            Some(BgKind::ServiceWorker { script, module }) => {
                let src = ext.read_text(script);
                let imports = src.as_deref().map(shim::static_imports).unwrap_or_default();
                (Some(shim::background_page(std::slice::from_ref(script), *module, src.as_deref())), imports.join(","))
            },
            Some(BgKind::Scripts(s)) => (Some(shim::background_page(s, false, None)), String::new()),
            None => (None, String::new()),
        };
        let served = ServedExt {
            root: ext.root.clone(),
            csp: tern_extensions::manifest::served_csp(&ext.manifest.csp_extension_pages, &ext.id),
            war: ext.manifest.web_accessible_resources.clone(),
            background_page,
            known_imports,
        };
        let content_key = id::random_token();
        let page_key = id::random_token();
        let mut scripts = vec![Rc::new(UserScript::new(shim::extension_page_script(ext, &page_key), None))];
        if let Some(src) = shim::content_bootstrap(ext, &content_key) {
            scripts.push(Rc::new(UserScript::new(src, None)));
        }
        let action = ext.manifest.action.clone();
        self.ext.served.write().unwrap_or_else(|e| e.into_inner()).exts.insert(id.to_owned(), served);
        if let Some(ucm) = &self.ext.ucm {
            for s in &scripts {
                ucm.add_script(s.clone());
            }
        }
        self.ext.scripts.insert(id.to_owned(), scripts);
        self.ext.content_keys.retain(|_, v| v != id);
        self.ext.page_keys.retain(|_, v| v != id);
        self.ext.content_keys.insert(content_key, id.to_owned());
        self.ext.page_keys.insert(page_key, id.to_owned());
        self.ext.actions.insert(
            id.to_owned(),
            ActionState {
                title: action.as_ref().and_then(|a| a.default_title.clone()),
                popup: action.as_ref().and_then(|a| a.default_popup.clone()),
                badge_color: [0x5a, 0x5a, 0x5a, 0xff],
                ..Default::default()
            },
        );
        self.ext_start_background(id);
    }

    /// Withdraw an extension from the engine (disable / uninstall / before reload).
    fn ext_deactivate(&mut self, id: &str) {
        if let (Some(ucm), Some(scripts)) = (&self.ext.ucm, self.ext.scripts.remove(id)) {
            for s in scripts {
                ucm.remove_script(s);
            }
        }
        self.ext.content_keys.retain(|_, v| v != id);
        self.ext.page_keys.retain(|_, v| v != id);
        self.ext_stop_background(id);
        if self.ext.popup.as_ref().is_some_and(|p| p.ext == id) {
            self.ext_close_popup();
        }
        let tokens: Vec<String> = self.ext.contexts.iter().filter(|(_, c)| c.ext == id).map(|(t, _)| t.clone()).collect();
        for t in tokens {
            self.ext_drop_context(&t);
        }
        {
            let mut served = self.ext.served.write().unwrap_or_else(|e| e.into_inner());
            served.exts.remove(id);
            served.webviews.retain(|_, e| e != id);
        }
        self.ext.menus.retain(|m| m.ext != id);
        self.ext.alarms.retain(|a| a.ext != id);
        self.ext.actions.remove(id);
        self.ext.bg_queue.remove(id);
        if let Some(r) = self.ext.registry.as_mut() {
            for e in r.extensions.iter_mut().filter(|e| e.id == id) {
                e.rules.session.clear();
            }
        }
    }

    // ----- install / enable / remove --------------------------------------------------------

    /// Validate an extension (folder, .zip or .crx) and ask the user for consent.
    pub fn ext_prepare_install(&mut self, path: &Path) -> Result<(), String> {
        let Some(reg) = self.ext.registry.as_ref() else { return Err("Extensions are off in private windows".into()) };
        let pending = reg.prepare(path)?;
        if let Some(Prompt::Install(old)) = self.ext.prompt.take() {
            reg.discard(*old);
        }
        eprintln!("tern-ext: install prompt for {} ({}): {:?}", pending.manifest.name, pending.id, pending.consent);
        self.ext.prompt = Some(Prompt::Install(Box::new(pending)));
        self.window.request_redraw();
        Ok(())
    }

    /// The user answered the consent prompt.
    pub fn ext_answer_prompt(&mut self, accept: bool) {
        match self.ext.prompt.take() {
            Some(Prompt::Install(pending)) => {
                let Some(reg) = self.ext.registry.as_mut() else { return };
                if !accept {
                    reg.discard(*pending);
                    return;
                }
                let replaces = pending.replaces;
                let id = pending.id.clone();
                if replaces {
                    self.ext_deactivate(&id);
                }
                let reg = self.ext.registry.as_mut().unwrap();
                match reg.commit(*pending, &self.profile) {
                    Ok(id) => {
                        let name = reg.get(&id).map(|e| e.name().to_owned()).unwrap_or_default();
                        for e in reg.get(&id).map(|e| e.errors.clone()).unwrap_or_default() {
                            self.ext.note(format!("{name}: {e}"));
                        }
                        self.ext_activate(&id);
                        let reason = if replaces { "update" } else { "install" };
                        self.ext_queue_bg_event(&id, json!({ "e": "runtime.onInstalled", "args": [{ "reason": reason }] }));
                        self.toast(format!("Added {name}"));
                        eprintln!("tern-ext: installed {name} ({id})");
                    },
                    Err(e) => {
                        self.ext.note(format!("install failed: {e}"));
                        self.toast(format!("Could not add extension: {e}"));
                    },
                }
            },
            Some(Prompt::Permissions { ext, apis, hosts, waiter, .. }) => {
                if !accept {
                    return ok(waiter, json!(false));
                }
                if let Some(e) = self.ext.registry.as_mut().and_then(|r| r.get_mut(&ext)) {
                    for a in &apis {
                        e.granted.grant_api(*a);
                    }
                    for h in &hosts {
                        e.granted.grant_host(h);
                    }
                }
                if let Some(r) = self.ext.registry.as_ref() {
                    r.save(&ext, &self.profile);
                }
                let added = json!({ "permissions": apis.iter().map(|a| a.name()).collect::<Vec<_>>(), "origins": hosts.iter().map(|h| h.as_str()).collect::<Vec<_>>() });
                self.ext_emit(&ext, "permissions.onAdded", json!([added]), None);
                ok(waiter, json!(true));
            },
            None => {},
        }
    }

    pub fn ext_set_enabled(&mut self, id: &str, enabled: bool) {
        let Some(reg) = self.ext.registry.as_mut() else { return };
        let was = reg.get(id).is_some_and(|e| e.enabled);
        reg.set_enabled(id, enabled, &self.profile);
        if was && !enabled {
            self.ext_deactivate(id);
        } else if !was && enabled {
            self.ext_activate(id);
        }
    }

    pub fn ext_uninstall(&mut self, id: &str) {
        self.ext_deactivate(id);
        self.ext.wake_events.remove(id);
        if let Some(reg) = self.ext.registry.as_mut() {
            reg.uninstall(id, &self.profile);
        }
    }

    /// Reload an extension from disk (developer workflow for unpacked extensions).
    pub fn ext_reload(&mut self, id: &str) -> Result<(), String> {
        let root = self.ext.registry.as_ref().and_then(|r| r.get(id)).map(|e| e.root.clone()).ok_or("unknown extension")?;
        let source = self.ext.registry.as_ref().and_then(|r| r.get(id)).map(|e| e.source).unwrap();
        if source != tern_extensions::Source::Unpacked {
            // Packed extensions are re-read from their installed folder.
            self.ext_deactivate(id);
            let reg = self.ext.registry.as_mut().unwrap();
            let pending = reg.prepare(&root)?;
            if pending.id != id {
                reg.discard(pending);
                self.ext_activate(id);
                return Err("installed folder no longer matches the extension".into());
            }
            reg.commit(pending, &self.profile)?;
        } else {
            let pending = self.ext.registry.as_ref().unwrap().prepare(&root)?;
            self.ext_deactivate(id);
            self.ext.registry.as_mut().unwrap().commit(pending, &self.profile)?;
        }
        self.ext_activate(id);
        self.ext_queue_bg_event(id, json!({ "e": "runtime.onInstalled", "args": [{ "reason": "update" }] }));
        Ok(())
    }

    pub fn ext_revoke_host(&mut self, id: &str, pattern: &str) {
        if let Some(e) = self.ext.registry.as_mut().and_then(|r| r.get_mut(id)) {
            e.granted.revoke_host(pattern);
        }
        if let Some(r) = self.ext.registry.as_ref() {
            r.save(id, &self.profile);
        }
    }

    pub fn ext_grant_host(&mut self, id: &str, pattern: &str) {
        let Ok(p) = MatchPattern::parse(pattern) else { return };
        if let Some(e) = self.ext.registry.as_mut().and_then(|r| r.get_mut(id)) {
            // Only what the extension asked for can be granted back.
            if e.manifest.requested_hosts().iter().chain(e.manifest.optional_host_permissions.iter()).any(|r| r == &p) {
                e.granted.grant_host(&p);
            }
        }
        if let Some(r) = self.ext.registry.as_ref() {
            r.save(id, &self.profile);
        }
    }

    // ----- background lifecycle ------------------------------------------------------------

    fn ext_has_background(&self, id: &str) -> bool {
        self.ext.registry.as_ref().and_then(|r| r.get(id)).is_some_and(|e| e.enabled && e.manifest.background.is_some())
    }

    pub fn ext_start_background(&mut self, id: &str) {
        if self.ext.backgrounds.contains_key(id) || !self.ext_has_background(id) {
            return;
        }
        let Ok(url) = Url::parse(&format!("chrome-extension://{id}/_tern/background.html")) else { return };
        let mut builder = WebViewBuilder::new(&self.servo, self.offscreen.clone())
            .url(url)
            .hidpi_scale_factor(Scale::new(self.scale))
            .delegate(self.delegate());
        if let Some(ucm) = self.ext.ucm() {
            builder = builder.user_content_manager(ucm);
        }
        let webview = builder.build();
        webview.hide();
        self.ext.served.write().unwrap_or_else(|e| e.into_inner()).webviews.insert(webview.id(), id.to_owned());
        let now = Instant::now();
        eprintln!("tern-ext: background started for {id}");
        self.ext.backgrounds.insert(id.to_owned(), Bg { webview, started: now, last_activity: now, token: None });
    }

    fn ext_stop_background(&mut self, id: &str) {
        if let Some(bg) = self.ext.backgrounds.remove(id) {
            self.ext.served.write().unwrap_or_else(|e| e.into_inner()).webviews.remove(&bg.webview.id());
            if let Some(t) = bg.token {
                self.ext_drop_context(&t);
            }
            eprintln!("tern-ext: background stopped for {id} after {} s", bg.started.elapsed().as_secs());
            drop(bg.webview);
        }
    }

    /// Queue an event for the background page, starting it if needed.
    fn ext_queue_bg_event(&mut self, id: &str, event: Value) {
        if !self.ext_has_background(id) {
            return;
        }
        let token = self.ext.backgrounds.get(id).and_then(|b| b.token.clone());
        match token.filter(|t| self.ext.contexts.contains_key(t)) {
            Some(t) => self.ext_push(&t, event),
            None => {
                self.ext.bg_queue.entry(id.to_owned()).or_default().push(event);
                self.ext_start_background(id);
            },
        }
        if let Some(bg) = self.ext.backgrounds.get_mut(id) {
            bg.last_activity = Instant::now();
        }
    }

    // ----- contexts and events -------------------------------------------------------------

    fn ext_new_context(&mut self, ext: &str, kind: Kind, webview: WebViewId, tab: Option<u64>, frame_id: i64, url: &str) -> String {
        let token = id::random_token();
        let now = Instant::now();
        self.ext.contexts.insert(
            token.clone(),
            Context {
                ext: ext.to_owned(),
                kind,
                webview,
                tab,
                frame_id,
                url: url.to_owned(),
                listens: HashSet::new(),
                queue: VecDeque::new(),
                poll: None,
                last_seen: now,
            },
        );
        token
    }

    fn ext_drop_context(&mut self, token: &str) {
        if let Some(mut c) = self.ext.contexts.remove(token) {
            if let Some((load, _)) = c.poll.take() {
                respond(load, 200, &json!({ "stop": true }));
            }
            // Messages waiting on this context will not be answered.
            let ids: Vec<u64> = self.ext.replies.iter().filter(|(_, r)| r.targets.iter().any(|t| t == token)).map(|(i, _)| *i).collect();
            for i in ids {
                self.ext_reply(i, token, false, Value::Null);
            }
        }
    }

    fn ext_push(&mut self, token: &str, event: Value) {
        if let Some(c) = self.ext.contexts.get_mut(token) {
            c.queue.push_back(event);
        }
        self.ext_flush(token);
    }

    fn ext_flush(&mut self, token: &str) {
        let Some(c) = self.ext.contexts.get_mut(token) else { return };
        if c.queue.is_empty() || c.poll.is_none() {
            return;
        }
        let events: Vec<Value> = c.queue.drain(..).collect();
        let (load, _) = c.poll.take().unwrap();
        respond(load, 200, &json!({ "events": events }));
    }

    /// Deliver an event to an extension's contexts that listen for it. Pages get it always
    /// (the background is woken if it listened for this event before); content scripts only
    /// when `tab` is given and matches.
    fn ext_emit(&mut self, ext: &str, name: &str, args: Value, content_tab: Option<u64>) {
        let event = json!({ "e": name, "args": args });
        let targets: Vec<String> = self
            .ext
            .contexts
            .iter()
            .filter(|(_, c)| {
                c.ext == ext
                    && c.listens.contains(name)
                    && match c.kind {
                        Kind::Content => content_tab.is_some_and(|t| c.tab == Some(t)) || name.starts_with("storage."),
                        Kind::Background => false,
                        _ => true,
                    }
            })
            .map(|(t, _)| t.clone())
            .collect();
        for t in targets {
            self.ext_push(&t, event.clone());
        }
        let bg_listens = self.ext.wake_events.get(ext).is_some_and(|s| s.contains(name));
        if bg_listens {
            self.ext_queue_bg_event(ext, event);
        }
    }

    // ----- the bridge ----------------------------------------------------------------------

    /// Called first for every resource request. Returns the load if Tern's normal filtering
    /// (Shield) should still see it.
    pub fn ext_filter(&mut self, webview: WebViewId, load: WebResourceLoad) -> Option<WebResourceLoad> {
        let url = load.request.url.clone().into_url();
        let referrer: Option<Url> = load.request.referrer_url.clone().map(|r| r.into_url());
        if url.scheme() == tern_extensions::BRIDGE_SCHEME {
            if self.ext.active {
                self.ext_bridge(webview, load);
            } else {
                respond(load, 404, &Value::Null);
            }
            return None;
        }
        if !self.ext.active {
            return Some(load);
        }
        let owner = self.ext.served.read().unwrap_or_else(|e| e.into_inner()).webviews.get(&webview).cloned();
        let kind = dnr_type(&load.request);
        // Top-level navigation of a tab: decide whether it may host an extension page.
        if kind == DnrType::MainFrame && self.tab_id_for(webview).is_some() {
            let mut served = self.ext.served.write().unwrap_or_else(|e| e.into_inner());
            if url.scheme() == tern_extensions::SCHEME {
                let id = url.host_str().unwrap_or("").to_owned();
                let referrer_ok = referrer.as_ref().is_none_or(|r| r.scheme() == tern_extensions::SCHEME && r.host_str() == Some(&id));
                let war_ok = self.ext.registry.as_ref().and_then(|r| r.get(&id)).is_some_and(|e| {
                    tern_extensions::manifest::is_web_accessible(&e.manifest, url.path(), referrer.as_ref(), None)
                });
                if served.exts.contains_key(&id) && (referrer_ok || war_ok) {
                    served.webviews.insert(webview, id);
                } else {
                    served.webviews.remove(&webview);
                }
            } else {
                served.webviews.remove(&webview);
            }
        }
        if url.scheme() == tern_extensions::SCHEME {
            return None; // served by the protocol handler; never filtered
        }
        if owner.is_some() && kind != DnrType::MainFrame {
            // An extension's own requests are not subject to Shield or other extensions' rules.
            return None;
        }
        // declarativeNetRequest.
        let tab = self.tab_id_for(webview);
        let page = self.tab_page_url(webview);
        let initiator = if kind == DnrType::MainFrame { None } else { referrer.clone().or(page) };
        let method = load.request.method.as_str().to_ascii_lowercase();
        let decision = self.ext.registry.as_ref().map(|r| {
            r.dnr_decide(&RequestInfo { url: &url, initiator: initiator.as_ref(), resource_type: kind, method: &method, tab_id: tab.map(|t| t as i64) })
        });
        match decision.unwrap_or(Decision::None) {
            Decision::None => Some(load),
            Decision::Block { extension, rule } => {
                self.ext.dnr_blocked += 1;
                eprintln!("tern-ext: dnr {extension} rule {rule} blocked {url}");
                // Reported through Shield: the tab's blocked counter, the Shield panel's
                // per-host list and Shield's statistics all include extension blocks.
                let page_url = self.tab_page_url(webview).map(|u| u.to_string()).unwrap_or_default();
                let shield_kind = crate::browser::resource_type(&load.request);
                let host = tern_shield::site_key(url.as_str());
                if let Some(tab) = self.find_tab_mut(webview) {
                    tab.blocked += 1;
                    *tab.blocked_hosts.entry(host).or_default() += 1;
                }
                self.shield.record_external_block(url.as_str(), &page_url, shield_kind, format!("extension {extension} rule {rule}"));
                if self.is_active_webview(webview) {
                    self.window.request_redraw();
                }
                let response = WebResourceResponse::new(url.clone()).status_code(StatusCode::FORBIDDEN);
                load.intercept(response).cancel();
                None
            },
            Decision::Redirect { extension, rule, to } => {
                eprintln!("tern-ext: dnr {extension} rule {rule} redirects {url} -> {to}");
                if kind == DnrType::MainFrame {
                    drop(load.intercept(WebResourceResponse::new(url.clone()).status_code(StatusCode::NO_CONTENT)));
                    if let Some(w) = self.webview_by_id(webview) {
                        w.load(to);
                    }
                } else if to.scheme() == tern_extensions::SCHEME && to.host_str() == Some(extension.as_str()) {
                    // Serve the extension file in place of the original resource.
                    let file = self.ext.registry.as_ref().and_then(|r| r.get(&extension)).and_then(|e| e.resolve(to.path()));
                    match file.and_then(|f| std::fs::read(&f).ok().map(|b| (b, tern_extensions::mime_for(&f)))) {
                        Some((body, mime)) => {
                            let mut h = HeaderMap::new();
                            h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
                            let mut l = load.intercept(WebResourceResponse::new(url.clone()).headers(h));
                            l.send_body_data(body);
                            l.finish();
                        },
                        None => load.intercept(WebResourceResponse::new(url.clone()).status_code(StatusCode::NOT_FOUND)).cancel(),
                    }
                } else {
                    // Servo cannot re-target an intercepted subresource request; block it
                    // rather than silently letting the original through.
                    self.ext.note(format!("redirect of a subresource to {to} is not supported; request blocked"));
                    load.intercept(WebResourceResponse::new(url.clone()).status_code(StatusCode::FORBIDDEN)).cancel();
                }
                None
            },
        }
    }

    fn webview_by_id(&self, id: WebViewId) -> Option<WebView> {
        self.spaces.iter().flat_map(|w| w.tabs.iter()).filter_map(|t| t.webview.clone()).find(|w| w.id() == id)
    }

    fn tab_id_for(&self, webview: WebViewId) -> Option<u64> {
        self.spaces.iter().flat_map(|w| w.tabs.iter()).find(|t| t.webview.as_ref().is_some_and(|w| w.id() == webview)).map(|t| t.id)
    }

    fn tab_page_url(&self, webview: WebViewId) -> Option<Url> {
        self.spaces
            .iter()
            .flat_map(|w| w.tabs.iter())
            .find(|t| t.webview.as_ref().is_some_and(|w| w.id() == webview))
            .and_then(|t| Url::parse(&t.page_url).ok())
    }

    fn find_tab(&self, id: u64) -> Option<(usize, usize, &Tab)> {
        self.spaces.iter().enumerate().find_map(|(s, ws)| ws.tabs.iter().position(|t| t.id == id).map(|i| (s, i, &ws.tabs[i])))
    }

    fn active_tab_id(&self) -> Option<u64> {
        self.active_tab().map(|t| t.id)
    }

    fn ext_bridge(&mut self, webview: WebViewId, load: WebResourceLoad) {
        let op = load.request.url.path().trim_start_matches('/').to_owned();
        let payload = call_payload(&load);
        match op.as_str() {
            "register" | "register-page" => {
                let boot = header_str(&load, "x-tern-boot").unwrap_or("").to_owned();
                let keys = if op == "register" { &self.ext.content_keys } else { &self.ext.page_keys };
                let Some(ext) = keys.get(&boot).cloned() else { return respond(load, 403, &Value::Null) };
                if payload["ext"].as_str() != Some(ext.as_str()) {
                    return respond(load, 403, &Value::Null);
                }
                let url = payload["url"].as_str().unwrap_or("").to_owned();
                let top = payload["top"].as_bool().unwrap_or(false);
                let plan = if op == "register" { self.ext_register_content(&ext, webview, &url, top) } else { self.ext_register_page(&ext, webview, &url) };
                match plan {
                    Some(v) => respond(load, 200, &v),
                    None => respond(load, 204, &Value::Null),
                }
            },
            "poll" | "call" => {
                let token = header_str(&load, "x-tern-token").unwrap_or("").to_owned();
                let Some(ctx) = self.ext.contexts.get_mut(&token) else { return respond(load, 200, &json!({ "ok": false, "error": "Extension context invalidated.", "stop": true })) };
                if ctx.webview != webview {
                    // Tokens are bound to the WebView they were issued for.
                    return respond(load, 403, &Value::Null);
                }
                ctx.last_seen = Instant::now();
                let (ext, kind) = (ctx.ext.clone(), ctx.kind);
                if kind == Kind::Background {
                    if let Some(bg) = self.ext.backgrounds.get_mut(&ext) {
                        if op == "call" && payload["m"] != "runtime.listen" {
                            bg.last_activity = Instant::now();
                        }
                    }
                }
                if op == "poll" {
                    let ctx = self.ext.contexts.get_mut(&token).unwrap();
                    if let Some((old, _)) = ctx.poll.take() {
                        respond(old, 200, &json!({ "events": [] }));
                    }
                    ctx.poll = Some((load, Instant::now()));
                    self.ext_flush(&token);
                } else {
                    let method = payload["m"].as_str().unwrap_or("").to_owned();
                    let args = payload["a"].as_array().cloned().unwrap_or_default();
                    self.ext_call(&token, &ext, kind, &method, args, load);
                }
            },
            _ => respond(load, 404, &Value::Null),
        }
    }

    fn ext_context_data(&self, ext: &str) -> Value {
        let reg = self.ext.registry.as_ref().unwrap();
        reg.get(ext).map(|e| shim::context_data(e, &reg.ui_locale)).unwrap_or(Value::Null)
    }

    fn ext_register_content(&mut self, ext: &str, webview: WebViewId, url: &str, top: bool) -> Option<Value> {
        let tab = self.tab_id_for(webview);
        self.ext.registry.as_ref()?;
        if top {
            // A new top-level document: everything this extension had in that tab is gone.
            let stale: Vec<String> =
                self.ext.contexts.iter().filter(|(_, c)| c.ext == ext && c.webview == webview && c.kind != Kind::Background && c.kind != Kind::Popup).map(|(t, _)| t.clone()).collect();
            for t in stale {
                self.ext_drop_context(&t);
            }
        }
        let parsed = Url::parse(url).ok()?;
        // Only tabs get content scripts (not the extension's own background/popup WebViews).
        tab?;
        let reg = self.ext.registry.as_ref()?;
        let entries: Vec<usize> = reg.content_scripts_for(&parsed, top).into_iter().filter(|(id, _)| id == ext).map(|(_, i)| i).collect();
        if entries.is_empty() {
            return None;
        }
        let frame_id = if top {
            0
        } else {
            self.ext.frame_counter += 1;
            self.ext.frame_counter
        };
        let mut ctx = self.ext_context_data(ext);
        let token = self.ext_new_context(ext, Kind::Content, webview, tab, frame_id, url);
        ctx["frameId"] = json!(frame_id);
        Some(json!({ "token": token, "entries": entries, "ctx": ctx }))
    }

    fn ext_register_page(&mut self, ext: &str, webview: WebViewId, url: &str) -> Option<Value> {
        // Rust, not the page, decides what kind of context this is.
        let owner = self.ext.served.read().unwrap_or_else(|e| e.into_inner()).webviews.get(&webview).cloned();
        if owner.as_deref() != Some(ext) {
            return None;
        }
        let is_bg = self.ext.backgrounds.get(ext).is_some_and(|b| b.webview.id() == webview);
        let is_popup = self.ext.popup.as_ref().is_some_and(|p| p.webview.id() == webview);
        let tab = self.tab_id_for(webview);
        let kind = if is_bg {
            Kind::Background
        } else if is_popup {
            Kind::Popup
        } else if tab.is_some() {
            Kind::Page
        } else {
            return None;
        };
        if kind != Kind::Content {
            // One live page context per WebView: reloads replace the old one.
            let stale: Vec<String> = self.ext.contexts.iter().filter(|(_, c)| c.webview == webview && c.kind == kind).map(|(t, _)| t.clone()).collect();
            for t in stale {
                self.ext_drop_context(&t);
            }
        }
        let mut ctx = self.ext_context_data(ext);
        let token = self.ext_new_context(ext, kind, webview, tab, 0, url);
        if is_bg {
            if let Some(bg) = self.ext.backgrounds.get_mut(ext) {
                bg.token = Some(token.clone());
            }
            for e in self.ext.bg_queue.remove(ext).unwrap_or_default() {
                if let Some(c) = self.ext.contexts.get_mut(&token) {
                    c.queue.push_back(e);
                }
            }
        }
        ctx["token"] = json!(token);
        ctx["kind"] = json!("page");
        ctx["background"] = json!(is_bg);
        ctx["popup"] = json!(is_popup);
        Some(ctx)
    }

    // ----- API dispatch --------------------------------------------------------------------

    fn ext_call(&mut self, token: &str, ext: &str, kind: Kind, method: &str, args: Vec<Value>, load: WebResourceLoad) {
        let Some(e) = self.ext.registry.as_ref().and_then(|r| r.get(ext)) else { return fail(load, "Extension context invalidated.") };
        if !e.enabled {
            return fail(load, "Extension context invalidated.");
        }
        let allowed = match permissions::requirement(method) {
            Requirement::None => Ok(()),
            Requirement::Api(p) => if e.has_api(p) { Ok(()) } else { Err(format!("'{}' permission is required", p.name())) },
            Requirement::AnyOf(a, b) => {
                if e.has_api(a) || e.has_api(b) { Ok(()) } else { Err(format!("'{}' permission is required", a.name())) }
            },
            Requirement::ExtensionPagesOnly(p) => {
                if kind == Kind::Content {
                    Err(format!("{method} is not available in content scripts"))
                } else if let Some(p) = p.filter(|p| !e.has_api(*p)) {
                    Err(format!("'{}' permission is required", p.name()))
                } else {
                    Ok(())
                }
            },
            Requirement::Unsupported => Err(format!("chrome.{method} is not supported in Tern")),
        };
        if let Err(msg) = allowed {
            if !method.starts_with("runtime.") || method == "runtime.openOptionsPage" {
                eprintln!("tern-ext: denied {ext} {method}: {msg}");
            }
            return fail(load, msg);
        }
        let result = match method.split_once('.').map(|(ns, _)| ns).unwrap_or("") {
            "runtime" => return self.ext_runtime(token, ext, kind, method, &args, load),
            "storage" => self.ext_storage(ext, method, &args),
            "tabs" => return self.ext_tabs(token, ext, method, &args, load),
            "scripting" => return self.ext_scripting(token, ext, method, &args, load),
            "dnr" => self.ext_dnr(ext, method, &args),
            "action" => self.ext_action(ext, method, &args),
            "contextMenus" => self.ext_menus(ext, method, &args),
            "alarms" => self.ext_alarms(ext, method, &args),
            "permissions" => return self.ext_permissions(ext, method, &args, load),
            _ => Err(format!("chrome.{method} is not supported in Tern")),
        };
        match result {
            Ok(v) => ok(load, v),
            Err(e) => fail(load, e),
        }
    }

    fn ext_runtime(&mut self, token: &str, ext: &str, kind: Kind, method: &str, args: &[Value], load: WebResourceLoad) {
        match method {
            "runtime.listen" => {
                let name = arg(args, 0).as_str().unwrap_or("").to_owned();
                if let Some(c) = self.ext.contexts.get_mut(token) {
                    c.listens.insert(name.clone());
                }
                if kind == Kind::Background {
                    self.ext.wake_events.entry(ext.to_owned()).or_default().insert(name);
                }
                ok(load, Value::Null)
            },
            "runtime.ready" => ok(load, Value::Null),
            "runtime.getManifest" => ok(load, self.ext.registry.as_ref().and_then(|r| r.get(ext)).map(|e| e.manifest.raw.clone()).unwrap_or_default()),
            "runtime.getPlatformInfo" => {
                let os = if cfg!(target_os = "macos") { "mac" } else if cfg!(windows) { "win" } else { "linux" };
                let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x86-64" };
                ok(load, json!({ "os": os, "arch": arch, "nacl_arch": arch }))
            },
            "runtime.setUninstallURL" => ok(load, Value::Null),
            "runtime.openOptionsPage" => {
                let page = self.ext.registry.as_ref().and_then(|r| r.get(ext)).and_then(|e| e.manifest.options_page.clone().map(|p| e.url(&p)));
                match page.and_then(|p| Url::parse(&p).ok()) {
                    Some(u) => {
                        self.ext_open_tab(ext, u, true);
                        ok(load, Value::Null)
                    },
                    None => fail(load, "This extension has no options page."),
                }
            },
            "runtime.reload" => {
                ok(load, Value::Null);
                let id = ext.to_owned();
                if let Err(e) = self.ext_reload(&id) {
                    self.ext.note(format!("reload failed: {e}"));
                }
            },
            "runtime.popupSize" => {
                let w = arg(args, 0).as_f64().unwrap_or(0.0).clamp(25.0, 800.0) as f32;
                let h = arg(args, 1).as_f64().unwrap_or(0.0).clamp(25.0, 600.0) as f32;
                if let Some(p) = self.ext.popup.as_mut().filter(|p| p.ext == ext) {
                    p.size = (w, h);
                    let phys = dpi::PhysicalSize::new((w * self.scale) as u32, (h * self.scale) as u32);
                    p.webview.resize(phys);
                }
                ok(load, Value::Null)
            },
            "runtime.sendMessage" => {
                let msg = arg(args, 0).clone();
                let sender = self.ext_sender(token);
                // To all of the extension's pages except the sender.
                let targets: Vec<String> = self
                    .ext
                    .contexts
                    .iter()
                    .filter(|(t, c)| c.ext == ext && t.as_str() != token && c.kind != Kind::Content && c.kind != Kind::Background && c.listens.contains("runtime.onMessage"))
                    .map(|(t, _)| t.clone())
                    .collect();
                let to_bg = kind != Kind::Background && self.ext_has_background(ext);
                self.ext_send(ext, msg, sender, targets, to_bg, load);
            },
            "runtime.reply" => {
                let id = arg(args, 0).as_u64().unwrap_or(0);
                let has = arg(args, 1).as_bool().unwrap_or(false);
                self.ext_reply(id, token, has, arg(args, 2).clone());
                ok(load, Value::Null)
            },
            "runtime.connect" => fail(load, "runtime.connect is not supported in Tern"),
            _ => fail(load, format!("chrome.{method} is not supported in Tern")),
        }
    }

    /// The `sender` object listeners get.
    fn ext_sender(&self, token: &str) -> Value {
        let Some(c) = self.ext.contexts.get(token) else { return json!({}) };
        let mut s = json!({ "id": c.ext, "url": c.url });
        if let Ok(u) = Url::parse(&c.url) {
            s["origin"] = json!(u.origin().ascii_serialization());
        }
        if c.kind == Kind::Content || c.kind == Kind::Page {
            if let Some(tab) = c.tab.and_then(|t| self.ext_tab_json(&c.ext, t)) {
                s["tab"] = tab;
                s["frameId"] = json!(c.frame_id);
            }
        }
        s
    }

    fn ext_send(&mut self, ext: &str, msg: Value, sender: Value, targets: Vec<String>, to_bg: bool, load: WebResourceLoad) {
        if targets.is_empty() && !to_bg {
            return fail(load, "Could not establish connection. Receiving end does not exist.");
        }
        let id = self.ext.next();
        let event = json!({ "e": "runtime.onMessage", "args": [msg, sender], "reply": id });
        let mut outstanding = targets.len();
        let mut all_targets = targets.clone();
        if to_bg {
            outstanding += 1;
            all_targets.push(format!("bg:{ext}"));
        }
        self.ext.replies.insert(id, PendingReply { sender: Some(load), outstanding, deadline: Instant::now() + REPLY_TIMEOUT, targets: all_targets });
        for t in targets {
            self.ext_push(&t, event.clone());
        }
        if to_bg {
            self.ext_queue_bg_event(ext, event);
            // The background answers through its token once it registered; map it.
            if let Some(t) = self.ext.backgrounds.get(ext).and_then(|b| b.token.clone()) {
                if let Some(r) = self.ext.replies.get_mut(&id) {
                    r.targets.push(t);
                }
            }
        }
    }

    fn ext_reply(&mut self, id: u64, from: &str, has: bool, value: Value) {
        let Some(r) = self.ext.replies.get_mut(&id) else { return };
        let from_ext = self.ext.contexts.get(from).map(|c| c.ext.clone());
        // Only a recipient may answer: a token that was targeted, or the extension's background.
        let known = r.targets.iter().any(|t| t == from || from_ext.as_ref().is_some_and(|e| t == &format!("bg:{e}")));
        if !known {
            return;
        }
        if has {
            let r = self.ext.replies.remove(&id).unwrap();
            if let Some(load) = r.sender {
                ok(load, value);
            }
            return;
        }
        r.outstanding = r.outstanding.saturating_sub(1);
        r.targets.retain(|t| t != from);
        if r.outstanding == 0 {
            let r = self.ext.replies.remove(&id).unwrap();
            if let Some(load) = r.sender {
                ok(load, Value::Null);
            }
        }
    }

    fn ext_storage(&mut self, ext: &str, method: &str, args: &[Value]) -> Result<Value, String> {
        let area = Area::parse(arg(args, 0).as_str().unwrap_or("")).ok_or("unknown storage area")?;
        let unlimited = self.ext.registry.as_ref().and_then(|r| r.get(ext)).is_some_and(|e| e.has_api(ApiPermission::UnlimitedStorage));
        let profile = &self.profile;
        let reg = self.ext.registry.as_mut().ok_or("extensions are off")?;
        let changes = match method {
            "storage.get" => return reg.storage.get(profile, ext, area, arg(args, 1)),
            "storage.getBytesInUse" => return Ok(json!(reg.storage.bytes_in_use(profile, ext, area, arg(args, 1)))),
            "storage.set" => reg.storage.set(profile, ext, area, arg(args, 1), unlimited)?,
            "storage.remove" => reg.storage.remove(profile, ext, area, arg(args, 1))?,
            "storage.clear" => reg.storage.clear(profile, ext, area)?,
            _ => return Err(format!("chrome.{method} is not supported")),
        };
        if !changes.is_empty() {
            let changes = Value::Object(changes);
            self.ext_emit_storage(ext, area, changes);
        }
        Ok(Value::Null)
    }

    fn ext_emit_storage(&mut self, ext: &str, area: Area, changes: Value) {
        let all = format!("storage.{}.onChanged", area.name());
        let targets: Vec<(String, bool, bool)> = self
            .ext
            .contexts
            .iter()
            .filter(|(_, c)| c.ext == ext)
            .map(|(t, c)| (t.clone(), c.listens.contains("storage.onChanged"), c.listens.contains(&all)))
            .collect();
        for (t, generic, specific) in targets {
            if generic {
                self.ext_push(&t, json!({ "e": "storage.onChanged", "args": [changes, area.name()] }));
            }
            if specific {
                self.ext_push(&t, json!({ "e": all, "args": [changes] }));
            }
        }
    }

    // ----- tabs -----------------------------------------------------------------------------

    /// A `tabs.Tab` as this extension may see it: `url`, `title` and `favIconUrl` only with the
    /// `tabs` permission or host access to the tab's page.
    pub fn ext_tab_json(&self, ext: &str, tab_id: u64) -> Option<Value> {
        let (s, i, t) = self.find_tab(tab_id)?;
        let reg = self.ext.registry.as_ref()?;
        let e = reg.get(ext)?;
        let url = Url::parse(&t.url).ok();
        let visible = e.has_api(ApiPermission::Tabs) || url.as_ref().is_some_and(|u| reg.can_access(ext, Some(tab_id), u));
        let active = s == self.active_space && self.spaces[s].active == i;
        let mut v = json!({
            "id": t.id, "index": i, "windowId": WINDOW_ID, "active": active, "highlighted": active, "selected": active,
            "pinned": false, "incognito": self.private, "status": if t.is_loading() { "loading" } else { "complete" },
            "discarded": t.webview.is_none() && !t.is_start_page(), "autoDiscardable": true, "audible": false,
            "mutedInfo": { "muted": false }, "groupId": -1, "frozen": false,
            "width": self.content_size.width, "height": self.content_size.height,
        });
        if visible {
            let url = if t.is_start_page() { "about:newtab".to_owned() } else { t.url.clone() };
            v["url"] = json!(url);
            v["pendingUrl"] = json!(url);
            v["title"] = json!(t.display_title());
        }
        Some(v)
    }

    fn all_tab_ids(&self) -> Vec<u64> {
        self.spaces.iter().flat_map(|w| w.tabs.iter().map(|t| t.id)).collect()
    }

    /// Resolve `tabId` (null = the active tab, or the calling page's own tab).
    fn ext_target_tab(&self, token: &str, v: &Value) -> Result<u64, String> {
        match v.as_u64() {
            Some(id) if self.find_tab(id).is_some() => Ok(id),
            Some(id) => Err(format!("No tab with id: {id}.")),
            None => self.ext.contexts.get(token).and_then(|c| c.tab).or(self.active_tab_id()).ok_or_else(|| "No active tab".into()),
        }
    }

    fn ext_open_tab(&mut self, ext: &str, url: Url, active: bool) -> u64 {
        if url.scheme() == tern_extensions::SCHEME {
            // Opened by the extension itself: this tab may host its pages.
            let index = self.open_tab(None, false);
            let id = self.space().tabs[index].id;
            if let Some(tab) = self.space_mut().tabs.get_mut(index) {
                tab.url = url.to_string();
            }
            if active {
                self.activate(self.active_space, index);
            } else {
                // Background tabs need a WebView to load in.
                let (s, i) = (self.active_space, self.space().active);
                self.activate(self.active_space, index);
                self.activate(s, i);
            }
            if let Some(w) = self.find_tab(id).and_then(|(_, _, t)| t.webview.clone()) {
                self.ext.served.write().unwrap_or_else(|e| e.into_inner()).webviews.insert(w.id(), ext.to_owned());
                w.load(url);
            }
            return id;
        }
        let index = self.open_tab(Some(url), active);
        self.space().tabs[index].id
    }

    fn ext_resolve_url(&self, ext: &str, raw: &str) -> Result<Url, String> {
        let base = Url::parse(&format!("chrome-extension://{ext}/")).unwrap();
        let url = base.join(raw).map_err(|_| format!("Invalid url: {raw}"))?;
        match url.scheme() {
            "http" | "https" | "file" | "data" | "about" => Ok(url),
            "chrome-extension" if url.host_str() == Some(ext) => Ok(url),
            _ => Err(format!("Cannot navigate to {raw}")),
        }
    }

    fn ext_tabs(&mut self, token: &str, ext: &str, method: &str, args: &[Value], load: WebResourceLoad) {
        let r: Result<Value, String> = (|| match method {
            "tabs.query" => {
                let q = arg(args, 0);
                let reg = self.ext.registry.as_ref().unwrap();
                let url_patterns = match &q["url"] {
                    Value::String(s) => Some(PatternSet::parse([s.as_str()]).map_err(|e| e.to_string())?),
                    Value::Array(a) => Some(PatternSet::parse(a.iter().filter_map(Value::as_str)).map_err(|e| e.to_string())?),
                    _ => None,
                };
                let title = q["title"].as_str().map(tern_extensions::pattern::Glob::with_question);
                let mut out = Vec::new();
                for id in self.all_tab_ids() {
                    let Some(t) = self.ext_tab_json(ext, id) else { continue };
                    let matches = |key: &str| q.get(key).is_none_or(|v| v.is_null() || t.get(key).is_some_and(|tv| tv == v));
                    let current = q["currentWindow"].as_bool().or(q["lastFocusedWindow"].as_bool());
                    if !matches("active") || !matches("status") || !matches("index") || !matches("pinned") || !matches("discarded") || !matches("audible") {
                        continue;
                    }
                    if current == Some(false) || q["windowId"].as_i64().is_some_and(|w| w != WINDOW_ID && w != -2) {
                        continue;
                    }
                    if let Some(p) = &url_patterns {
                        // Needs visibility of the URL, like Chrome.
                        if !t["url"].as_str().and_then(|u| Url::parse(u).ok()).is_some_and(|u| p.matches(&u)) {
                            continue;
                        }
                    }
                    if let Some(g) = &title {
                        if !t["title"].as_str().is_some_and(|s| g.matches(s)) {
                            continue;
                        }
                    }
                    out.push(t);
                }
                let _ = reg;
                Ok(Value::Array(out))
            },
            "tabs.get" => {
                let id = arg(args, 0).as_u64().ok_or("tabs.get needs a tab id")?;
                self.ext_tab_json(ext, id).ok_or_else(|| format!("No tab with id: {id}."))
            },
            "tabs.getCurrent" => Ok(self.ext.contexts.get(token).and_then(|c| c.tab).and_then(|t| self.ext_tab_json(ext, t)).unwrap_or(Value::Null)),
            "tabs.create" => {
                let p = arg(args, 0);
                let url = match p["url"].as_str() {
                    Some(u) => Some(self.ext_resolve_url(ext, u)?),
                    None => None,
                };
                let active = p["active"].as_bool().or(p["selected"].as_bool()).unwrap_or(true);
                let id = match url {
                    Some(u) => self.ext_open_tab(ext, u, active),
                    None => {
                        let index = self.open_tab(None, active);
                        self.space().tabs[index].id
                    },
                };
                Ok(self.ext_tab_json(ext, id).unwrap_or(Value::Null))
            },
            "tabs.update" => {
                let id = self.ext_target_tab(token, arg(args, 0))?;
                let p = arg(args, 1);
                if let Some(u) = p["url"].as_str() {
                    let url = self.ext_resolve_url(ext, u)?;
                    let (s, i, _) = self.find_tab(id).unwrap();
                    let w = self.spaces[s].tabs[i].webview.clone();
                    if url.scheme() == tern_extensions::SCHEME {
                        if let Some(w) = &w {
                            self.ext.served.write().unwrap_or_else(|e| e.into_inner()).webviews.insert(w.id(), ext.to_owned());
                        }
                    }
                    match w {
                        Some(w) => w.load(url),
                        None => self.spaces[s].tabs[i].url = url.to_string(),
                    }
                }
                if p["active"].as_bool() == Some(true) || p["highlighted"].as_bool() == Some(true) {
                    let (s, i, _) = self.find_tab(id).unwrap();
                    self.activate(s, i);
                }
                Ok(self.ext_tab_json(ext, id).unwrap_or(Value::Null))
            },
            "tabs.remove" => {
                let ids: Vec<u64> = match arg(args, 0) {
                    Value::Array(a) => a.iter().filter_map(Value::as_u64).collect(),
                    v => v.as_u64().into_iter().collect(),
                };
                for id in ids {
                    let Some((s, i, _)) = self.find_tab(id) else { return Err(format!("No tab with id: {id}.")) };
                    let prev = self.active_space;
                    self.active_space = s;
                    self.close_tab(i);
                    if prev < self.spaces.len() && prev != s {
                        self.switch_workspace(prev);
                    }
                }
                Ok(Value::Null)
            },
            "tabs.reload" | "tabs.goBack" | "tabs.goForward" => {
                let id = self.ext_target_tab(token, arg(args, 0))?;
                let w = self.find_tab(id).and_then(|(_, _, t)| t.webview.clone()).ok_or("tab is not loaded")?;
                match method {
                    "tabs.reload" => w.reload(),
                    "tabs.goBack" => drop(w.go_back(1)),
                    _ => drop(w.go_forward(1)),
                }
                Ok(Value::Null)
            },
            _ => Err(format!("chrome.{method} is not supported in Tern")),
        })();
        if method == "tabs.sendMessage" {
            return self.ext_tabs_send(token, ext, args, load);
        }
        match r {
            Ok(v) => ok(load, v),
            Err(e) => fail(load, e),
        }
    }

    fn ext_tabs_send(&mut self, token: &str, ext: &str, args: &[Value], load: WebResourceLoad) {
        let Some(tab) = arg(args, 0).as_u64() else { return fail(load, "tabs.sendMessage needs a tab id") };
        let frame = arg(args, 2)["frameId"].as_i64();
        let targets: Vec<String> = self
            .ext
            .contexts
            .iter()
            .filter(|(_, c)| c.ext == ext && c.kind == Kind::Content && c.tab == Some(tab) && frame.is_none_or(|f| f == c.frame_id) && c.listens.contains("runtime.onMessage"))
            .map(|(t, _)| t.clone())
            .collect();
        let sender = self.ext_sender(token);
        self.ext_send(ext, arg(args, 1).clone(), sender, targets, false, load);
    }

    // ----- scripting ------------------------------------------------------------------------

    fn ext_scripting(&mut self, _token: &str, ext: &str, method: &str, args: &[Value], load: WebResourceLoad) {
        if method == "scripting.result" {
            // From injected code (a content-script context of this extension).
            let id = arg(args, 0).as_u64().unwrap_or(0);
            if let Some(run) = self.ext.runs.remove(&id) {
                if run.ext != ext {
                    self.ext.runs.insert(id, run);
                    return fail(load, "not yours");
                }
                if arg(args, 1).as_bool() == Some(true) {
                    ok(run.load, json!([{ "frameId": 0, "documentId": "0", "result": arg(args, 2) }]));
                } else {
                    fail(run.load, arg(args, 2).as_str().unwrap_or("script error").to_owned());
                }
            }
            return ok(load, Value::Null);
        }
        let inj = arg(args, 0).clone();
        let target = &inj["target"];
        let Some(tab) = target["tabId"].as_u64() else { return fail(load, "target.tabId is required") };
        let Some((_, _, t)) = self.find_tab(tab) else { return fail(load, format!("No tab with id: {tab}.")) };
        let (url, webview) = (t.url.clone(), t.webview.clone());
        let Some(webview) = webview else { return fail(load, "The tab is not loaded.") };
        let Ok(parsed) = Url::parse(&url) else { return fail(load, "Cannot access this page.") };
        if !self.ext.registry.as_ref().unwrap().can_access(ext, Some(tab), &parsed) {
            return fail(load, format!("Cannot access contents of url \"{url}\". Extension manifest must request permission to access this host."));
        }
        if target["allFrames"].as_bool() == Some(true) || target["frameIds"].as_array().is_some_and(|f| f.iter().any(|v| v.as_i64() != Some(0))) {
            return fail(load, "Tern can only inject into the top frame (allFrames/frameIds are not supported)");
        }
        if target["documentIds"].is_array() {
            return fail(load, "target.documentIds is not supported");
        }
        let files: Vec<String> = inj["files"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default();
        let read = |f: &str| self.ext.registry.as_ref().and_then(|r| r.get(ext)).and_then(|e| e.read_text(f));
        match method {
            "scripting.executeScript" => {
                let body = if let Some(func) = inj["func"].as_str() {
                    let a = inj["args"].as_array().cloned().unwrap_or_default();
                    format!("({func}).apply(null, {})", shim::js_value(&Value::Array(a)))
                } else if !files.is_empty() {
                    let mut code = String::new();
                    for f in &files {
                        match read(f) {
                            Some(c) => code.push_str(&format!("(function () {{\n{c}\n}})();\n")),
                            None => return fail(load, format!("Could not load file: '{f}'.")),
                        }
                    }
                    format!("(function () {{ {code} return null; }})()")
                } else {
                    return fail(load, "func or files is required");
                };
                if inj["world"].as_str() == Some("MAIN") {
                    self.ext.note("scripting world MAIN requested; Tern has a single world");
                }
                let mut ctx = self.ext_context_data(ext);
                let token = self.ext_new_context(ext, Kind::Content, webview.id(), Some(tab), 0, &url);
                ctx["token"] = json!(token);
                ctx["kind"] = json!("content");
                ctx["frameId"] = json!(0);
                let rid = self.ext.next();
                self.ext.runs.insert(rid, ScriptRun { load, ext: ext.to_owned(), deadline: Instant::now() + REPLY_TIMEOUT });
                let notices = self.ext.notices.clone();
                let window = self.window.clone();
                webview.evaluate_javascript(shim::injected_script(&ctx, rid, &body), move |r| {
                    if let Err(e) = r {
                        notices.borrow_mut().push(Notice::ScriptFailed(rid, format!("{e:?}")));
                        window.request_redraw();
                    }
                });
            },
            "scripting.insertCSS" | "scripting.removeCSS" => {
                let mut css = inj["css"].as_str().unwrap_or("").to_owned();
                for f in &files {
                    match read(f) {
                        Some(c) => css.push_str(&c),
                        None => return fail(load, format!("Could not load file: '{f}'.")),
                    }
                }
                let key = id::id_from_bytes(format!("{ext}{css}").as_bytes());
                let script = if method == "scripting.insertCSS" {
                    format!(
                        "(function(){{var s=document.createElement('style');s.setAttribute('data-tern-css',{k});s.textContent={c};(document.head||document.documentElement).appendChild(s);}})()",
                        k = shim::js_string(&key),
                        c = shim::js_string(&css)
                    )
                } else {
                    format!("(function(){{var l=document.querySelectorAll('style[data-tern-css=\"{key}\"]');if(l.length)l[l.length-1].remove();}})()")
                };
                webview.evaluate_javascript(script, |_| {});
                ok(load, Value::Null);
            },
            _ => fail(load, format!("chrome.{method} is not supported in Tern")),
        }
    }

    // ----- declarativeNetRequest -----------------------------------------------------------

    fn ext_dnr(&mut self, ext: &str, method: &str, args: &[Value]) -> Result<Value, String> {
        let profile = &self.profile;
        let reg = self.ext.registry.as_mut().ok_or("extensions are off")?;
        let e = reg.get_mut(ext).ok_or("unknown extension")?;
        let opts = arg(args, 0);
        let ids = |k: &str| -> Vec<i64> { opts[k].as_array().map(|a| a.iter().filter_map(Value::as_i64).collect()).unwrap_or_default() };
        let rules = |list: &[dnr::Rule], filter: Vec<i64>| -> Value {
            Value::Array(list.iter().filter(|r| filter.is_empty() || filter.contains(&r.id)).map(|r| r.source.clone()).collect())
        };
        let out = match method {
            "dnr.updateDynamicRules" => {
                let add = opts["addRules"].as_array().cloned().unwrap_or_default();
                dnr::RuleSet::update(&mut e.rules.dynamic, &ids("removeRuleIds"), &add, dnr::MAX_DYNAMIC_RULES)?;
                reg.dnr_save_dynamic(ext, profile);
                Value::Null
            },
            "dnr.updateSessionRules" => {
                let add = opts["addRules"].as_array().cloned().unwrap_or_default();
                dnr::RuleSet::update(&mut e.rules.session, &ids("removeRuleIds"), &add, dnr::MAX_SESSION_RULES)?;
                Value::Null
            },
            "dnr.getDynamicRules" => rules(&e.rules.dynamic, ids("ruleIds")),
            "dnr.getSessionRules" => rules(&e.rules.session, ids("ruleIds")),
            "dnr.updateEnabledRulesets" => {
                let list = |k: &str| -> Vec<String> { opts[k].as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default() };
                let (enable, disable) = (list("enableRulesetIds"), list("disableRulesetIds"));
                for id in enable.iter().chain(&disable) {
                    if !e.rules.static_sets.iter().any(|(s, _, _)| s == id) {
                        return Err(format!("Invalid ruleset id: {id}."));
                    }
                }
                for (id, on, _) in e.rules.static_sets.iter_mut() {
                    if disable.contains(id) {
                        *on = false;
                    }
                    if enable.contains(id) {
                        *on = true;
                    }
                }
                reg.dnr_save_dynamic(ext, profile);
                Value::Null
            },
            "dnr.getEnabledRulesets" => Value::Array(e.rules.static_sets.iter().filter(|(_, on, _)| *on).map(|(id, _, _)| json!(id)).collect()),
            "dnr.isRegexSupported" => {
                let ok = regex::RegexBuilder::new(opts["regex"].as_str().unwrap_or("")).size_limit(2 << 20).build().is_ok();
                if ok { json!({ "isSupported": true }) } else { json!({ "isSupported": false, "reason": "syntaxError" }) }
            },
            "dnr.getAvailableStaticRuleCount" => json!(dnr::MAX_STATIC_RULES.saturating_sub(e.rules.rule_count())),
            _ => return Err(format!("chrome.{method} is not supported in Tern")),
        };
        Ok(out)
    }

    // ----- action ---------------------------------------------------------------------------

    fn ext_action(&mut self, ext: &str, method: &str, args: &[Value]) -> Result<Value, String> {
        let d = arg(args, 0).clone();
        let tab = d["tabId"].as_u64();
        let popup_default = self.ext.registry.as_ref().and_then(|r| r.get(ext)).and_then(|e| e.manifest.action.as_ref()).is_some();
        if !popup_default && method != "action.openPopup" {
            return Err("This extension has no action (add \"action\" to the manifest)".into());
        }
        if method == "action.openPopup" {
            self.ext_open_popup(ext);
            return Ok(Value::Null);
        }
        let state = self.ext.actions.entry(ext.to_owned()).or_default();
        let out = match method {
            "action.setBadgeText" => {
                let text: String = d["text"].as_str().unwrap_or("").chars().take(4).collect();
                match tab {
                    Some(t) => {
                        state.badge_tab.insert(t, text);
                    },
                    None => state.badge_text = text,
                }
                Value::Null
            },
            "action.getBadgeText" => json!(state.badge_for(tab)),
            "action.setBadgeBackgroundColor" => {
                state.badge_color = parse_color(&d["color"]).ok_or("invalid color")?;
                Value::Null
            },
            "action.getBadgeBackgroundColor" => json!(state.badge_color),
            "action.setTitle" => {
                state.title = d["title"].as_str().map(str::to_owned);
                Value::Null
            },
            "action.getTitle" => json!(state.title.clone().unwrap_or_default()),
            "action.setPopup" => {
                let p = d["popup"].as_str().unwrap_or("").trim_start_matches('/').to_owned();
                if !p.is_empty() {
                    tern_extensions::manifest::check_path(&p, "popup").map_err(|e| e.0)?;
                }
                state.popup = Some(p).filter(|p| !p.is_empty());
                Value::Null
            },
            "action.getPopup" => json!(state.popup.as_ref().map(|p| format!("chrome-extension://{ext}/{p}")).unwrap_or_default()),
            "action.setIcon" => {
                let path = match &d["path"] {
                    Value::String(s) => Some(s.clone()),
                    Value::Object(m) => m.iter().max_by_key(|(k, _)| k.parse::<u32>().unwrap_or(0)).and_then(|(_, v)| v.as_str().map(str::to_owned)),
                    _ => None,
                };
                state.icon = path.map(|p| p.trim_start_matches('/').to_owned());
                Value::Null
            },
            "action.enable" | "action.disable" => {
                let on = method == "action.enable";
                match d.as_u64().or(tab) {
                    Some(t) => {
                        if on {
                            state.disabled_tabs.remove(&t);
                        } else {
                            state.disabled_tabs.insert(t);
                        }
                    },
                    None => state.disabled = !on,
                }
                Value::Null
            },
            "action.isEnabled" => json!(state.enabled_for(d.as_u64().or(tab))),
            _ => return Err(format!("chrome.{method} is not supported in Tern")),
        };
        self.window.request_redraw();
        Ok(out)
    }

    /// The toolbar button was clicked: grant activeTab, then open the popup or fire onClicked.
    pub fn ext_action_clicked(&mut self, ext: &str) {
        let tab = self.active_tab().map(|t| (t.id, t.url.clone()));
        if let Some((id, url)) = &tab {
            if let (Ok(u), Some(r)) = (Url::parse(url), self.ext.registry.as_mut()) {
                r.grant_active_tab(ext, *id, &u);
            }
        }
        let state = self.ext.actions.get(ext).cloned().unwrap_or_default();
        if !state.enabled_for(tab.as_ref().map(|t| t.0)) {
            return;
        }
        if state.popup.is_some() {
            self.ext_open_popup(ext);
        } else {
            let tab_json = tab.and_then(|(id, _)| self.ext_tab_json(ext, id)).unwrap_or(Value::Null);
            self.ext.wake_events.entry(ext.to_owned()).or_default().insert("action.onClicked".into());
            self.ext_emit(ext, "action.onClicked", json!([tab_json]), None);
        }
    }

    pub fn ext_open_popup(&mut self, ext: &str) {
        self.ext_close_popup();
        let Some(page) = self.ext.actions.get(ext).and_then(|a| a.popup.clone()) else { return };
        let Ok(url) = Url::parse(&format!("chrome-extension://{ext}/{page}")) else { return };
        let (w, h) = (360.0f32, 240.0f32);
        let phys = dpi::PhysicalSize::new((w * self.scale) as u32, (h * self.scale) as u32);
        let ctx = Rc::new(self.window_ctx.offscreen_context(phys));
        let mut builder = WebViewBuilder::new(&self.servo, ctx.clone()).url(url).hidpi_scale_factor(Scale::new(self.scale)).delegate(self.delegate());
        if let Some(ucm) = self.ext.ucm() {
            builder = builder.user_content_manager(ucm);
        }
        let webview = builder.build();
        self.ext.served.write().unwrap_or_else(|e| e.into_inner()).webviews.insert(webview.id(), ext.to_owned());
        webview.resize(phys);
        webview.show();
        webview.set_focused(true);
        eprintln!("tern-ext: popup opened for {ext}");
        self.ext.popup = Some(Popup { ext: ext.to_owned(), webview, ctx, size: (w, h), opened: Instant::now() });
        self.window.request_redraw();
    }

    pub fn ext_open_options(&mut self, ext: &str, url: Url) {
        self.ext_open_tab(ext, url, true);
    }

    pub fn ext_close_popup(&mut self) {
        if let Some(p) = self.ext.popup.take() {
            self.ext.served.write().unwrap_or_else(|e| e.into_inner()).webviews.remove(&p.webview.id());
            let stale: Vec<String> = self.ext.contexts.iter().filter(|(_, c)| c.webview == p.webview.id()).map(|(t, _)| t.clone()).collect();
            for t in stale {
                self.ext_drop_context(&t);
            }
            self.ext.popup_rect = None;
            if let Some(w) = self.active_webview() {
                w.set_focused(true);
            }
        }
    }

    /// Paint the popup's WebView into its own offscreen buffer.
    pub fn ext_paint_popup(&self) {
        if let Some(p) = &self.ext.popup {
            if p.ctx.make_current().is_ok() {
                p.webview.paint();
                p.ctx.present();
            }
        }
    }

    // ----- context menus --------------------------------------------------------------------

    fn ext_menus(&mut self, ext: &str, method: &str, args: &[Value]) -> Result<Value, String> {
        match method {
            "contextMenus.create" => {
                let p = arg(args, 0);
                let id = match &p["id"] {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => return Err("contextMenus.create needs an id".into()),
                };
                if self.ext.menus.iter().any(|m| m.ext == ext && m.id == id) {
                    return Err(format!("Cannot create item with duplicate id {id}"));
                }
                let kind = p["type"].as_str().unwrap_or("normal").to_owned();
                if kind != "separator" && p["title"].as_str().is_none() {
                    return Err("contextMenus.create needs a title".into());
                }
                let parent = p["parentId"].as_str().map(str::to_owned).or(p["parentId"].as_i64().map(|n| n.to_string()));
                if let Some(pid) = &parent {
                    if !self.ext.menus.iter().any(|m| m.ext == ext && &m.id == pid) {
                        return Err(format!("Cannot find menu item with id {pid}"));
                    }
                }
                let patterns = |k: &str| -> Result<PatternSet, String> {
                    PatternSet::parse(p[k].as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>()).unwrap_or_default()).map_err(|e| e.to_string())
                };
                let item = MenuItem {
                    ext: ext.to_owned(),
                    id,
                    title: p["title"].as_str().unwrap_or("").to_owned(),
                    contexts: p["contexts"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_else(|| vec!["page".into()]),
                    parent,
                    kind,
                    enabled: p["enabled"].as_bool().unwrap_or(true),
                    visible: p["visible"].as_bool().unwrap_or(true),
                    checked: p["checked"].as_bool().unwrap_or(false),
                    document_patterns: patterns("documentUrlPatterns")?,
                    target_patterns: patterns("targetUrlPatterns")?,
                };
                self.ext.menus.push(item);
                Ok(Value::Null)
            },
            "contextMenus.update" => {
                let id = arg(args, 0).as_str().map(str::to_owned).or(arg(args, 0).as_i64().map(|n| n.to_string())).unwrap_or_default();
                let p = arg(args, 1);
                let m = self.ext.menus.iter_mut().find(|m| m.ext == ext && m.id == id).ok_or_else(|| format!("Cannot find menu item with id {id}"))?;
                if let Some(t) = p["title"].as_str() {
                    m.title = t.to_owned();
                }
                if let Some(v) = p["enabled"].as_bool() {
                    m.enabled = v;
                }
                if let Some(v) = p["visible"].as_bool() {
                    m.visible = v;
                }
                if let Some(v) = p["checked"].as_bool() {
                    m.checked = v;
                }
                if let Some(c) = p["contexts"].as_array() {
                    m.contexts = c.iter().filter_map(Value::as_str).map(str::to_owned).collect();
                }
                Ok(Value::Null)
            },
            "contextMenus.remove" => {
                let id = arg(args, 0).as_str().map(str::to_owned).or(arg(args, 0).as_i64().map(|n| n.to_string())).unwrap_or_default();
                let before = self.ext.menus.len();
                self.ext.menus.retain(|m| !(m.ext == ext && (m.id == id || m.parent.as_deref() == Some(id.as_str()))));
                if before == self.ext.menus.len() {
                    return Err(format!("Cannot find menu item with id {id}"));
                }
                Ok(Value::Null)
            },
            "contextMenus.removeAll" => {
                self.ext.menus.retain(|m| m.ext != ext);
                Ok(Value::Null)
            },
            _ => Err(format!("chrome.{method} is not supported in Tern")),
        }
    }

    /// Menu items to show for a target (top-level and children flattened, in order).
    pub fn ext_menu_items(&self, target: &MenuTarget) -> Vec<(String, MenuItem)> {
        let page = Url::parse(&target.page_url).ok();
        let mut out = Vec::new();
        for m in &self.ext.menus {
            if !m.visible || !self.ext.registry.as_ref().is_some_and(|r| r.get(&m.ext).is_some_and(|e| e.enabled)) {
                continue;
            }
            let fits = m.contexts.iter().any(|c| match c.as_str() {
                "all" => true,
                "page" => target.link_url.is_none() && target.image_url.is_none() && !target.editable && !target.selection,
                "link" => target.link_url.is_some(),
                "image" => target.image_url.is_some(),
                "editable" => target.editable,
                "selection" => target.selection,
                "frame" => false,
                _ => false,
            });
            if !fits {
                continue;
            }
            if !m.document_patterns.is_empty() && !page.as_ref().is_some_and(|u| m.document_patterns.matches(u)) {
                continue;
            }
            if !m.target_patterns.is_empty() {
                let t = target.link_url.as_ref().or(target.image_url.as_ref()).and_then(|u| Url::parse(u).ok());
                if !t.is_some_and(|u| m.target_patterns.matches(&u)) {
                    continue;
                }
            }
            let name = self.ext.registry.as_ref().and_then(|r| r.get(&m.ext)).map(|e| e.name().to_owned()).unwrap_or_default();
            out.push((name, m.clone()));
        }
        out
    }

    pub fn ext_menu_clicked(&mut self, ext: &str, item: &str, target: &MenuTarget) {
        let Some(m) = self.ext.menus.iter().find(|m| m.ext == ext && m.id == item).cloned() else { return };
        let tab = self.active_tab().map(|t| t.id);
        if let (Some(id), Ok(u)) = (tab, Url::parse(&target.page_url)) {
            if let Some(r) = self.ext.registry.as_mut() {
                r.grant_active_tab(ext, id, &u);
            }
        }
        let mut info = json!({ "menuItemId": m.id, "editable": target.editable, "pageUrl": target.page_url });
        if let Some(p) = &m.parent {
            info["parentMenuItemId"] = json!(p);
        }
        if let Some(l) = &target.link_url {
            info["linkUrl"] = json!(l);
        }
        if let Some(i) = &target.image_url {
            info["srcUrl"] = json!(i);
            info["mediaType"] = json!("image");
        }
        if m.kind == "checkbox" {
            info["wasChecked"] = json!(m.checked);
            info["checked"] = json!(!m.checked);
            if let Some(mm) = self.ext.menus.iter_mut().find(|x| x.ext == ext && x.id == item) {
                mm.checked = !mm.checked;
            }
        }
        let tab_json = tab.and_then(|t| self.ext_tab_json(ext, t)).unwrap_or(Value::Null);
        self.ext.wake_events.entry(ext.to_owned()).or_default().insert("contextMenus.onClicked".into());
        self.ext_emit(ext, "contextMenus.onClicked", json!([info, tab_json]), None);
    }

    // ----- alarms ---------------------------------------------------------------------------

    fn ext_alarms(&mut self, ext: &str, method: &str, args: &[Value]) -> Result<Value, String> {
        let unpacked = self.ext.registry.as_ref().and_then(|r| r.get(ext)).is_some_and(|e| e.source == tern_extensions::Source::Unpacked);
        let alarm_json = |a: &Alarm| {
            let mut v = json!({ "name": a.name, "scheduledTime": a.at });
            if let Some(p) = a.period {
                v["periodInMinutes"] = json!(p);
            }
            v
        };
        match method {
            "alarms.create" => {
                let name = arg(args, 0).as_str().unwrap_or("").to_owned();
                let info = arg(args, 1);
                // Chrome's minimum is 30 s; unpacked (developer) extensions may go lower.
                let min = if unpacked { 0.0 } else { 0.5 };
                let delay = info["delayInMinutes"].as_f64().map(|d| d.max(min));
                let period = info["periodInMinutes"].as_f64().map(|p| p.max(min));
                let at = match (info["when"].as_f64(), delay, period) {
                    (Some(w), _, _) => w,
                    (None, Some(d), _) => now_ms() + d * 60_000.0,
                    (None, None, Some(p)) => now_ms() + p * 60_000.0,
                    _ => return Err("alarms.create needs when, delayInMinutes or periodInMinutes".into()),
                };
                self.ext.alarms.retain(|a| !(a.ext == ext && a.name == name));
                self.ext.alarms.push(Alarm { ext: ext.to_owned(), name, at, period });
                self.ext.wake_events.entry(ext.to_owned()).or_default().insert("alarms.onAlarm".into());
                Ok(Value::Null)
            },
            "alarms.get" => {
                let name = arg(args, 0).as_str().unwrap_or("");
                Ok(self.ext.alarms.iter().find(|a| a.ext == ext && a.name == name).map(alarm_json).unwrap_or(Value::Null))
            },
            "alarms.getAll" => Ok(Value::Array(self.ext.alarms.iter().filter(|a| a.ext == ext).map(alarm_json).collect())),
            "alarms.clear" => {
                let name = arg(args, 0).as_str().unwrap_or("");
                let before = self.ext.alarms.len();
                self.ext.alarms.retain(|a| !(a.ext == ext && a.name == name));
                Ok(json!(before != self.ext.alarms.len()))
            },
            "alarms.clearAll" => {
                let before = self.ext.alarms.len();
                self.ext.alarms.retain(|a| a.ext != ext);
                Ok(json!(before != self.ext.alarms.len()))
            },
            _ => Err(format!("chrome.{method} is not supported in Tern")),
        }
    }

    // ----- permissions ----------------------------------------------------------------------

    fn ext_permissions(&mut self, ext: &str, method: &str, args: &[Value], load: WebResourceLoad) {
        let Some(e) = self.ext.registry.as_ref().and_then(|r| r.get(ext)) else { return fail(load, "unknown extension") };
        let req = arg(args, 0);
        let apis: Vec<String> = req["permissions"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default();
        let origins: Vec<String> = req["origins"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default();
        let parsed_origins: Result<Vec<MatchPattern>, _> = origins.iter().map(|o| MatchPattern::parse(o)).collect();
        let Ok(parsed_origins) = parsed_origins else { return fail(load, "Invalid origin pattern") };
        let granted_hosts = e.granted_hosts();
        let has_all = apis.iter().all(|a| e.granted.apis.contains(a)) && parsed_origins.iter().all(|o| granted_hosts.iter().any(|g| g.covers(o)));
        match method {
            "permissions.getAll" => ok(load, json!({ "permissions": e.granted.apis, "origins": e.granted.hosts })),
            "permissions.contains" => ok(load, json!(has_all)),
            "permissions.request" => {
                if has_all {
                    return ok(load, json!(true));
                }
                let mut want_apis = Vec::new();
                for a in &apis {
                    let Some(p) = permissions::parse_api(a) else { return fail(load, format!("Unknown permission '{a}'")) };
                    let declared = e.manifest.optional_permissions.contains(&p) || e.manifest.permissions.contains(&p);
                    if !declared {
                        return fail(load, format!("Only permissions specified in the manifest may be requested ('{a}')."));
                    }
                    if !e.granted.has_api(p) {
                        want_apis.push(p);
                    }
                }
                let declared_hosts: Vec<MatchPattern> = e.manifest.optional_host_permissions.iter().chain(e.manifest.requested_hosts().iter()).cloned().collect();
                for o in &parsed_origins {
                    if !declared_hosts.iter().any(|d| d.covers(o)) {
                        return fail(load, format!("Only permissions specified in the manifest may be requested ('{o}')."));
                    }
                }
                if self.ext.prompt.is_some() {
                    return fail(load, "Another permission prompt is open.");
                }
                let lines = permissions::consent_lines(&want_apis, &PatternSet(parsed_origins.clone()));
                let name = e.name().to_owned();
                self.ext.prompt = Some(Prompt::Permissions { ext: ext.to_owned(), name, apis: want_apis, hosts: parsed_origins, lines, waiter: load });
                self.window.request_redraw();
            },
            "permissions.remove" => {
                let removable_api = |a: &String| permissions::parse_api(a).is_some_and(|p| e.manifest.optional_permissions.contains(&p));
                let removable_host = |o: &MatchPattern| e.manifest.optional_host_permissions.iter().any(|d| d == o);
                if !apis.iter().all(removable_api) || !parsed_origins.iter().all(removable_host) {
                    return fail(load, "You cannot remove required permissions.");
                }
                let e = self.ext.registry.as_mut().unwrap().get_mut(ext).unwrap();
                for a in &apis {
                    if let Some(p) = permissions::parse_api(a) {
                        e.granted.revoke_api(p);
                    }
                }
                for o in &origins {
                    e.granted.revoke_host(o);
                }
                self.ext.registry.as_ref().unwrap().save(ext, &self.profile);
                self.ext_emit(ext, "permissions.onRemoved", json!([{ "permissions": apis, "origins": origins }]), None);
                ok(load, json!(true));
            },
            _ => fail(load, format!("chrome.{method} is not supported in Tern")),
        }
    }

    // ----- housekeeping ---------------------------------------------------------------------

    /// After delegate events: turn tab changes into `tabs.*` events and activeTab updates.
    pub fn ext_after_events(&mut self) {
        if !self.ext.active || self.ext.registry.as_ref().is_none_or(|r| r.extensions.is_empty()) {
            return;
        }
        for n in std::mem::take(&mut *self.ext.notices.borrow_mut()) {
            match n {
                Notice::ScriptFailed(rid, e) => {
                    if let Some(run) = self.ext.runs.remove(&rid) {
                        fail(run.load, format!("Script failed: {e}"));
                    }
                },
            }
        }
        let mut current: HashMap<u64, TabSnap> = HashMap::new();
        for t in self.spaces.iter().flat_map(|w| w.tabs.iter()) {
            current.insert(t.id, TabSnap { url: t.url.clone(), title: t.title.clone(), loading: t.is_loading() });
        }
        let active = self.active_tab_id();
        let old = std::mem::take(&mut self.ext.snapshot);
        let exts: Vec<String> = self.ext.registry.as_ref().unwrap().enabled().map(|e| e.id.clone()).collect();
        let mut events: Vec<(u64, &'static str, Value)> = Vec::new();
        for (id, snap) in &current {
            match old.get(id) {
                None => events.push((*id, "tabs.onCreated", json!({}))),
                Some(prev) if prev != snap => {
                    let mut change = Map::new();
                    if prev.loading != snap.loading {
                        change.insert("status".into(), json!(if snap.loading { "loading" } else { "complete" }));
                    }
                    if prev.url != snap.url {
                        change.insert("url".into(), json!(snap.url));
                        if let (Ok(u), Some(r)) = (Url::parse(&snap.url), self.ext.registry.as_mut()) {
                            r.on_tab_navigated(*id, &u);
                        }
                    }
                    if prev.title != snap.title {
                        change.insert("title".into(), json!(snap.title));
                    }
                    events.push((*id, "tabs.onUpdated", Value::Object(change)));
                },
                _ => {},
            }
        }
        let removed: Vec<u64> = old.keys().filter(|id| !current.contains_key(id)).copied().collect();
        for id in &removed {
            if let Some(r) = self.ext.registry.as_mut() {
                r.on_tab_closed(*id);
            }
            let stale: Vec<String> = self.ext.contexts.iter().filter(|(_, c)| c.tab == Some(*id)).map(|(t, _)| t.clone()).collect();
            for t in stale {
                self.ext_drop_context(&t);
            }
        }
        let first_run = old.is_empty();
        self.ext.snapshot = current;
        let activated = active.filter(|a| self.ext.active_snapshot != Some(*a) && !first_run);
        self.ext.active_snapshot = active;
        if first_run {
            return;
        }
        for ext in exts {
            for (id, name, change) in &events {
                let Some(tab) = self.ext_tab_json(&ext, *id) else { continue };
                let args = if *name == "tabs.onCreated" {
                    json!([tab])
                } else {
                    // URL/title changes only for extensions that may see them.
                    let mut change = change.clone();
                    if tab.get("url").is_none() {
                        change.as_object_mut().map(|m| {
                            m.remove("url");
                            m.remove("title");
                        });
                    }
                    if change.as_object().is_some_and(Map::is_empty) {
                        continue;
                    }
                    json!([id, change, tab])
                };
                self.ext_emit(&ext, name, args, None);
            }
            for id in &removed {
                self.ext_emit(&ext, "tabs.onRemoved", json!([id, { "windowId": WINDOW_ID, "isWindowClosing": false }]), None);
            }
            if let Some(a) = activated {
                self.ext_emit(&ext, "tabs.onActivated", json!([{ "tabId": a, "windowId": WINDOW_ID }]), None);
            }
        }
    }

    /// Timers: alarms, long-poll timeouts, reply timeouts, idle background shutdown.
    pub fn ext_tick(&mut self) {
        if !self.ext.active {
            return;
        }
        let now = Instant::now();
        let ms = now_ms();
        let due: Vec<Alarm> = self.ext.alarms.iter().filter(|a| a.at <= ms).cloned().collect();
        for a in due {
            match a.period {
                Some(p) => {
                    if let Some(x) = self.ext.alarms.iter_mut().find(|x| x.ext == a.ext && x.name == a.name) {
                        x.at = ms + p * 60_000.0;
                    }
                },
                None => self.ext.alarms.retain(|x| !(x.ext == a.ext && x.name == a.name)),
            }
            let mut v = json!({ "name": a.name, "scheduledTime": a.at });
            if let Some(p) = a.period {
                v["periodInMinutes"] = json!(p);
            }
            self.ext_emit(&a.ext, "alarms.onAlarm", json!([v]), None);
        }
        // Answer long polls before Servo or a proxy would time them out.
        let tokens: Vec<String> = self.ext.contexts.iter().filter(|(_, c)| c.poll.as_ref().is_some_and(|(_, t)| now - *t > POLL_TIMEOUT)).map(|(t, _)| t.clone()).collect();
        for t in tokens {
            if let Some((load, _)) = self.ext.contexts.get_mut(&t).and_then(|c| c.poll.take()) {
                respond(load, 200, &json!({ "events": [] }));
            }
        }
        // Contexts that stopped polling and calling are gone (navigated iframes…).
        let stale: Vec<String> = self
            .ext
            .contexts
            .iter()
            .filter(|(_, c)| c.poll.is_none() && now - c.last_seen > STALE_CONTEXT && c.kind == Kind::Content && !c.listens.is_empty())
            .map(|(t, _)| t.clone())
            .collect();
        for t in stale {
            self.ext_drop_context(&t);
        }
        let expired: Vec<u64> = self.ext.replies.iter().filter(|(_, r)| now > r.deadline).map(|(i, _)| *i).collect();
        for i in expired {
            if let Some(r) = self.ext.replies.remove(&i) {
                if let Some(load) = r.sender {
                    fail(load, "The message port closed before a response was received.");
                }
            }
        }
        let expired: Vec<u64> = self.ext.runs.iter().filter(|(_, r)| now > r.deadline).map(|(i, _)| *i).collect();
        for i in expired {
            if let Some(r) = self.ext.runs.remove(&i) {
                fail(r.load, "The script did not finish.");
            }
        }
        // Idle background shutdown (not while it has work in flight or its popup is open).
        let idle: Vec<String> = self
            .ext
            .backgrounds
            .iter()
            .filter(|(id, b)| {
                now - b.last_activity > self.ext.idle_timeout
                    && !self.ext.replies.values().any(|r| r.targets.iter().any(|t| t == &format!("bg:{id}") || b.token.as_ref() == Some(t)))
                    && !self.ext.bg_queue.get(*id).is_some_and(|q| !q.is_empty())
                    && !b.token.as_ref().and_then(|t| self.ext.contexts.get(t)).is_some_and(|c| !c.queue.is_empty())
                    && !self.ext.popup.as_ref().is_some_and(|p| &p.ext == *id)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in idle {
            self.ext_stop_background(&id);
        }
    }

    /// When the next timer is due (so the event loop can sleep until then).
    pub fn ext_next_wake(&self) -> Option<Instant> {
        if !self.ext.active {
            return None;
        }
        let now = Instant::now();
        let ms = now_ms();
        let mut next: Option<Instant> = None;
        let mut consider = |t: Instant| next = Some(next.map_or(t, |n: Instant| n.min(t)));
        for a in &self.ext.alarms {
            consider(now + Duration::from_millis((a.at - ms).max(0.0) as u64));
        }
        for b in self.ext.backgrounds.values() {
            consider(b.last_activity + self.ext.idle_timeout + Duration::from_millis(50));
        }
        if self.ext.contexts.values().any(|c| c.poll.is_some()) || !self.ext.replies.is_empty() || !self.ext.runs.is_empty() {
            consider(now + Duration::from_secs(5));
        }
        next
    }

    pub fn ext_shutdown(&mut self) {
        self.ext_close_popup();
        let ids: Vec<String> = self.ext.backgrounds.keys().cloned().collect();
        for id in ids {
            self.ext_stop_background(&id);
        }
        let tokens: Vec<String> = self.ext.contexts.keys().cloned().collect();
        for t in tokens {
            self.ext_drop_context(&t);
        }
        if let Some(Prompt::Permissions { waiter, .. }) = self.ext.prompt.take() {
            ok(waiter, json!(false));
        }
    }

    /// JSON for test reports.
    pub fn ext_report(&self) -> Value {
        let Some(reg) = self.ext.registry.as_ref() else { return json!({ "active": false }) };
        let tab = self.active_tab_id();
        json!({
            "active": self.ext.active,
            "dnr_blocked": self.ext.dnr_blocked,
            "prompt": self.ext.prompt.as_ref().map(|p| json!({ "title": p.title(), "lines": p.lines() })),
            "popup": self.ext.popup.as_ref().map(|p| json!({ "ext": p.ext, "size": [p.size.0, p.size.1] })),
            "broken": reg.broken.iter().map(|(i, w)| json!({ "id": i, "error": w })).collect::<Vec<_>>(),
            "log": self.ext.log,
            "extensions": reg.extensions.iter().map(|e| {
                let a = self.ext.actions.get(&e.id);
                json!({
                    "id": e.id, "name": e.name(), "version": e.manifest.version, "enabled": e.enabled, "source": e.source.as_str(),
                    "granted": e.granted, "warnings": e.manifest.warnings, "errors": e.errors,
                    "background_running": self.ext.backgrounds.contains_key(&e.id),
                    "contexts": self.ext.context_count(&e.id), "content_contexts": self.ext.content_context_count(&e.id),
                    "badge": a.map(|a| a.badge_for(tab).to_owned()), "action_title": a.and_then(|a| a.title.clone()),
                    "menus": self.ext.menus.iter().filter(|m| m.ext == e.id).map(|m| json!({ "id": m.id, "title": m.title })).collect::<Vec<_>>(),
                    "alarms": self.ext.alarms.iter().filter(|x| x.ext == e.id).map(|x| x.name.clone()).collect::<Vec<_>>(),
                    "dnr_rules": e.rules.rule_count(),
                })
            }).collect::<Vec<_>>(),
        })
    }

    pub fn ext_by_name(&self, name: &str) -> Option<String> {
        let reg = self.ext.registry.as_ref()?;
        reg.extensions.iter().find(|e| e.id == name || e.name().eq_ignore_ascii_case(name)).map(|e| e.id.clone())
    }

    /// Evaluate JS in the open popup (tests).
    pub fn ext_popup_eval(&self, code: &str) {
        if let Some(p) = &self.ext.popup {
            // Printed like the `eval` automation command, so tests can read popup state.
            p.webview.evaluate_javascript(code, |r| match r {
                Ok(servo::JSValue::String(s)) => eprintln!("tern-eval: {s}"),
                Ok(other) => eprintln!("tern-eval: {other:?}"),
                Err(e) => eprintln!("tern-script: popup js error: {e:?}"),
            });
        }
    }

    pub fn ext_popup_value(&self) -> Option<&WebView> {
        self.ext.popup.as_ref().map(|p| &p.webview)
    }
}

/// `[r,g,b,a]` from a CSS colour string or an array.
fn parse_color(v: &Value) -> Option<[u8; 4]> {
    match v {
        Value::Array(a) if a.len() == 4 => {
            let c: Vec<u8> = a.iter().filter_map(|x| x.as_u64().map(|n| n.min(255) as u8)).collect();
            (c.len() == 4).then(|| [c[0], c[1], c[2], c[3]])
        },
        Value::String(s) => {
            let named = match s.to_ascii_lowercase().as_str() {
                "red" => Some([0xd9, 0x30, 0x25, 0xff]),
                "green" => Some([0x1e, 0x8e, 0x3e, 0xff]),
                "blue" => Some([0x1a, 0x73, 0xe8, 0xff]),
                "black" => Some([0, 0, 0, 0xff]),
                "white" => Some([0xff; 4]),
                "orange" => Some([0xf2, 0x8b, 0x00, 0xff]),
                "gray" | "grey" => Some([0x80, 0x80, 0x80, 0xff]),
                _ => None,
            };
            if named.is_some() {
                return named;
            }
            let h = s.trim_start_matches('#');
            let hex = |i: usize, n: usize| u8::from_str_radix(&h[i..i + n].repeat(if n == 1 { 2 } else { 1 }), 16).ok();
            match h.len() {
                3 => Some([hex(0, 1)?, hex(1, 1)?, hex(2, 1)?, 0xff]),
                6 => Some([hex(0, 2)?, hex(2, 2)?, hex(4, 2)?, 0xff]),
                8 => Some([hex(0, 2)?, hex(2, 2)?, hex(4, 2)?, hex(6, 2)?]),
                _ => None,
            }
        },
        _ => None,
    }
}
