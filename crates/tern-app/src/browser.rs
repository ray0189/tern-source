//! Browser state: workspaces, tabs, WebView lifecycle, and the Servo delegate.
//!
//! Servo invokes delegate callbacks from inside `Servo::spin_event_loop`. To keep borrow
//! rules simple, the delegate only *queues* events; [`Browser::process_events`] applies
//! them afterwards with full `&mut` access to browser state.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use euclid::Scale;
use servo::{
    AuthenticationRequest, CookieSource, CreateNewWebViewRequest, Cursor, DownloadRequest, EmbedderControl, EmbedderControlId, JSValue, LoadStatus,
    OffscreenRenderingContext, PermissionRequest, RenderingContext, Servo, Theme, WebResourceLoad,
    WebResourceResponse, WebView, WebViewBuilder, WebViewDelegate, WebViewId,
    WindowRenderingContext,
};
use tern_shield::{ResourceType, Shield, Verdict};
use tern_downloads::{Change as DownloadChange, Download, Manager as Downloads, State as DownloadState};
use tern_store::{DownloadRecord, Profile, Session, SessionTab, SessionWorkspace, Settings};
use url::Url;
use winit::window::Window;

pub const START_URL: &str = "tern://start";

/// Accent colours available to workspaces (index into the theme palette).
pub const ACCENT_COUNT: u8 = 6;

pub struct Tab {
    pub id: u64,
    pub webview: Option<WebView>,
    pub url: String,
    pub title: String,
    /// URL of the current top-level document, used as Shield context.
    pub page_url: String,
    pub load: Option<LoadStatus>,
    pub load_started: Instant,
    pub can_back: bool,
    pub can_forward: bool,
    pub blocked: u32,
    pub blocked_hosts: BTreeMap<String, u32>,
    pub favicon_dirty: bool,
    pub favicon: Option<egui::TextureHandle>,
    pub last_active: Instant,
    pub crashed: Option<String>,
    pub zoom: f32,
    pub created: Instant,
}

impl Tab {
    fn new(id: u64, url: &str, title: &str) -> Self {
        Self {
            id,
            webview: None,
            url: url.to_owned(),
            title: title.to_owned(),
            page_url: url.to_owned(),
            load: None,
            load_started: Instant::now(),
            can_back: false,
            can_forward: false,
            blocked: 0,
            blocked_hosts: BTreeMap::new(),
            favicon_dirty: false,
            favicon: None,
            last_active: Instant::now(),
            crashed: None,
            zoom: 1.0,
            created: Instant::now(),
        }
    }

    pub fn is_start_page(&self) -> bool {
        self.url == START_URL || self.url.is_empty()
    }

    pub fn is_loading(&self) -> bool {
        matches!(self.load, Some(LoadStatus::Started | LoadStatus::HeadParsed))
    }

    pub fn display_title(&self) -> &str {
        if self.is_start_page() {
            "New Tab"
        } else if !self.title.trim().is_empty() {
            self.title.trim()
        } else {
            &self.url
        }
    }

    /// Unloaded to save memory; will be recreated when activated.
    pub fn is_discarded(&self) -> bool {
        self.webview.is_none() && !self.is_start_page()
    }
}

pub struct Workspace {
    pub name: String,
    pub accent: u8,
    pub tabs: Vec<Tab>,
    pub active: usize,
}

/// Something the page asked the browser UI to show.
pub struct PendingControl {
    pub webview: WebViewId,
    pub control: EmbedderControl,
    pub prompt_text: String,
}

/// A site's permission request waiting for the user (the permission sheet). Dropping
/// `request` without answering denies it.
pub struct PendingPermission {
    pub webview: WebViewId,
    /// ASCII serialization of the requesting origin (may be an iframe's).
    pub origin: String,
    /// Origin of the tab's top-level page when the request arrived.
    pub top_origin: String,
    /// Permission name, e.g. `notifications` (see `permissions::key`).
    pub key: &'static str,
    pub request: PermissionRequest,
    /// "Remember for this site" checkbox state.
    pub remember: bool,
    /// When the sheet first became visible; its buttons ignore clicks for a moment so a page
    /// cannot trick the user into clicking Allow by placing a button underneath.
    pub shown: Option<Instant>,
}

/// An HTTP authentication challenge (401 / 407) waiting for the user. Dropping `request`
/// without answering cancels it, and the page receives the server's error response.
pub struct PendingAuth {
    pub webview: WebViewId,
    pub request: AuthenticationRequest,
    pub user: String,
    pub pass: String,
}

enum Event {
    Url(WebViewId, Url),
    Title(WebViewId, Option<String>),
    Status(Option<String>),
    Load(WebViewId, LoadStatus),
    Cursor(Cursor),
    Favicon(WebViewId),
    History(WebViewId, bool, bool),
    Crashed(WebViewId, String),
    Resource(WebViewId, WebResourceLoad),
    CreateNew(WebViewId, CreateNewWebViewRequest),
    ShowControl(WebViewId, EmbedderControl),
    HideControl(EmbedderControlId),
    Permission(WebViewId, PermissionRequest),
    /// The page posted a notification (Notifications API) and its permission was granted.
    Notification(WebViewId, servo::Notification),
    CosmeticScan(WebViewId, String, Vec<String>, Vec<String>),
    Download(WebViewId, DownloadRequest),
    /// The page called `window.close()` and Servo allowed it.
    Closed(WebViewId),
    /// The page entered or left fullscreen (Fullscreen API).
    Fullscreen(WebViewId, bool),
    /// An HTTP authentication challenge for a load in this WebView.
    Auth(WebViewId, AuthenticationRequest),
}

/// The object Servo calls back into. It only queues events and wakes the window.
pub struct Delegate {
    window: Rc<Window>,
    events: RefCell<Vec<Event>>,
    /// The WebView currently on screen. Frames from other (hidden) WebViews cannot change what
    /// is displayed, so they must not wake the UI: redrawing for them kept the browser process
    /// at ~18% CPU with an animated page in a background tab.
    visible: std::cell::Cell<Option<WebViewId>>,
    /// Remembered site permissions, answered synchronously to the engine's store lookups.
    decisions: Rc<RefCell<crate::permissions::Decisions>>,
}

impl Delegate {
    fn push(&self, e: Event) {
        self.events.borrow_mut().push(e);
        self.window.request_redraw();
    }
}

