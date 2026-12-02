//! A tiny scripted driver for end-to-end tests (`TERN_TEST_SCRIPT=path tern ...`).
//!
//! One command per line:
//!   wait <seconds> | go <url> | newtab [url] | tab <index> | back | forward | reload
//!   close | panel shield|library|settings|none | protection off|standard|aggressive
//!   site-mode default|strict|allow | workspace new|<index> | report <path> | quit
//!   download <url> | download-dir <path> | js <script> (run in the active page)
//!   panel downloads | screenshot <path.ppm> | eval <js> (prints `tern-eval: <result>`)
//!   waitfor <seconds> <js> (poll until the expression is true, or give up after <seconds>)
//!   click <css selector> (a real mouse click through Servo's input path: user activation)
//!   auth <user> <pass> | auth cancel (answer the active tab's HTTP authentication prompt)
//!   clear-data [history] [site] [cache] (what the "Clear browsing data" sheet does, all time)
//!   type <text> (real key events into the focused page element) | key <Enter|Tab|Escape|Backspace|ArrowDown|...>
//!   find <text> | find-next | find-prev (find in page; prints `tern-find: n/total`)
//!   color #rrggbb | color cancel (answer the active tab's <input type=color> picker)
//!   permission allow|block|dismiss [once] (answer the active tab's permission sheet; `once`
//!   unticks "Remember for this site") | permission-revoke <origin> <name> (Settings "Reset")
//!
//! It drives the same code paths as the UI, so it exercises real navigation and blocking.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use tern_shield::{Protection, SiteMode};

use crate::browser::Browser;
use crate::ui::{Panel, UiState};

pub struct Script {
    steps: VecDeque<String>,
    resume_at: Instant,
    started: Instant,
    pub acted: bool,
    /// `waitfor`: (expression, deadline, state: 0 idle, 1 in flight, 2 satisfied).
    poll: Option<(String, Instant, Arc<AtomicU8>)>,
    /// `click`: element centre in CSS px, filled by an async evaluation ("" = not found).
    click: Option<(Arc<std::sync::Mutex<Option<String>>>, Instant)>,
    find_query: String,
}

pub enum Step {
    Continue,
    Quit,
}