impl WebViewDelegate for Delegate {
    fn notify_new_frame_ready(&self, w: WebView) {
        if self.visible.get() == Some(w.id()) {
            self.window.request_redraw();
        }
    }
    fn notify_url_changed(&self, w: WebView, url: Url) {
        self.push(Event::Url(w.id(), url));
    }
    fn notify_page_title_changed(&self, w: WebView, title: Option<String>) {
        self.push(Event::Title(w.id(), title));
    }
    fn notify_status_text_changed(&self, _: WebView, status: Option<String>) {
        self.push(Event::Status(status));
    }
    fn notify_load_status_changed(&self, w: WebView, status: LoadStatus) {
        self.push(Event::Load(w.id(), status));
    }
    fn notify_cursor_changed(&self, _: WebView, cursor: Cursor) {
        self.push(Event::Cursor(cursor));
    }
    fn notify_favicon_changed(&self, w: WebView) {
        self.push(Event::Favicon(w.id()));
    }
    fn notify_history_changed(&self, w: WebView, entries: Vec<Url>, current: usize) {
        let back = current > 0;
        let forward = current + 1 < entries.len();
        self.push(Event::History(w.id(), back, forward));
    }
    fn notify_crashed(&self, w: WebView, reason: String, _backtrace: Option<String>) {
        self.push(Event::Crashed(w.id(), reason));
    }
    fn load_web_resource(&self, w: WebView, load: WebResourceLoad) {
        self.push(Event::Resource(w.id(), load));
    }
    fn request_create_new(&self, parent: WebView, request: CreateNewWebViewRequest) {
        self.push(Event::CreateNew(parent.id(), request));
    }
    fn show_embedder_control(&self, w: WebView, control: EmbedderControl) {
        self.push(Event::ShowControl(w.id(), control));
    }
    fn hide_embedder_control(&self, _: WebView, id: EmbedderControlId) {
        self.push(Event::HideControl(id));
    }
    fn request_authentication(&self, w: WebView, request: AuthenticationRequest) {
        self.push(Event::Auth(w.id(), request));
    }
    fn request_permission(&self, w: WebView, request: PermissionRequest) {
        self.push(Event::Permission(w.id(), request));
    }
    fn query_permission(&self, w: WebView, feature: servo::PermissionFeature, origin: &str) -> Option<servo::AllowOrDeny> {
        // Called while a script thread waits: answer from memory, never block.
        let top = w.url().map(|u| u.origin().ascii_serialization()).unwrap_or_else(|| "null".into());
        let decision = self.decisions.try_borrow_mut().ok()?.query(w.id(), feature, origin, &top)?;
        Some(if decision { servo::AllowOrDeny::Allow } else { servo::AllowOrDeny::Deny })
    }
    fn show_notification(&self, w: WebView, notification: servo::Notification) {
        self.push(Event::Notification(w.id(), notification));
    }
    fn request_download(&self, w: WebView, request: DownloadRequest) {
        self.push(Event::Download(w.id(), request));
    }
    fn notify_closed(&self, w: WebView) {
        self.push(Event::Closed(w.id()));
    }
    fn notify_fullscreen_state_changed(&self, w: WebView, is_fullscreen: bool) {
        self.push(Event::Fullscreen(w.id(), is_fullscreen));
    }
    fn show_console_message(&self, _: WebView, level: servo::ConsoleLogLevel, message: String) {
        // Diagnostics for compatibility testing only; page output is never logged by default.
        if std::env::var_os("TERN_CONSOLE").is_some() {
            eprintln!("tern-console [{level:?}]: {}", message.chars().take(500).collect::<String>());
        }
    }
}

pub struct Browser {
    pub window: Rc<Window>,
    pub servo: Servo,
    /// Debugging aid: `TERN_USER_SCRIPT=<file.js>` runs that script at document start in every
    /// page (diagnosing site failures). Never set by Tern itself.
    user_content: Option<Rc<servo::UserContentManager>>,
    pub window_ctx: Rc<WindowRenderingContext>,
    pub offscreen: Rc<OffscreenRenderingContext>,
    pub(crate) delegate: Rc<Delegate>,
    pub shield: Shield,
    pub profile: Profile,
    pub settings: Settings,
    pub private: bool,
    pub spaces: Vec<Workspace>,
    pub active_space: usize,
    pub closed: Vec<(String, String)>,
    pub controls: Vec<PendingControl>,
    /// HTTP authentication prompts, answered from the UI (or the test driver).
    pub auth: Vec<PendingAuth>,
    /// Site permission requests waiting for the permission sheet (or the test driver).
    pub permission_prompts: Vec<PendingPermission>,
    pub decisions: Rc<RefCell<crate::permissions::Decisions>>,
    /// Notifications shown this session: (site, title). For the test report only.
    pub notifications_shown: Vec<(String, String)>,
    pub status_text: Option<String>,
    pub cursor: Cursor,
    pub cursor_dirty: bool,
    /// Physical-pixel size the active WebView should have.
    pub content_size: dpi::PhysicalSize<u32>,
    pub scale: f32,
    pub theme_dark: bool,
    pub session_dirty: bool,
    pub toast: Option<(String, Instant)>,
    /// Last real user input inside page content; popups are only allowed shortly after one.
    pub last_gesture: Option<Instant>,
    pub popups_blocked: u32,
    /// The active page is in Fullscreen API mode (browser chrome hidden, window fullscreen).
    pub page_fullscreen: bool,
    /// Focused text field in the page (input method on), and whether the window must update.
    pub ime: Option<(EmbedderControlId, servo::DeviceIntRect)>,
    pub ime_dirty: bool,
    pub downloads: Downloads,
    /// Set when a download starts, so the toolbar button can draw attention to itself.
    pub downloads_attention: Option<Instant>,
    /// WebExtensions host (`extensions.rs`).
    pub ext: crate::extensions::ExtHost,
    next_tab_id: u64,
    last_session_save: Instant,
    last_stats_save: Instant,
}

impl Browser {
    /// Push the third-party cookie policy from the settings to the network layer.
    pub fn apply_cookie_policy(&self) {
        // TERN_THIRD_PARTY_COOKIES=allow: diagnostics (compare a site with blocking off).
        let block = self.settings.block_third_party_cookies
            && std::env::var("TERN_THIRD_PARTY_COOKIES").map_or(true, |v| v != "allow");
        self.servo.site_data_manager().set_third_party_cookie_policy(
            block,
            self.settings.third_party_cookie_sites.clone(),
        );
    }

    /// The cookie-exception key of a page URL (`scheme://registrable-domain`).
    pub fn cookie_site(url: &str) -> Option<String> {
        servo::ServoUrl::parse(url).ok().map(|u| net_traits::pub_domains::site_key_for_url(&u))
    }

    pub fn new(
        window: Rc<Window>,
        servo: Servo,
        window_ctx: Rc<WindowRenderingContext>,
        offscreen: Rc<OffscreenRenderingContext>,
        shield: Shield,
        profile: Profile,
        private: bool,
        download_waker: tern_downloads::Waker,
    ) -> Self {
        let settings = profile.load_settings();
        let mut downloads = Downloads::new(download_dir(&settings), download_waker);
        let _ = profile.mark_interrupted_downloads();
        downloads.restore(profile.downloads(200).unwrap_or_default().into_iter().rev().map(record_to_download));
        let scale = window.scale_factor() as f32;
        let decisions = Rc::new(RefCell::new(crate::permissions::Decisions::load(&profile)));
        let delegate = Rc::new(Delegate {
            window: window.clone(),
            events: RefCell::new(Vec::new()),
            visible: std::cell::Cell::new(None),
            decisions: decisions.clone(),
        });
        let user_content = std::env::var_os("TERN_USER_SCRIPT").and_then(|path| {
            let script = std::fs::read_to_string(&path).ok()?;
            let manager = Rc::new(servo::UserContentManager::new(&servo));
            manager.add_script(Rc::new(servo::UserScript::new(script, Some(path.into()))));
            Some(manager)
        });
        Self {
            content_size: window.inner_size(),
            window,
            servo,
            user_content,
            window_ctx,
            offscreen,
            delegate,
            shield,
            profile,
            settings,
            private,
            spaces: Vec::new(),
            active_space: 0,
            closed: Vec::new(),
            controls: Vec::new(),
            auth: Vec::new(),
            permission_prompts: Vec::new(),
            decisions,
            notifications_shown: Vec::new(),
            status_text: None,
            cursor: Cursor::Default,
            cursor_dirty: false,
            scale,
            theme_dark: true,
            session_dirty: false,
            toast: None,
            last_gesture: None,
            popups_blocked: 0,
            page_fullscreen: false,
            ime: None,
            ime_dirty: false,
            downloads,
            downloads_attention: None,
            ext: Default::default(),
            next_tab_id: 1,
            last_session_save: Instant::now(),
            last_stats_save: Instant::now(),
        }
    }

    // ----- Startup ----------------------------------------------------------------------

    /// Restore the previous session (lazily: only the visible tab gets a WebView) and/or open
    /// the URLs given on the command line.
    pub fn restore(&mut self, urls: &[String]) {
        let session = if self.settings.restore_session && !self.private {
            self.profile.load_session()
        } else {
            None
        };
        if let Some(session) = session.filter(|s| !s.workspaces.is_empty()) {
            for ws in session.workspaces {
                let tabs: Vec<Tab> = ws
                    .tabs
                    .iter()
                    .map(|t| {
                        let id = self.alloc_id();
                        Tab::new(id, &t.url, &t.title)
                    })
                    .collect();
                if tabs.is_empty() {
                    continue;
                }
                let active = ws.active_tab.min(tabs.len() - 1);
                self.spaces.push(Workspace { name: ws.name, accent: ws.accent % ACCENT_COUNT, tabs, active });
            }
            self.active_space = session.active_workspace.min(self.spaces.len().saturating_sub(1));
        }
        if self.spaces.is_empty() {
            let name = if self.private { "Private" } else { "Personal" };
            self.spaces.push(Workspace { name: name.into(), accent: 0, tabs: Vec::new(), active: 0 });
        }
        for url in urls {
            if let Some(u) = self.resolve_input(url) {
                self.open_tab(Some(u), true);
            }
        }
        if self.space().tabs.is_empty() {
            self.open_tab(None, true);
        }
        self.activate(self.active_space, self.space().active);
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        id
    }

    // ----- Accessors --------------------------------------------------------------------