impl Script {
    pub fn from_env() -> Option<Self> {
        let path = std::env::var_os("TERN_TEST_SCRIPT")?;
        let text = std::fs::read_to_string(path).ok()?;
        let steps = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_owned)
            .collect();
        Some(Self { steps, resume_at: Instant::now(), started: Instant::now(), acted: false, poll: None, click: None, find_query: String::new() })
    }

    pub fn next_wake(&self) -> Option<Instant> {
        (!self.steps.is_empty()).then_some(self.resume_at)
    }

    pub fn run(&mut self, browser: &mut Browser, ui: &mut UiState) -> Step {
        self.acted = false;
        while Instant::now() >= self.resume_at {
            if let Some((slot, deadline)) = &self.click {
                let got = slot.lock().unwrap().take();
                match got {
                    Some(xy) => {
                        self.click = None;
                        let parsed = xy.split_once(',').and_then(|(x, y)| Some((x.parse::<f32>().ok()?, y.parse::<f32>().ok()?)));
                        if parsed.is_some() {
                            browser.last_gesture = Some(Instant::now());
                        }
                        match (parsed, browser.active_webview()) {
                            (Some((x, y)), Some(webview)) => {
                                use servo::{InputEvent, MouseButton, MouseButtonAction, MouseButtonEvent, MouseMoveEvent, WebViewPoint};
                                let at = WebViewPoint::Page(euclid::Point2D::new(x, y));
                                webview.notify_input_event(InputEvent::MouseMove(MouseMoveEvent::new(at)));
                                webview.notify_input_event(InputEvent::MouseButton(MouseButtonEvent::new(MouseButtonAction::Down, MouseButton::Primary, at)));
                                webview.notify_input_event(InputEvent::MouseButton(MouseButtonEvent::new(MouseButtonAction::Up, MouseButton::Primary, at)));
                            },
                            _ => eprintln!("tern-script: click target not found"),
                        }
                    },
                    None if Instant::now() >= *deadline => {
                        eprintln!("tern-script: click timed out");
                        self.click = None;
                    },
                    None => {
                        self.resume_at = Instant::now() + Duration::from_millis(50);
                        return Step::Continue;
                    },
                }
                continue;
            }
            if let Some((code, deadline, state)) = &self.poll {
                let done = state.load(Ordering::SeqCst) == 2;
                if done || Instant::now() >= *deadline {
                    if !done {
                        eprintln!("tern-script: waitfor timed out: {code}");
                    }
                    self.poll = None;
                } else {
                    if state.compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                        match browser.active_webview() {
                            Some(webview) => {
                                let state = state.clone();
                                webview.evaluate_javascript(code, move |r| {
                                    let ok = matches!(r, Ok(servo::JSValue::Boolean(true)));
                                    state.store(if ok { 2 } else { 0 }, Ordering::SeqCst);
                                });
                            },
                            None => state.store(0, Ordering::SeqCst),
                        }
                    }
                    self.resume_at = Instant::now() + Duration::from_millis(100);
                    return Step::Continue;
                }
            }
            let Some(line) = self.steps.pop_front() else { return Step::Continue };
            self.acted = true;
            eprintln!("tern-script [{:>6} ms]: {line}", self.started.elapsed().as_millis());
            let (cmd, arg) = line.split_once(' ').map(|(c, a)| (c, a.trim())).unwrap_or((line.as_str(), ""));
            match cmd {
                "wait" => self.resume_at = Instant::now() + Duration::from_secs_f32(arg.parse().unwrap_or(1.0)),
                "waitfor" => {
                    let (secs, code) = arg.split_once(' ').unwrap_or(("10", arg));
                    let deadline = Instant::now() + Duration::from_secs_f32(secs.parse().unwrap_or(10.0));
                    self.poll = Some((code.to_owned(), deadline, Arc::new(AtomicU8::new(0))));
                },
                "click" => {
                    let slot = Arc::new(std::sync::Mutex::new(None));
                    if let Some(webview) = browser.active_webview() {
                        let sel = serde_json::to_string(arg).unwrap_or_default();
                        let js = format!(
                            // First match that is rendered (like a user would click), else the first match.
                            "(() => {{ const all = [...document.querySelectorAll({sel})]; \
                             const e = all.find(x => {{ const r = x.getBoundingClientRect(); return r.width > 0 && r.height > 0 && getComputedStyle(x).visibility !== 'hidden'; }}) || all[0]; \
                             if (!e) return ''; e.scrollIntoView({{block: 'center'}}); \
                             const r = e.getBoundingClientRect(); return (r.left + r.width / 2) + ',' + (r.top + r.height / 2); }})()"
                        );
                        let s2 = slot.clone();
                        webview.evaluate_javascript(&js, move |r| {
                            let v = match r { Ok(servo::JSValue::String(s)) => s, _ => String::new() };
                            *s2.lock().unwrap() = Some(v);
                        });
                    }
                    self.click = Some((slot, Instant::now() + Duration::from_secs(5)));
                },
                "go" => {
                    if let Some(u) = browser.resolve_input(arg) {
                        browser.navigate(u);
                    }
                },
                "newtab" => {
                    let url = if arg.is_empty() { None } else { browser.resolve_input(arg) };
                    browser.open_tab(url, true);
                },
                "tab" => browser.activate(browser.active_space, arg.parse().unwrap_or(0)),
                "back" => browser.go_back(),
                "forward" => browser.go_forward(),
                "reload" => browser.reload(),
                "close" => {
                    let i = browser.space().active;
                    browser.close_tab(i);
                },
                "panel" => {
                    ui.panel = match arg {
                        "shield" => Some(Panel::Shield),
                        "library" => Some(Panel::Library),
                        "settings" => Some(Panel::Settings),
                        "media" => Some(Panel::Media),
                        "downloads" => Some(Panel::Downloads),
                        "extensions" => Some(Panel::Extensions),
                        _ => None,
                    }
                },
                "protection" => browser.shield.set_protection(match arg {
                    "off" => Protection::Off,
                    "aggressive" => Protection::Aggressive,
                    _ => Protection::Standard,
                }),
                "site-mode" => {
                    let page = browser.active_tab().map(|t| t.page_url.clone()).unwrap_or_default();
                    let mode = match arg {
                        "allow" => SiteMode::Allow,
                        "strict" => SiteMode::Strict,
                        _ => SiteMode::Default,
                    };
                    browser.shield.set_site_mode(&page, mode);
                },
                "workspace" => {
                    if arg == "new" {
                        browser.add_workspace();
                    } else {
                        browser.switch_workspace(arg.parse().unwrap_or(0));
                    }
                },
                "theme" => {
                    browser.settings.theme = match arg {
                        "dark" => tern_store::ThemePreference::Dark,
                        "light" => tern_store::ThemePreference::Light,
                        _ => tern_store::ThemePreference::System,
                    };
                    ui.requests.push(crate::ui::UiRequest::ThemeChanged);
                },
                "report" => write_report(browser, arg),
                "clear-data" => {
                    let has = |w: &str| arg.split_whitespace().any(|a| a == w);
                    let msg = browser.clear_browsing_data(has("history").then_some(0), has("site"), has("cache"));
                    eprintln!("tern-script: {msg}");
                },
                "type" | "key" => {
                    use servo::{Code, InputEvent, Key, KeyState, KeyboardEvent, Location, Modifiers, NamedKey};
                    browser.last_gesture = Some(Instant::now());
                    // Key plus physical code, like a real keyboard (pages read keyCode/code).
                    let char_code = |c: char| -> Code {
                        match c.to_ascii_lowercase() {
                            'a'..='z' => format!("Key{}", c.to_ascii_uppercase()).parse().unwrap_or(Code::Unidentified),
                            '0'..='9' => format!("Digit{c}").parse().unwrap_or(Code::Unidentified),
                            ' ' => Code::Space,
                            _ => Code::Unidentified,
                        }
                    };
                    let keys: Vec<(Key, Code, Modifiers)> = if cmd == "type" {
                        arg.chars()
                            .map(|c| {
                                let mods = if c.is_ascii_uppercase() { Modifiers::SHIFT } else { Modifiers::empty() };
                                (Key::Character(c.to_string()), char_code(c), mods)
                            })
                            .collect()
                    } else {
                        let (key, code) = match arg {
                            "Enter" => (Key::Named(NamedKey::Enter), Code::Enter),
                            "Tab" => (Key::Named(NamedKey::Tab), Code::Tab),
                            "Escape" => (Key::Named(NamedKey::Escape), Code::Escape),
                            "Backspace" => (Key::Named(NamedKey::Backspace), Code::Backspace),
                            "ArrowDown" => (Key::Named(NamedKey::ArrowDown), Code::ArrowDown),
                            "ArrowUp" => (Key::Named(NamedKey::ArrowUp), Code::ArrowUp),
                            other => (Key::Character(other.to_owned()), other.chars().next().map(char_code).unwrap_or(Code::Unidentified)),
                        };
                        vec![(key, code, Modifiers::empty())]
                    };
                    if let Some(webview) = browser.active_webview() {
                        for (key, code, mods) in keys {
                            for state in [KeyState::Down, KeyState::Up] {
                                webview.notify_input_event(InputEvent::Keyboard(KeyboardEvent::new_without_event(
                                    state, key.clone(), code, Location::Standard, mods, false, false,
                                )));
                            }
                        }
                    }
                },
                "find" | "find-next" | "find-prev" => {
                    let step = match cmd { "find" => 0, "find-next" => 1, _ => -1 };
                    let query = if cmd == "find" { arg.to_owned() } else { self.find_query.clone() };
                    self.find_query = query.clone();
                    let out: std::sync::Arc<std::sync::Mutex<Option<String>>> = Default::default();
                    let o2 = out.clone();
                    browser.find_in_page(&query, step, out);
                    std::thread::spawn(move || {
                        for _ in 0..50 {
                            if let Some(r) = o2.lock().unwrap().take() {
                                eprintln!("tern-find: {r}");
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(20));
                        }
                    });
                },
                "color" => {
                    let id = browser.active_webview().map(|w| w.id());
                    let index = browser.controls.iter().position(|c| {
                        Some(c.webview) == id && matches!(c.control, servo::EmbedderControl::ColorPicker(_))
                    });
                    eprintln!("tern-script: color picker pending: {}", index.is_some());
                    if let Some(index) = index {
                        if let servo::EmbedderControl::ColorPicker(mut picker) = browser.controls.remove(index).control {
                            let hex = arg.trim_start_matches('#');
                            let rgb = (hex.len() == 6)
                                .then(|| u32::from_str_radix(hex, 16).ok())
                                .flatten()
                                .map(|v| servo::RgbColor { red: (v >> 16) as u8, green: (v >> 8) as u8, blue: v as u8 });
                            picker.select(rgb);
                            picker.submit();
                        }
                    }
                },
                "permission" => {
                    if let Some(id) = browser.active_webview().map(|w| w.id()) {
                        let mut words = arg.split_whitespace();
                        let allow = match words.next() {
                            Some("allow") => Some(true),
                            Some("block") => Some(false),
                            _ => None,
                        };
                        let remember = words.next() != Some("once");
                        let pending = browser.permission_prompts.iter().find(|p| p.webview == id).map(|p| format!("{} {}", p.key, p.origin));
                        eprintln!("tern-script: permission prompt pending: {}", pending.as_deref().unwrap_or("none"));
                        browser.answer_permission(id, allow, remember);
                    }
                },
                // memory-report <path>: Servo's memory reporters (all processes) as JSON.
                "memory-report" => {
                    let path = arg.to_owned();
                    if let Ok(callback) = servo::GenericCallback::new(move |result: Result<servo::profile_traits::mem::MemoryReportResult, _>| {
                        if let Ok(report) = result {
                            let _ = std::fs::write(&path, serde_json::to_string(&report).unwrap_or_default());
                        }
                    }) {
                        browser.servo.create_memory_report(callback);
                    }
                },
                // third-party-cookies allow <page url> | reset: per-site exception (in memory).
                "third-party-cookies" => {
                    match arg.split_once(' ') {
                        Some(("allow", url)) => {
                            if let Some(site) = crate::browser::Browser::cookie_site(url.trim()) {
                                browser.settings.third_party_cookie_sites.push(site);
                            }
                        },
                        _ => browser.settings.third_party_cookie_sites.clear(),
                    }
                    browser.apply_cookie_policy();
                },
                "permission-revoke" => {
                    if let Some((origin, name)) = arg.split_once(' ') {
                        browser.revoke_permission(origin.trim(), name.trim());
                    }
                },
                "auth" => {
                    if let Some(id) = browser.active_webview().map(|w| w.id()) {
                        let creds = arg.split_once(' ').map(|(u, p)| (u.to_owned(), p.to_owned()));
                        let pending = browser.auth.iter().any(|a| a.webview == id);
                        eprintln!("tern-script: auth prompt pending: {pending}");
                        browser.answer_auth(id, if arg == "cancel" { None } else { creds });
                    }
                },
                "eval" => {
                    // Run JavaScript in the page and print the (string) result.
                    if let Some(webview) = browser.active_webview() {
                        let code = arg.to_owned();
                        webview.evaluate_javascript(&code, move |result| match result {
                            Ok(servo::JSValue::String(s)) => eprintln!("tern-eval: {s}"),
                            Ok(other) => eprintln!("tern-eval: {other:?}"),
                            Err(e) => eprintln!("tern-eval: error {e:?}"),
                        });
                    }
                },
                "download" => browser.start_download(tern_downloads::Request { url: arg.to_owned(), ..Default::default() }),
                "download-dir" => browser.set_download_dir(Some(arg.to_owned())),
                "js" => {
                    if let Some(webview) = browser.active_webview() {
                        webview.evaluate_javascript(arg, |r| {
                            if let Err(e) = r {
                                eprintln!("tern-script: js error: {e:?}");
                            }
                        });
                    }
                },
                "screenshot-now" => {
                    // The frame on screen right now ("screenshot" waits for the page to settle,
                    // which a running animation never does).
                    use servo::RenderingContext;
                    let size = browser.offscreen.size();
                    let rect = servo::DeviceIntRect::from_size(servo::DeviceIntSize::new(size.width as i32, size.height as i32));
                    if let Some(img) = browser.offscreen.read_to_image(rect) {
                        let (w, h) = (img.width(), img.height());
                        let mut out = format!("P6\n# scale={}\n{w} {h}\n255\n", browser.scale).into_bytes();
                        out.extend(img.pixels().flat_map(|p| [p[0], p[1], p[2]]));
                        let _ = std::fs::write(arg, out);
                    }
                },
                "screenshot" => {
                    // Reads pixels straight from Servo's compositor (works with the display off).
                    if let Some(webview) = browser.active_webview() {
                        let path = arg.to_owned();
                        let scale = browser.scale;
                        webview.take_screenshot(None, move |result| match result {
                            Ok(img) => {
                                let (w, h) = (img.width(), img.height());
                                let mut out = format!("P6\n# scale={scale}\n{w} {h}\n255\n").into_bytes();
                                for px in img.as_raw().chunks_exact(4) {
                                    out.extend_from_slice(&px[..3]);
                                }
                                let _ = std::fs::write(&path, out);
                            },
                            Err(e) => eprintln!("tern-script: screenshot failed: {e:?}"),
                        });
                    }
                },
                // Extensions: ext-install <path> | ext-consent yes|no | ext-action <name|id>
                // ext-menu <name|id> <item> | ext-enable/ext-disable/ext-remove <name|id>
                // ext-popup-js <code> | ext-popup-close
                "ext-install" => {
                    if let Err(e) = browser.ext_prepare_install(std::path::Path::new(arg)) {
                        eprintln!("tern-script: ext-install failed: {e}");
                    }
                },
                "ext-consent" => browser.ext_answer_prompt(arg == "yes"),
                "ext-action" => match browser.ext_by_name(arg) {
                    Some(id) => browser.ext_action_clicked(&id),
                    None => eprintln!("tern-script: no extension {arg}"),
                },
                "ext-menu" => {
                    let (name, item) = arg.split_once(' ').unwrap_or((arg, ""));
                    if let Some(id) = browser.ext_by_name(name) {
                        let page = browser.active_tab().map(|t| t.url.clone()).unwrap_or_default();
                        let target = crate::extensions::MenuTarget { page_url: page, ..Default::default() };
                        browser.ext_menu_clicked(&id, item, &target);
                    }
                },
                "ext-enable" | "ext-disable" | "ext-remove" => {
                    if let Some(id) = browser.ext_by_name(arg) {
                        match cmd {
                            "ext-enable" => browser.ext_set_enabled(&id, true),
                            "ext-disable" => browser.ext_set_enabled(&id, false),
                            _ => browser.ext_uninstall(&id),
                        }
                    }
                },
                "ext-popup-js" => browser.ext_popup_eval(arg),
                "ext-popup-close" => browser.ext_close_popup(),
                "quit" => return Step::Quit,
                other => eprintln!("tern-script: unknown command {other}"),
            }
        }
        Step::Continue
    }
}