    pub fn space(&self) -> &Workspace {
        &self.spaces[self.active_space]
    }
    pub fn space_mut(&mut self) -> &mut Workspace {
        &mut self.spaces[self.active_space]
    }
    pub fn active_tab(&self) -> Option<&Tab> {
        let ws = self.space();
        ws.tabs.get(ws.active)
    }
    pub fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        let ws = self.space_mut();
        let i = ws.active;
        ws.tabs.get_mut(i)
    }
    pub fn active_webview(&self) -> Option<&WebView> {
        self.active_tab()?.webview.as_ref()
    }

    pub(crate) fn find_tab_mut(&mut self, id: WebViewId) -> Option<&mut Tab> {
        self.spaces
            .iter_mut()
            .flat_map(|ws| ws.tabs.iter_mut())
            .find(|t| t.webview.as_ref().is_some_and(|w| w.id() == id))
    }

    pub(crate) fn is_active_webview(&self, id: WebViewId) -> bool {
        self.active_webview().is_some_and(|w| w.id() == id)
    }

    // ----- WebView lifecycle ------------------------------------------------------------

    pub(crate) fn delegate(&self) -> Rc<Delegate> {
        self.delegate.clone()
    }

    fn build_webview(&self, url: Url) -> WebView {
        let mut builder = WebViewBuilder::new(&self.servo, self.offscreen.clone())
            .url(url)
            .hidpi_scale_factor(Scale::new(self.scale))
            .delegate(self.delegate.clone());
        // Extension content scripts and the TERN_USER_SCRIPT debug script share one manager.
        if let Some(manager) = self.ext.ucm().or_else(|| self.user_content.clone()) {
            builder = builder.user_content_manager(manager);
        }
        let webview = builder.build();
        self.prepare_webview(&webview);
        webview
    }

    fn prepare_webview(&self, webview: &WebView) {
        if self.content_size.width > 0 && self.content_size.height > 0 {
            webview.resize(self.content_size);
        }
        webview.notify_theme_change(if self.theme_dark { Theme::Dark } else { Theme::Light });
    }

    /// The user's home page (Settings > "New tabs open"); `None` means Tern's start page.
    pub fn home_url(&self) -> Option<Url> {
        let home = self.settings.home_url.trim();
        if home.is_empty() || home == START_URL {
            return None;
        }
        Url::parse(home).ok().filter(|u| matches!(u.scheme(), "http" | "https" | "file"))
    }

    /// Open a tab in the current workspace. `None` opens the home page (the start page by default).
    pub fn open_tab(&mut self, url: Option<Url>, activate: bool) -> usize {
        let url = url.or_else(|| self.home_url());
        let id = self.alloc_id();
        let mut tab = Tab::new(id, url.as_ref().map(Url::as_str).unwrap_or(START_URL), "");
        if let Some(url) = url.filter(|_| !activate) {
            // Background tabs load immediately but stay hidden.
            let webview = self.build_webview(url);
            webview.hide();
            tab.webview = Some(webview);
        }
        let ws = self.space_mut();
        let index = if ws.tabs.is_empty() { 0 } else { ws.active + 1 };
        ws.tabs.insert(index, tab);
        if activate {
            self.activate(self.active_space, index);
        } else if ws.active >= index && ws.tabs.len() > 1 {
            // keep the active index pointing to the same tab
        }
        self.session_dirty = true;
        index
    }

    pub fn activate(&mut self, space: usize, index: usize) {
        if space >= self.spaces.len() || index >= self.spaces[space].tabs.len() {
            return;
        }
        // Switching tabs leaves page fullscreen.
        if self.page_fullscreen {
            self.exit_page_fullscreen();
        }
        // Hide everything except the target tab.
        let previous = self.active_webview().cloned();
        self.active_space = space;
        self.spaces[space].active = index;
        let needs_webview = {
            let tab = &self.spaces[space].tabs[index];
            tab.webview.is_none() && !tab.is_start_page()
        };
        if needs_webview {
            let url = Url::parse(&self.spaces[space].tabs[index].url)
                .unwrap_or_else(|_| Url::parse("about:blank").unwrap());
            let webview = self.build_webview(url);
            self.spaces[space].tabs[index].webview = Some(webview);
        }
        let tab = &mut self.spaces[space].tabs[index];
        tab.last_active = Instant::now();
        if let Some(webview) = &tab.webview {
            if previous.as_ref().is_some_and(|p| p.id() != webview.id()) {
                if let Some(p) = &previous {
                    p.hide();
                    p.set_focused(false);
                }
            }
            webview.show();
            webview.set_focused(true);
            if webview.size().to_u32() != euclid::Size2D::new(self.content_size.width, self.content_size.height) {
                webview.resize(self.content_size);
            }
        } else if let Some(p) = &previous {
            p.hide();
            p.set_focused(false);
        }
        self.status_text = None;
        self.session_dirty = true;
        self.sync_visible();
        self.window.request_redraw();
    }

    pub fn activate_relative(&mut self, delta: isize) {
        let ws = self.space();
        let n = ws.tabs.len() as isize;
        if n == 0 {
            return;
        }
        let next = (ws.active as isize + delta).rem_euclid(n) as usize;
        self.activate(self.active_space, next);
    }

    /// Answer the oldest HTTP authentication prompt of `webview`: credentials sign in, `None`
    /// cancels (the page then gets the server's 401/407 response).
    pub fn answer_auth(&mut self, webview: WebViewId, credentials: Option<(String, String)>) {
        let Some(i) = self.auth.iter().position(|a| a.webview == webview) else { return };
        let pending = self.auth.remove(i);
        if let Some((user, pass)) = credentials {
            pending.request.authenticate(user, pass);
        }
    }

    // ----- Site permissions --------------------------------------------------------------

    fn permission_requested(&mut self, id: WebViewId, request: PermissionRequest) {
        use crate::permissions;
        let feature = request.feature();
        let key = permissions::key(feature);
        let origin = request.origin().to_owned();
        if !permissions::supported(feature) || origin == "null" {
            // No backend for this feature (or an opaque origin): deny without asking.
            eprintln!("tern: permission {key} denied without prompt (unsupported) for {origin}");
            request.deny();
            return;
        }
        // The origin is the content process's claim; only the tab's own top-level origin may
        // prompt or use a stored decision (no Permissions Policy delegation to iframes yet).
        let top_origin = match self.find_tab_mut(id) {
            Some(tab) => permissions::origin_of(&tab.page_url),
            None => {
                request.deny();
                return;
            },
        };
        if origin != top_origin {
            eprintln!("tern: permission {key} denied without prompt: {origin} is not the top-level origin {top_origin}");
            request.deny();
            return;
        }
        if let Some(allow) = self.decisions.borrow().get(&origin, key) {
            if allow {
                request.allow();
            } else {
                request.deny();
            }
            return;
        }
        eprintln!("tern: permission prompt {key} for {origin} (blocking script: {})", !request.is_non_blocking());
        self.permission_prompts.push(PendingPermission {
            webview: id,
            origin,
            top_origin,
            key,
            request,
            remember: true,
            shown: None,
        });
        self.window.request_redraw();
    }

    /// Answer the oldest permission prompt of `webview` (and any identical ones queued behind
    /// it): `Some(true)` allows, `Some(false)` blocks, `None` dismisses (denied, nothing stored).
    /// `remember` stores the decision for the origin (in memory only in a private window).
    pub fn answer_permission(&mut self, webview: WebViewId, allow: Option<bool>, remember: bool) {
        let Some(first) = self.permission_prompts.iter().position(|p| p.webview == webview) else { return };
        let (origin, key) = (self.permission_prompts[first].origin.clone(), self.permission_prompts[first].key);
        let (matching, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.permission_prompts)
            .into_iter()
            .partition(|p| p.webview == webview && p.origin == origin && p.key == key);
        self.permission_prompts = rest;
        if let (Some(allow), true) = (allow, remember) {
            if let Err(e) = self.profile.set_site_permission(&origin, key, allow) {
                eprintln!("tern: could not store permission: {e}");
            }
            self.decisions.borrow_mut().set(&origin, key, allow);
        }
        eprintln!("tern: permission {key} for {origin}: {allow:?} (remember: {remember})");
        for p in matching {
            if allow == Some(true) {
                self.decisions.borrow_mut().note_granted(p.webview, key);
                p.request.allow();
            } else {
                p.request.deny();
            }
        }
    }

    /// Forget a stored decision (Settings): the site is asked again next time. Pages that
    /// already hold an answer keep it until they reload (notifications stop immediately).
    pub fn revoke_permission(&mut self, origin: &str, key: &str) {
        let _ = self.profile.remove_site_permission(origin, key);
        self.decisions.borrow_mut().remove(origin, key);
    }

    pub fn close_tab(&mut self, index: usize) {
        let space = self.active_space;
        let ws = &mut self.spaces[space];
        if index >= ws.tabs.len() {
            return;
        }
        let tab = ws.tabs.remove(index);
        if !tab.is_start_page() {
            self.closed.push((tab.url.clone(), tab.title.clone()));
            if self.closed.len() > 25 {
                self.closed.remove(0);
            }
        }
        self.controls.retain(|c| tab.webview.as_ref().is_none_or(|w| w.id() != c.webview));
        self.auth.retain(|a| tab.webview.as_ref().is_none_or(|w| w.id() != a.webview));
        self.permission_prompts.retain(|p| tab.webview.as_ref().is_none_or(|w| w.id() != p.webview));
        drop(tab); // dropping the last WebView handle closes it in Servo
        let ws = &mut self.spaces[space];
        if ws.tabs.is_empty() {
            self.open_tab(None, true);
            return;
        }
        let new_active = if ws.active > index || ws.active >= ws.tabs.len() {
            ws.active.saturating_sub(1).min(ws.tabs.len() - 1)
        } else {
            ws.active
        };
        self.activate(space, new_active);
    }

    /// Tell the delegate which WebView is on screen (see `Delegate::visible`).
    fn sync_visible(&self) {
        self.delegate.visible.set(self.active_webview().map(|w| w.id()));
    }

    /// (workspace, tab index) of the tab showing `id`.
    fn locate(&self, id: WebViewId) -> Option<(usize, usize)> {
        self.spaces.iter().enumerate().find_map(|(si, ws)| {
            ws.tabs.iter().position(|t| t.webview.as_ref().is_some_and(|w| w.id() == id)).map(|ti| (si, ti))
        })
    }

    /// Leave page fullscreen (Escape, tab switch): tells the page, then restores the window.
    pub fn exit_page_fullscreen(&mut self) {
        if !self.page_fullscreen {
            return;
        }
        if let Some(w) = self.active_webview() {
            w.exit_fullscreen();
        }
        self.page_fullscreen = false;
        self.window.set_fullscreen(None);
    }

    /// `<input type=file>`: the native macOS open panel. The page only ever receives the paths
    /// the user picked; reading happens in the browser process (Servo's file manager).
    fn pick_files(&mut self, mut picker: servo::FilePicker) {
        // Automated tests cannot click a modal panel: TERN_TEST_FILE_PICKER supplies the
        // selection, and only while a TERN_TEST_SCRIPT is running.
        if std::env::var_os("TERN_TEST_SCRIPT").is_some() {
            // TERN_TEST_FOLDER_PICKER does the same for `<input webkitdirectory>`.
            let var = if picker.select_directories() { "TERN_TEST_FOLDER_PICKER" } else { "TERN_TEST_FILE_PICKER" };
            if let Some(list) = std::env::var_os(var) {
                let paths: Vec<PathBuf> = std::env::split_paths(&list).collect();
                picker.select(&paths);
                picker.submit();
                return;
            }
        }
        let mut dialog = rfd::FileDialog::new();
        // `accept` filters do not apply to folder selection.
        let exts: Vec<String> = picker
            .filter_patterns()
            .iter()
            .map(|p| p.0.trim_start_matches('.').trim_start_matches("*.").to_owned())
            .filter(|e| !e.is_empty() && !e.contains('/') && !e.contains('*'))
            .collect();
        if !exts.is_empty() && !picker.select_directories() {
            dialog = dialog.add_filter("Accepted files", &exts);
        }
        if let Some(dir) = picker.current_paths().first().and_then(|p| p.parent()) {
            dialog = dialog.set_directory(dir);
        }
        let chosen = if picker.select_directories() {
            // `<input webkitdirectory>`: Servo's file manager expands each folder into its files,
            // with `webkitRelativePath` set.
            if picker.allow_select_multiple() {
                dialog.pick_folders()
            } else {
                dialog.pick_folder().map(|p| vec![p])
            }
        } else if picker.allow_select_multiple() {
            dialog.pick_files()
        } else {
            dialog.pick_file().map(|p| vec![p])
        };
        match chosen {
            Some(paths) if !paths.is_empty() => {
                picker.select(&paths);
                picker.submit();
            },
            _ => picker.dismiss(),
        }
    }

    /// Reorder a tab in the active workspace (drag and drop), keeping the same tab active.
    pub fn move_tab(&mut self, from: usize, to: usize) {
        let ws = self.space_mut();
        if from >= ws.tabs.len() || to >= ws.tabs.len() || from == to {
            return;
        }
        let active_id = ws.tabs.get(ws.active).map(|t| t.id);
        let tab = ws.tabs.remove(from);
        ws.tabs.insert(to, tab);
        if let Some(id) = active_id {
            ws.active = ws.tabs.iter().position(|t| t.id == id).unwrap_or(0);
        }
        self.session_dirty = true;
    }

    pub fn reopen_closed(&mut self) {
        if let Some((url, _)) = self.closed.pop() {
            if let Ok(url) = Url::parse(&url) {
                self.open_tab(Some(url), true);
            }
        }
    }

    pub fn navigate(&mut self, url: Url) {
        if url.as_str() == START_URL {
            if let Some(tab) = self.active_tab_mut() {
                tab.webview = None;
                tab.url = START_URL.into();
                tab.title.clear();
                tab.blocked = 0;
                tab.blocked_hosts.clear();
            }
            return;
        }
        let existing = self.active_webview().cloned();
        match existing {
            Some(webview) => webview.load(url),
            None => {
                let webview = self.build_webview(url.clone());
                webview.show();
                if let Some(tab) = self.active_tab_mut() {
                    tab.url = url.to_string();
                    tab.crashed = None;
                    tab.webview = Some(webview);
                }
                self.sync_visible();
            },
        }
        self.session_dirty = true;
    }

    /// Turn omnibox input into a URL: a URL as typed, a bare host, or a search.
    pub fn resolve_input(&self, input: &str) -> Option<Url> {
        let input = input.trim();
        if input.is_empty() {
            return None;
        }
        if input == START_URL {
            return Url::parse(START_URL).ok();
        }
        let has_space = input.contains(char::is_whitespace);
        if !has_space {
            if let Ok(url) = Url::parse(input) {
                if matches!(url.scheme(), "http" | "https" | "file" | "about" | "data") {
                    return Some(url);
                }
            }
            let host_part = input.split(['/', '?', '#']).next().unwrap_or("");
            let looks_like_host = host_part.contains('.') && !host_part.starts_with('.') && !host_part.ends_with('.')
                || host_part.starts_with("localhost")
                || host_part.parse::<std::net::IpAddr>().is_ok()
                || host_part.split(':').next().is_some_and(|h| h.parse::<std::net::Ipv4Addr>().is_ok());
            if looks_like_host {
                let scheme = if host_part.starts_with("localhost") || host_part.starts_with("127.") { "http" } else { "https" };
                if let Ok(url) = Url::parse(&format!("{scheme}://{input}")) {
                    return Some(url);
                }
            }
        }
        let encoded: String = url::form_urlencoded::byte_serialize(input.as_bytes()).collect();
        Url::parse(&self.settings.search_url.replace("%s", &encoded)).ok()
    }

    pub fn go_back(&self) {
        if let Some(w) = self.active_webview() {
            if w.can_go_back() {
                w.go_back(1);
            }
        }
    }
    pub fn go_forward(&self) {
        if let Some(w) = self.active_webview() {
            if w.can_go_forward() {
                w.go_forward(1);
            }
        }
    }
    pub fn reload(&mut self) {
        let crashed = self.active_tab().is_some_and(|t| t.crashed.is_some());
        if crashed {
            if let Some(tab) = self.active_tab_mut() {
                tab.webview = None;
                tab.crashed = None;
            }
            let (s, i) = (self.active_space, self.space().active);
            self.activate(s, i);
        } else if let Some(w) = self.active_webview() {
            w.reload();
        }
    }

    pub fn set_zoom(&mut self, zoom: Option<f32>, delta: f32) {
        if let Some(tab) = self.active_tab_mut() {
            tab.zoom = zoom.unwrap_or((tab.zoom + delta).clamp(0.3, 3.0));
            let z = tab.zoom;
            if let Some(w) = &tab.webview {
                w.set_page_zoom(z);
            }
            self.toast(format!("Zoom {}%", (z * 100.0).round()));
        }
    }

    pub fn toast(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now()));
        self.window.request_redraw();
    }

    // ----- Workspaces --------------------------------------------------------------------

    pub fn add_workspace(&mut self) {
        let n = self.spaces.len();
        self.spaces.push(Workspace {
            name: format!("Space {}", n + 1),
            accent: (n as u8) % ACCENT_COUNT,
            tabs: Vec::new(),
            active: 0,
        });
        self.switch_workspace(n);
    }

    pub fn switch_workspace(&mut self, index: usize) {
        if index >= self.spaces.len() {
            return;
        }
        if let Some(w) = self.active_webview() {
            w.hide();
            w.set_focused(false);
        }
        self.active_space = index;
        if self.space().tabs.is_empty() {
            self.open_tab(None, true);
        } else {
            self.activate(index, self.space().active);
        }
    }

    pub fn remove_workspace(&mut self, index: usize) {
        if self.spaces.len() <= 1 || index >= self.spaces.len() {
            return;
        }
        if let Some(w) = self.active_webview() {
            w.hide();
        }
        self.spaces.remove(index);
        self.active_space = self.active_space.min(self.spaces.len() - 1);
        if self.active_space == index || index < self.active_space {
            self.active_space = self.active_space.saturating_sub(if index < self.active_space { 1 } else { 0 });
        }
        self.switch_workspace(self.active_space.min(self.spaces.len() - 1));
    }

    // ----- Resizing ----------------------------------------------------------------------

    pub fn set_content_size(&mut self, size: dpi::PhysicalSize<u32>) {
        if size.width == 0 || size.height == 0 || size == self.content_size {
            return;
        }
        self.content_size = size;
        if let Some(w) = self.active_webview() {
            w.resize(size);
        }
    }

    pub fn set_scale(&mut self, scale: f32) {
        self.scale = scale;
        for tab in self.spaces.iter().flat_map(|w| w.tabs.iter()) {
            if let Some(w) = &tab.webview {
                w.set_hidpi_scale_factor(Scale::new(scale));
            }
        }
    }

    pub fn set_theme_dark(&mut self, dark: bool) {
        if self.theme_dark == dark {
            return;
        }
        self.theme_dark = dark;
        let theme = if dark { Theme::Dark } else { Theme::Light };
        for tab in self.spaces.iter().flat_map(|w| w.tabs.iter()) {
            if let Some(w) = &tab.webview {
                w.notify_theme_change(theme);
            }
        }
    }

    // ----- Painting ----------------------------------------------------------------------

    /// Paint the active WebView into the shared offscreen buffer.
    pub fn paint_active(&self) {
        if let Some(webview) = self.active_webview() {
            if self.offscreen.make_current().is_ok() {
                webview.paint();
                self.offscreen.present();
            }
        }
    }

    // ----- Event processing --------------------------------------------------------------

    pub fn process_events(&mut self) {
        self.sync_visible();
        loop {
            let events = std::mem::take(&mut *self.delegate.events.borrow_mut());
            if events.is_empty() {
                break;
            }
            for e in events {
                self.handle(e);
            }
        }
        self.ext_after_events();
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Url(id, url) => {
                // Leaving the page that asked (another top-level origin) withdraws its prompts.
                let top = url.origin().ascii_serialization();
                self.permission_prompts.retain(|p| p.webview != id || p.top_origin == top);
                let private = self.private;
                if let Some(tab) = self.find_tab_mut(id) {
                    tab.url = url.to_string();
                    tab.page_url = url.to_string();
                    tab.crashed = None;
                    let title = tab.title.clone();
                    if !private {
                        let _ = self.profile.record_visit(url.as_str(), &title);
                    }
                    self.session_dirty = true;
                }
            },
            Event::Title(id, title) => {
                if let Some(tab) = self.find_tab_mut(id) {
                    tab.title = title.unwrap_or_default();
                    let (url, title) = (tab.url.clone(), tab.title.clone());
                    if !self.private && !title.is_empty() {
                        let _ = self.profile.update_title(&url, &title);
                    }
                    self.session_dirty = true;
                }
            },
            Event::Status(s) => self.status_text = s.filter(|s| !s.is_empty()),
            Event::Load(id, status) => {
                let mut inject = None;
                if let Some(tab) = self.find_tab_mut(id) {
                    if tab.crashed.is_some() {
                        // A load that raced the crash: the crash screen is final until reload.
                        return;
                    }
                    if status == LoadStatus::Started {
                        tab.load_started = Instant::now();
                    }
                    tab.load = Some(status);
                    if matches!(status, LoadStatus::HeadParsed | LoadStatus::Complete) {
                        inject = Some((tab.page_url.clone(), status == LoadStatus::Complete));
                    }
                }
                if let Some((page, complete)) = inject {
                    self.apply_cosmetics(id, &page, complete);
                }
            },
            Event::Cursor(c) => {
                self.cursor = c;
                self.cursor_dirty = true;
            },
            Event::Favicon(id) => {
                if let Some(tab) = self.find_tab_mut(id) {
                    tab.favicon_dirty = true;
                }
            },
            Event::History(id, back, forward) => {
                if let Some(tab) = self.find_tab_mut(id) {
                    tab.can_back = back;
                    tab.can_forward = forward;
                }
            },
            Event::Crashed(id, reason) => {
                if let Some(tab) = self.find_tab_mut(id) {
                    tab.crashed = Some(reason);
                    tab.load = Some(LoadStatus::Complete);
                }
            },
            Event::Resource(id, load) => self.filter_request(id, load),
            Event::CreateNew(_parent, request) => {
                let user_initiated = self.last_gesture.is_some_and(|t| t.elapsed() < Duration::from_millis(1500));
                if !user_initiated {
                    // Dropping the request denies the popup.
                    drop(request);
                    self.popups_blocked += 1;
                    self.toast("Blocked a pop-up window");
                    return;
                }
                self.last_gesture = None;
                let mut builder = request
                    .builder(self.offscreen.clone())
                    .hidpi_scale_factor(Scale::new(self.scale))
                    .delegate(self.delegate.clone());
                if let Some(ucm) = self.ext.ucm() {
                    builder = builder.user_content_manager(ucm);
                }
                let webview = builder.build();
                self.prepare_webview(&webview);
                let id = self.alloc_id();
                let mut tab = Tab::new(id, "about:blank", "");
                tab.webview = Some(webview);
                let ws = self.space_mut();
                let index = (ws.active + 1).min(ws.tabs.len());
                ws.tabs.insert(index, tab);
                self.activate(self.active_space, index);
            },
            Event::ShowControl(id, control) => {
                let prompt_text = match &control {
                    EmbedderControl::SimpleDialog(servo::SimpleDialog::Prompt(p)) => p.current_value().to_owned(),
                    _ => String::new(),
                };
                match control {
                    // Text input via IME and colour/file pickers are not surfaced in the MVP;
                    // dropping the control dismisses it cleanly.
                    // A text field in the page gained focus: the window turns on the macOS
                    // input method (accents, dead keys, CJK) positioned at that field.
                    EmbedderControl::InputMethod(im) => {
                        self.ime = Some((im.id(), im.position()));
                        self.ime_dirty = true;
                    },
                    EmbedderControl::FilePicker(picker) => self.pick_files(picker),
                    control => self.controls.push(PendingControl { webview: id, control, prompt_text }),
                }
            },
            Event::HideControl(control_id) => {
                self.controls.retain(|c| c.control.id() != control_id);
                if self.ime.is_some_and(|(id, _)| id == control_id) {
                    self.ime = None;
                    self.ime_dirty = true;
                }
            },
            Event::Auth(id, request) => {
                self.auth.push(PendingAuth { webview: id, request, user: String::new(), pass: String::new() });
            },
            Event::Permission(id, request) => self.permission_requested(id, request),
            Event::Notification(id, notification) => {
                // Servo checked the page's permission; check again here, outside the content
                // process, before anything reaches the desktop.
                if !self.decisions.borrow().may_notify(id) {
                    eprintln!("tern: notification refused (no permission in this tab)");
                    return;
                }
                let site = self
                    .find_tab_mut(id)
                    .map(|t| crate::permissions::display_origin(&crate::permissions::origin_of(&t.page_url)))
                    .unwrap_or_default();
                let title: String = notification.title.chars().take(200).collect();
                let body: String = notification.body.chars().take(500).collect();
                eprintln!("tern: notification from {site}");
                self.notifications_shown.push((site.clone(), title.clone()));
                // Scripted tests do not post to the desktop unless asked to (a fake daemon).
                if std::env::var_os("TERN_TEST_SCRIPT").is_none() || std::env::var_os("TERN_TEST_DESKTOP_NOTIFICATIONS").is_some() {
                    crate::permissions::show_desktop_notification(site, title, body);
                }
            },
            Event::CosmeticScan(id, page, classes, ids) => {
                let selectors = self.shield.generic_selectors(&page, &classes, &ids);
                if !selectors.is_empty() && self.find_tab_mut(id).is_some() {
                    let css = format!("{} {{ display: none !important; }}", selectors.join(",\n"));
                    self.inject_style(id, "__tern_shield_generic", &css);
                }
            },
            Event::Closed(id) => {
                if let Some((space, index)) = self.locate(id) {
                    let previous = self.active_space;
                    self.active_space = space;
                    self.close_tab(index);
                    if previous < self.spaces.len() && previous != space {
                        self.switch_workspace(previous);
                    }
                }
            },
            Event::Fullscreen(id, on) => {
                if self.is_active_webview(id) || !on {
                    self.page_fullscreen = on;
                    self.window.set_fullscreen(on.then_some(winit::window::Fullscreen::Borderless(None)));
                }
            },
            Event::Download(id, request) => {
                // A navigation that turned into a download leaves the tab where it was.
                if let Some(tab) = self.find_tab_mut(id) {
                    if tab.is_loading() {
                        tab.load = Some(LoadStatus::Complete);
                    }
                }
                let referrer = request.referrer.as_ref().map(|u| u.to_string());
                // A navigation download: the engine's fetch is still running and its body is
                // handed over here, so nothing is fetched twice and POST results work.
                let stream = request
                    .stream
                    .as_deref()
                    .and_then(|token| servo::tern_download_streams::claim(token, id));
                if request.stream.is_some() && stream.is_none() {
                    eprintln!("tern: download stream for {} was not available", request.url);
                    return;
                }
                let method = stream.as_ref().map(|s| s.method.clone()).filter(|m| m != "GET");
                let url = stream.as_ref().map(|s| s.url.clone()).unwrap_or(request.url);
                self.start_download(tern_downloads::Request {
                    url: url.to_string(),
                    suggested_name: request.suggested_filename,
                    referrer,
                    mime_hint: request.mime_type,
                    body: request.body.map(|shm| std::sync::Arc::new(shm.to_vec())),
                    content_disposition: request.content_disposition,
                    method,
                    stream: stream.map(|s| tern_downloads::BodyStream::new(s.receiver, s.total)),
                    ..Default::default()
                });
            },
        }
    }

    // ----- Downloads ---------------------------------------------------------------------

    /// Start a download, adding the page's cookies and Servo's user agent so the server sees
    /// the same session as the page did.
    pub fn start_download(&mut self, mut request: tern_downloads::Request) {
        let Ok(url) = Url::parse(&request.url) else { return };
        if matches!(url.scheme(), "http" | "https") && request.cookies.is_none() {
            request.cookies = self.cookie_header(&url);
        }
        if request.user_agent.is_none() {
            let ua = servo::prefs::get().user_agent.clone();
            request.user_agent = Some(ua).filter(|u| !u.is_empty());
        }
        let name = request
            .suggested_name
            .clone()
            .or_else(|| tern_downloads::naming::filename_from_url(&url))
            .map(|n| tern_downloads::sanitize_filename(&n))
            .unwrap_or_else(|| "download".into());
        let id = match self.profile.add_download(&request.url, &name) {
            Ok(id) => id,
            Err(e) => {
                eprintln!("tern: could not record download: {e}");
                // Still download; use an id that cannot clash with database rows.
                -(self.downloads.items().count() as i64) - 1
            },
        };
        eprintln!("tern: download {id} started: {}", request.url);
        self.downloads.start(id, request);
        self.downloads_attention = Some(Instant::now());
        self.toast(format!("Downloading {name}"));
    }

    fn cookie_header(&self, url: &Url) -> Option<String> {
        let cookies = self.servo.site_data_manager().cookies_for_url(url.clone(), CookieSource::HTTP);
        let header = cookies.iter().map(|c| format!("{}={}", c.name(), c.value())).collect::<Vec<_>>().join("; ");
        Some(header).filter(|h| !h.is_empty())
    }

    /// Apply progress from download workers and persist state changes.
    pub fn poll_downloads(&mut self) {
        let mut toasts = Vec::new();
        for change in self.downloads.poll() {
            let (DownloadChange::Named(id) | DownloadChange::Finished(id)) = change;
            let Some(d) = self.downloads.get(id) else { continue };
            if id > 0 {
                let _ = self.profile.update_download(&download_to_record(d));
            }
            if let DownloadChange::Finished(_) = change {
                eprintln!("tern: download {id} {}: {:?} {}", d.state.as_str(), d.path, d.error.as_deref().unwrap_or(""));
                match d.state {
                    DownloadState::Completed => toasts.push(format!("Downloaded {}", d.filename)),
                    DownloadState::Failed => toasts.push(format!(
                        "Download failed: {} ({})",
                        d.filename,
                        d.error.as_deref().unwrap_or("error")
                    )),
                    _ => {},
                }
            }
        }
        if let Some(t) = toasts.pop() {
            self.toast(t);
        }
    }

    pub fn cancel_download(&mut self, id: i64) {
        self.downloads.cancel(id);
        self.poll_downloads();
        if let Some(d) = self.downloads.get(id).filter(|d| d.state == DownloadState::Cancelled) {
            let _ = self.profile.update_download(&download_to_record(d));
        }
    }

    pub fn retry_download(&mut self, id: i64) {
        // Cookies may have changed (or the entry came from history without them).
        let url = self.downloads.get(id).and_then(|d| Url::parse(&d.request.url).ok());
        if let Some(url) = url.filter(|u| matches!(u.scheme(), "http" | "https")) {
            let cookies = self.cookie_header(&url);
            let ua = Some(servo::prefs::get().user_agent.clone()).filter(|u| !u.is_empty());
            self.downloads.update_request(id, |r| {
                r.cookies = cookies;
                r.user_agent = r.user_agent.take().or(ua);
            });
        }
        self.downloads.retry(id);
        if let Some(d) = self.downloads.get(id) {
            let _ = self.profile.update_download(&download_to_record(d));
        }
    }

    pub fn remove_download(&mut self, id: i64) {
        self.downloads.remove(id);
        let _ = self.profile.remove_download(id);
    }

    /// "Clear browsing data": history since `history_since` (unix seconds; `None` keeps it),
    /// and, for all time, cookies plus site storage (localStorage, sessionStorage, Cache Storage,
    /// IndexedDB) and the HTTP cache.
    pub fn clear_browsing_data(&mut self, history_since: Option<i64>, site_data: bool, cache: bool) -> String {
        let mut done = Vec::new();
        if let Some(since) = history_since {
            let n = self.profile.clear_history(since).unwrap_or(0);
            done.push(format!("{n} history entries"));
        }
        if site_data {
            use servo::StorageType;
            let manager = self.servo.site_data_manager();
            let sites = manager.site_data(StorageType::Local | StorageType::Session);
            let names: Vec<String> = sites.iter().map(|s| s.name()).collect();
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            manager.clear_site_data(&refs, StorageType::Local | StorageType::Session);
            manager.clear_cookies(None);
            manager.clear_cache_storage(None);
            manager.clear_indexeddb();
            manager.clear_service_workers();
            done.push("cookies and site data".to_owned());
        }
        if cache {
            self.servo.network_manager().clear_cache();
            done.push("cached files".to_owned());
        }
        if done.is_empty() { "Nothing selected".to_owned() } else { format!("Cleared {}", done.join(", ")) }
    }

    pub fn clear_downloads(&mut self) {
        self.downloads.clear_finished();
        let _ = self.profile.clear_downloads();
    }

    pub fn set_download_dir(&mut self, dir: Option<String>) {
        self.settings.download_dir = dir.filter(|d| !d.trim().is_empty());
        self.downloads.set_dir(download_dir(&self.settings));
        self.profile.save_settings(&self.settings);
    }

    fn filter_request(&mut self, id: WebViewId, load: WebResourceLoad) {
        // Extensions first: the tern-ext:// bridge, extension resources, declarativeNetRequest.
        let Some(load) = self.ext_filter(id, load) else { return };
        let req = &load.request;
        let kind = resource_type(req);
        let url = req.url.as_str().to_owned();
        if req.is_for_main_frame && kind == ResourceType::Document {
            if let Some(tab) = self.find_tab_mut(id) {
                if !req.is_redirect {
                    tab.blocked = 0;
                    tab.blocked_hosts.clear();
                }
                tab.page_url = url;
            }
            return; // dropping `load` lets it proceed untouched
        }
        let page = self
            .find_tab_mut(id)
            .map(|t| t.page_url.clone())
            .or_else(|| req.referrer_url.as_ref().map(|u| u.as_str().to_owned()))
            .unwrap_or_default();
        let verdict = self.shield.check(&url, &page, kind);
        if let Verdict::Block { .. } = verdict {
            let host = tern_shield::site_key(&url);
            if let Some(tab) = self.find_tab_mut(id) {
                tab.blocked += 1;
                *tab.blocked_hosts.entry(host).or_default() += 1;
            }
            let response = WebResourceResponse::new(req.url.clone().into_url())
                .status_code(http::StatusCode::FORBIDDEN);
            load.intercept(response).cancel();
            if self.is_active_webview(id) {
                self.window.request_redraw();
            }
        }
    }

    fn apply_cosmetics(&mut self, id: WebViewId, page: &str, complete: bool) {
        if !complete {
            if let Some(css) = self.shield.cosmetic_css(page) {
                self.inject_style(id, "__tern_shield", &css);
            }
            return;
        }
        if self.shield.cosmetic_css(page).is_none() && self.shield.site_mode(page) == tern_shield::SiteMode::Allow {
            return;
        }
        let Some(webview) = self.find_tab_mut(id).and_then(|t| t.webview.clone()) else { return };
        let delegate = Rc::downgrade(&self.delegate);
        let page = page.to_owned();
        webview.evaluate_javascript(COLLECT_CLASSES_JS, move |result| {
            let Ok(JSValue::String(json)) = result else { return };
            let Ok((classes, ids)) = serde_json::from_str::<(Vec<String>, Vec<String>)>(&json) else { return };
            if let Some(d) = delegate.upgrade() {
                d.push(Event::CosmeticScan(id, page, classes, ids));
            }
        });
    }

    /// Find in page (Servo has no find API): search the active page's visible text nodes,
    /// case-insensitively, select the match and scroll it into view. `step` is 0 for a new or
    /// edited query (first match), 1 for next, -1 for previous. The "n/total" result is written
    /// to `out`. Matches spanning element boundaries are not found.
    pub fn find_in_page(&self, query: &str, step: i32, out: std::sync::Arc<std::sync::Mutex<Option<String>>>) {
        let Some(webview) = self.active_webview() else { return };
        let q = serde_json::to_string(query).unwrap_or_else(|_| "\"\"".into());
        let js = format!(
            r#"(() => {{
  const q = {q}, step = {step};
  const sel = getSelection();
  const s = window.__ternFind || (window.__ternFind = {{ q: null, i: -1, ranges: [] }});
  if (!q) {{ s.q = null; s.ranges = []; sel.removeAllRanges(); return '0/0'; }}
  if (s.q !== q || step === 0) {{
    const ranges = [], lq = q.toLocaleLowerCase();
    const skip = {{ SCRIPT: 1, STYLE: 1, NOSCRIPT: 1, TEMPLATE: 1, TEXTAREA: 1 }};
    const w = document.createTreeWalker(document.body || document.documentElement, NodeFilter.SHOW_TEXT,
      {{ acceptNode: n => n.parentElement && !skip[n.parentElement.tagName] ? 1 : 2 }});
    let n;
    while ((n = w.nextNode()) && ranges.length < 2000) {{
      const t = n.data.toLocaleLowerCase();
      for (let k = t.indexOf(lq); k !== -1; k = t.indexOf(lq, k + lq.length)) {{
        const r = document.createRange(); r.setStart(n, k); r.setEnd(n, k + q.length);
        const b = r.getBoundingClientRect();
        if (b.width || b.height) ranges.push(r);
      }}
    }}
    s.q = q; s.ranges = ranges; s.i = -1;
  }}
  const total = s.ranges.length;
  if (!total) {{ sel.removeAllRanges(); return '0/0'; }}
  s.i = step < 0 ? (s.i <= 0 ? total - 1 : s.i - 1) : (s.i + 1) % total;
  const r = s.ranges[s.i];
  sel.removeAllRanges(); sel.addRange(r);
  const el = r.startContainer.parentElement;
  if (el) el.scrollIntoView({{ block: 'center', inline: 'nearest' }});
  return (s.i + 1) + '/' + total;
}})()"#
        );
        webview.evaluate_javascript(&js, move |r| {
            let text = match r {
                Ok(servo::JSValue::String(s)) => s,
                _ => "0/0".to_owned(),
            };
            *out.lock().unwrap() = Some(text);
        });
    }

    /// Clear find-in-page state and the selection it made.
    pub fn end_find(&self) {
        if let Some(webview) = self.active_webview() {
            webview.evaluate_javascript("window.__ternFind && (window.__ternFind = null, getSelection().removeAllRanges())", |_| {});
        }
    }

    fn inject_style(&mut self, id: WebViewId, element_id: &str, css: &str) {
        let Some(webview) = self.find_tab_mut(id).and_then(|t| t.webview.clone()) else { return };
        let css = serde_json::to_string(css).unwrap_or_default();
        let script = format!(
            "(function(){{var s=document.getElementById('{element_id}');if(!s){{s=document.createElement('style');s.id='{element_id}';(document.head||document.documentElement).appendChild(s);}}s.textContent={css};}})()"
        );
        webview.evaluate_javascript(script, |_| {});
    }

    // ----- Housekeeping ----------------------------------------------------------------

    /// Periodic work: unload long-idle background tabs, persist session and stats.
    pub fn tick(&mut self) {
        self.ext_tick();
        let limit = self.settings.discard_after_minutes;
        if limit > 0 {
            let limit = Duration::from_secs(limit as u64 * 60);
            let active = self.active_webview().map(|w| w.id());
            for tab in self.spaces.iter_mut().flat_map(|w| w.tabs.iter_mut()) {
                let idle = tab.last_active.elapsed() > limit;
                if idle && tab.webview.as_ref().is_some_and(|w| Some(w.id()) != active) && !tab.is_loading() {
                    tab.webview = None; // Servo tears down the pipeline and frees its memory.
                    tab.favicon = None;
                }
            }
        }
        if self.session_dirty && self.last_session_save.elapsed() > Duration::from_secs(5) {
            self.save_session();
        }
        if self.shield.stats().dirty && self.last_stats_save.elapsed() > Duration::from_secs(15) {
            self.shield.save_stats();
            self.last_stats_save = Instant::now();
        }
    }

    /// Unload one background tab now (tab context menu action).
    pub fn discard_tab(&mut self, index: usize) {
        let active = self.space().active;
        if index != active {
            if let Some(tab) = self.space_mut().tabs.get_mut(index) {
                tab.webview = None;
            }
        }
    }

    pub fn save_session(&mut self) {
        self.session_dirty = false;
        self.last_session_save = Instant::now();
        if self.private {
            return;
        }
        let size = self.window.inner_size().to_logical::<f64>(self.window.scale_factor());
        let session = Session {
            active_workspace: self.active_space,
            window_size: Some((size.width, size.height)),
            workspaces: self
                .spaces
                .iter()
                .map(|ws| SessionWorkspace {
                    name: ws.name.clone(),
                    accent: ws.accent,
                    active_tab: ws.active,
                    tabs: ws
                        .tabs
                        .iter()
                        .map(|t| SessionTab { url: t.url.clone(), title: t.title.clone(), pinned: false })
                        .collect(),
                })
                .collect(),
        };
        self.profile.save_session(&session);
    }

    pub fn shutdown(&mut self) {
        self.ext_shutdown();
        // Stop transfers but keep their partial files, so the next session can resume them.
        self.downloads.shutdown();
        self.downloads.wait_idle(Duration::from_secs(2));
        self.poll_downloads();
        self.save_session();
        self.shield.save_stats();
        self.controls.clear();
        for ws in &mut self.spaces {
            for tab in &mut ws.tabs {
                tab.webview = None;
            }
        }
    }

    pub fn live_webviews(&self) -> usize {
        self.spaces.iter().flat_map(|w| w.tabs.iter()).filter(|t| t.webview.is_some()).count()
    }
}

/// Where downloads go: the user's choice, else the system Downloads folder, else ~/Downloads.
pub fn download_dir(settings: &Settings) -> PathBuf {
    settings
        .download_dir
        .as_deref()
        .filter(|d| !d.trim().is_empty())
        .map(PathBuf::from)
        .or_else(dirs::download_dir)
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_else(std::env::temp_dir).join("Downloads"))
}

/// Open a finished download with the default application.
pub fn open_path(path: &Path) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(path).spawn();
    #[cfg(not(target_os = "macos"))]
    let _ = std::process::Command::new("xdg-open").arg(path).spawn();
}

/// Show a download in the file manager (selected, on macOS).
pub fn reveal_path(path: &Path) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg("-R").arg(path).spawn();
    #[cfg(not(target_os = "macos"))]
    if let Some(dir) = path.parent() {
        let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
    }
}

fn download_to_record(d: &Download) -> DownloadRecord {
    DownloadRecord {
        id: d.id,
        url: d.request.url.clone(),
        filename: d.filename.clone(),
        path: d.path.as_ref().map(|p| p.to_string_lossy().into_owned()),
        mime: d.mime.clone(),
        total_bytes: d.total.map(|t| t as i64),
        received_bytes: d.received as i64,
        state: d.state.as_str().to_owned(),
        error: d.error.clone(),
        started: d.started,
        finished: d.finished,
    }
}