fn write_report(browser: &Browser, path: &str) {
    let stats = browser.shield.stats();
    let tabs: Vec<_> = browser
        .spaces
        .iter()
        .enumerate()
        .flat_map(|(wi, ws)| {
            ws.tabs.iter().map(move |t| {
                serde_json::json!({
                    "workspace": wi,
                    "url": t.url,
                    "title": t.title,
                    "loading": t.is_loading(),
                    "live": t.webview.is_some(),
                    "blocked": t.blocked,
                    "blocked_hosts": t.blocked_hosts,
                    "crashed": t.crashed,
                })
            })
        })
        .collect();
    let report = serde_json::json!({
        "active_workspace": browser.active_space,
        "active_tab": browser.space().active,
        "tabs": tabs,
        "live_webviews": browser.live_webviews(),
        "auth_pending": browser.auth.iter().map(|a| a.request.url().to_string()).collect::<Vec<_>>(),
        "permission_prompts": browser.permission_prompts.iter().map(|p| serde_json::json!({
            "origin": p.origin,
            "top_origin": p.top_origin,
            "name": p.key,
            "blocking": !p.request.is_non_blocking(),
        })).collect::<Vec<_>>(),
        "site_permissions": browser.profile.site_permissions().unwrap_or_default().iter().map(|e| serde_json::json!({
            "origin": e.origin, "name": e.permission, "allow": e.allow,
        })).collect::<Vec<_>>(),
        "notifications": browser.notifications_shown.iter().map(|(site, title)| serde_json::json!({"site": site, "title": title})).collect::<Vec<_>>(),
        "shield": {
            "session_checked": stats.session_checked,
            "session_blocked": stats.session_blocked,
            "total_blocked": stats.total_blocked,
            "top_hosts": stats.top_hosts(10),
            "engine": {
                "rule_lines": browser.shield.engine_info().rule_lines,
                "from_cache": browser.shield.engine_info().from_cache,
                "build_ms": browser.shield.engine_info().build_ms,
            }
        },
        "downloads": browser.downloads.items().map(|d| serde_json::json!({
            "id": d.id,
            "url": d.request.url,
            "filename": d.filename,
            "path": d.path,
            "state": d.state.as_str(),
            "received": d.received,
            "total": d.total,
            "error": d.error,
        })).collect::<Vec<_>>(),
        "download_dir": browser.downloads.dir(),
        "rss_bytes": rss_bytes(),
        "media": tern_media::relay::snapshot_all(),
        "extensions": browser.ext_report(),
    });
    let _ = std::fs::write(path, serde_json::to_string_pretty(&report).unwrap_or_default());
}

/// Resident memory of this process (macOS/Linux via `ps`, good enough for test reports).
fn rss_bytes() -> u64 {
    std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|kb| kb * 1024)
        .unwrap_or(0)
}