fn record_to_download(r: DownloadRecord) -> Download {
    Download::from_history(
        r.id,
        r.url,
        r.filename,
        r.path.map(PathBuf::from),
        r.mime,
        r.received_bytes.max(0) as u64,
        r.total_bytes.map(|t| t.max(0) as u64),
        DownloadState::parse(&r.state),
        r.error,
        r.started,
        r.finished,
    )
}

const COLLECT_CLASSES_JS: &str = r#"(function(){
  var c=new Set(), i=new Set(), n=0;
  var els=document.querySelectorAll('[class],[id]');
  for (var k=0;k<els.length && n<4000;k++){var e=els[k]; if(e.id){i.add(e.id);n++;}
    if(e.classList){for(var j=0;j<e.classList.length;j++){c.add(e.classList[j]);n++;}}}
  return JSON.stringify([Array.from(c), Array.from(i)]);
})()"#;

pub(crate) fn resource_type(req: &servo::WebResourceRequest) -> ResourceType {
    let dest = format!("{:?}", req.destination);
    match dest.as_str() {
        "Document" if req.is_for_main_frame => ResourceType::Document,
        "Document" | "Frame" | "IFrame" => ResourceType::Subdocument,
        "Script" | "Worker" | "SharedWorker" | "ServiceWorker" | "AudioWorklet" | "PaintWorklet" | "Xslt" => {
            ResourceType::Script
        },
        "Style" => ResourceType::Stylesheet,
        "Image" => ResourceType::Image,
        "Font" => ResourceType::Font,
        "Audio" | "Video" | "Track" => ResourceType::Media,
        "Report" => ResourceType::Ping,
        "None" | "Json" | "Manifest" | "Text" => ResourceType::Xhr,
        "Object" | "Embed" => ResourceType::Other,
        _ => ResourceType::Other,
    }
}
