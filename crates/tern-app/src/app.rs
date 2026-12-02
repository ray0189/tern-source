//! The winit application: window, GL contexts, event routing and the frame loop.

use std::rc::Rc;
use std::time::{Duration, Instant};

use dpi::{PhysicalPosition, PhysicalSize};
use egui_glow::EguiGlow;
use euclid::Point2D;
use servo::{
    InputEvent, MouseButton as SMouseButton, MouseButtonAction, MouseButtonEvent, MouseLeftViewportEvent,
    MouseMoveEvent, Preferences, RenderingContext, ServoBuilder, WebViewPoint, WheelDelta, WheelEvent, WheelMode,
    WindowRenderingContext,
};
use tern_shield::{BuiltEngine, Shield, ShieldPaths};
use tern_store::{Profile, ThemePreference};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use winit::window::{CursorIcon, Window, WindowId};

use crate::Options;
use crate::browser::Browser;
use crate::input;
use crate::lists;
use crate::ui::{self, Panel, UiRequest, UiState};

const TICK: Duration = Duration::from_secs(10);

pub enum AppEvent {
    /// Servo has work to do.
    Wake,
    /// egui asked for a repaint after a delay.
    Repaint(Duration),
    ListsDownloaded(Vec<(&'static str, Result<String, String>)>),
    EngineBuilt(Box<BuiltEngine>),
    /// A download worker has progress to report.
    Downloads,
}

#[derive(Clone)]
struct Waker(EventLoopProxy<AppEvent>);

impl servo::EventLoopWaker for Waker {
    fn clone_box(&self) -> Box<dyn servo::EventLoopWaker> {
        Box::new(self.clone())
    }
    fn wake(&self) {
        let _ = self.0.send_event(AppEvent::Wake);
    }
}

struct Running {
    window: Rc<Window>,
    browser: Browser,
    gui: EguiGlow,
    ui: UiState,
    mods: ModifiersState,
    mouse: Option<PhysicalPosition<f64>>,
    mouse_in_content: bool,
    next_repaint: Option<Instant>,
    next_tick: Instant,
    started: Instant,
    first_frame_logged: bool,
    script: Option<crate::automation::Script>,
    perf: Option<(Instant, [u32; 4])>,
    /// Mouse-wheel smooth scrolling: pixels still to deliver and when we last delivered.
    smooth_scroll: Option<SmoothScroll>,
    /// An input-method composition (accent, dead key, CJK) is in progress in the page.
    composing: bool,
}

/// Wheel notches arrive as whole lines; browsers animate them instead of jumping. The remaining
/// distance is delivered as pixel deltas that decay exponentially (~100 ms to settle).
struct SmoothScroll {
    remaining_x: f64,
    remaining_y: f64,
    last: Instant,
    point: Point2D<f32, servo::DevicePixel>,
}

/// Pixels per wheel line (same as Servo's own examples).
const WHEEL_LINE_PX: f64 = 76.0;
/// Smooth-scroll time constant: ~95% of a notch is delivered within 3 * TAU.
const SMOOTH_SCROLL_TAU: f64 = 0.035;

pub struct App {
    proxy: EventLoopProxy<AppEvent>,
    options: Options,
    state: Option<Running>,
}

impl App {
    pub fn new(event_loop: &EventLoop<AppEvent>, options: Options) -> Self {
        Self { proxy: event_loop.create_proxy(), options, state: None }
    }

    fn start(&mut self, event_loop: &ActiveEventLoop) {
        let started = Instant::now();
        let private = self.options.private;

        // Profile first: the session tells us how big to make the window.
        let profile = if private {
            Profile::ephemeral().expect("in-memory profile")
        } else {
            Profile::open(&self.options.profile_dir).unwrap_or_else(|e| {
                eprintln!("tern: could not open profile ({e}); using a temporary one");
                Profile::ephemeral().expect("in-memory profile")
            })
        };
        let size = profile.load_session().and_then(|s| s.window_size).unwrap_or((1280.0, 820.0));

        let mut attrs = Window::default_attributes()
            .with_title(if private { "Tern — Private" } else { "Tern" })
            .with_inner_size(winit::dpi::LogicalSize::new(size.0.max(640.0), size.1.max(420.0)))
            .with_min_inner_size(winit::dpi::LogicalSize::new(560.0, 380.0));
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::WindowAttributesExtMacOS;
            attrs = attrs
                .with_titlebar_transparent(true)
                .with_fullsize_content_view(true)
                .with_title_hidden(true);
        }
        let window = Rc::new(event_loop.create_window(attrs).expect("create window"));

        let display = event_loop.display_handle().expect("display handle");
        let handle = window.window_handle().expect("window handle");
        let window_ctx = Rc::new(
            WindowRenderingContext::new(display, handle, window.inner_size()).expect("create GL context"),
        );
        window_ctx.make_current().expect("make GL context current");
        let offscreen = Rc::new(window_ctx.offscreen_context(window.inner_size()));

        let mut opts = servo::Opts::default();
        // Process isolation: each content event loop (and its media players) runs in a child
        // `tern --content-process` process. The browser process keeps networking, the
        // compositor and the UI.
        let settings = profile.load_settings();
        opts.multiprocess = self.options.multiprocess.unwrap_or(settings.multiprocess);
        // Servo's own sandbox (gaol) is compiled out on ARM and panics on Apple Silicon, so it
        // stays off. Instead every content process confines itself with Tern's Seatbelt profile
        // (tern-sandbox) first thing in `main`, and exits rather than run unconfined.
        opts.sandbox = false;
        let sandboxed = opts.multiprocess && self.options.sandbox;
        if sandboxed {
            // Inherited by content processes spawned by Servo.
            unsafe { std::env::set_var(tern_sandbox::ENV, "1") };
            tern_sandbox::clean_stale_scratch_dirs();
        } else {
            unsafe { std::env::remove_var(tern_sandbox::ENV) };
        }
        eprintln!(
            "tern: {}",
            match (opts.multiprocess, sandboxed) {
                (true, true) => "multiprocess, content processes sandboxed (Seatbelt)",
                (true, false) => "multiprocess, content processes NOT sandboxed (--no-sandbox)",
                _ => "single process: web content is NOT sandboxed (use multiprocess mode)",
            }
        );

        // Zero-copy video: hand Servo's CGL context to the media backend so GStreamer can share
        // decoded textures with WebRender (must happen before Servo is built). The context is a
        // raw handle that only means something in this process; Servo serialises it into every
        // content process, where media players live in multiprocess mode. So GL video is only
        // enabled in single-process mode; multiprocess video uses Servo's shared-memory path.
        let gl_media = if opts.multiprocess {
            // Content processes (sandboxed, no GL) send decoded YUV frames; this process
            // converts them on the GPU, in WebRender's share group.
            if setup_remote_video(&window_ctx) {
                unsafe { std::env::set_var("TERN_REMOTE_VIDEO", "1") };
            } else {
                unsafe { std::env::remove_var("TERN_REMOTE_VIDEO") };
                eprintln!("tern: remote GPU video unavailable; content processes convert video on the CPU");
            }
            false
        } else {
            setup_gl_accelerated_media(&window_ctx)
        };
        if !private {
            let dir = self.options.profile_dir.join("engine");
            let _ = std::fs::create_dir_all(&dir);
            opts.config_dir = Some(dir);
        } else {
            // Never let Servo pick an unmanaged temp dir for private data (see private_data).
            opts.config_dir = crate::private_data::create();
        }
        let mut prefs = crate::engine_prefs::tern_preferences();
        prefs.media_glvideo_enabled = gl_media && std::env::var_os("TERN_NO_GL_VIDEO").is_none();
        // Extensions: chrome-extension:// files and the tern-ext:// bridge (see extensions.rs).
        let ext_served = crate::ext_protocol::SharedServed::default();
        let mut protocols = servo::protocol_handler::ProtocolRegistry::default();
        let _ = protocols.register(tern_extensions::SCHEME, crate::ext_protocol::ExtensionProtocol(ext_served.clone()));
        let _ = protocols.register(tern_extensions::BRIDGE_SCHEME, crate::ext_protocol::BridgeProtocol);
        let servo = ServoBuilder::default()
            .protocol_registry(protocols)
            .opts(opts)
            .preferences(prefs)
            .event_loop_waker(Box::new(Waker(self.proxy.clone())))
            .build();
        servo.setup_logging();
        // Servo initialised GStreamer while building; attach Tern's media telemetry tracer.
        if tern_media::install() {
            eprintln!("tern: media backend GStreamer {} (telemetry on)", tern_media::gstreamer_version());
        }

        // Shield: private windows share the user's filter configuration but keep stats in memory.
        let shield_dir = self.options.profile_dir.join("shield");
        let shield = if private {
            let config = Shield::open(ShieldPaths::new(&shield_dir)).config().clone();
            Shield::in_memory(config)
        } else {
            Shield::open(ShieldPaths::new(&shield_dir))
        };
        eprintln!(
            "tern: shield ready in {} ms (cache: {}, {} rule lines)",
            shield.engine_info().build_ms,
            shield.engine_info().from_cache,
            shield.engine_info().rule_lines
        );

        let mut shield = shield;
        shield.set_auto_rebuild(false);
        let download_proxy = std::sync::Mutex::new(self.proxy.clone());
        let download_waker: tern_downloads::Waker = std::sync::Arc::new(move || {
            let _ = download_proxy.lock().map(|p| p.send_event(AppEvent::Downloads));
        });
        let mut browser =
            Browser::new(window.clone(), servo, window_ctx.clone(), offscreen, shield, profile, private, download_waker);

        browser.init_extensions(ext_served);
        browser.apply_cookie_policy();

        let mut gui = EguiGlow::new(event_loop, window_ctx.glow_gl_api(), None, None, false);
        let proxy = self.proxy.clone();
        gui.egui_ctx.set_request_repaint_callback(move |info| {
            let _ = proxy.send_event(AppEvent::Repaint(info.delay));
        });
        gui.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        crate::ui::install_system_fonts(&gui.egui_ctx);
        ui::install_fonts(&gui.egui_ctx);

        let dark = resolve_dark(browser.settings.theme, window.theme());
        browser.set_theme_dark(dark);
        let mut ui = UiState::new(dark, private);

        browser.restore(&self.options.urls);
        if browser.active_tab().is_some_and(|t| t.is_start_page()) {
            ui.focus_omnibox = true;
        }

        // Refresh filter lists in the background (never in private windows).
        if !private {
            let stale = browser.shield.lists_needing_update(lists::MAX_LIST_AGE);
            if !stale.is_empty() {
                ui.lists_busy = true;
                ui.lists_status = format!("Updating {} filter lists…", stale.len());
                lists::spawn_download(self.proxy.clone(), stale);
            }
        }

        eprintln!("tern: window + engine up in {} ms", started.elapsed().as_millis());
        self.state = Some(Running {
            window,
            browser,
            gui,
            ui,
            mods: ModifiersState::empty(),
            mouse: None,
            mouse_in_content: false,
            next_repaint: None,
            next_tick: Instant::now() + TICK,
            started,
            first_frame_logged: false,
            script: crate::automation::Script::from_env(),
            perf: std::env::var_os("TERN_PERF").map(|_| (Instant::now(), [0; 4])),
            smooth_scroll: None,
            composing: false,
        });
    }
}

#[cfg(target_os = "macos")]
fn setup_gl_accelerated_media(window_ctx: &WindowRenderingContext) -> bool {
    use servo::{MediaGlApi, MediaGlContext, MediaNativeDisplay, Servo};
    if std::env::var_os("TERN_NO_GL_VIDEO").is_some() {
        return false;
    }
    let (device, context) = window_ctx.surfman_details();
    let cgl = device.native_context(&context).0 as usize;
    let descriptor = device.context_descriptor(&context);
    let version = device.context_descriptor_attributes(&descriptor).version;
    let api = if version.major >= 3 { MediaGlApi::OpenGL3 } else { MediaGlApi::OpenGL };
    drop((device, context));
    Servo::initialize_gl_accelerated_media(MediaNativeDisplay::Cocoa, api, MediaGlContext::Cgl(cgl));
    eprintln!("tern: GL video enabled (CGL {cgl:#x}, GL {}.{})", version.major, version.minor);
    true
}

#[cfg(not(target_os = "macos"))]
fn setup_gl_accelerated_media(_: &WindowRenderingContext) -> bool {
    false
}

/// Multiprocess video: GPU colour conversion in this process for frames decoded in content
/// processes (see servo-media-gstreamer `remote_present`).
#[cfg(target_os = "macos")]
fn setup_remote_video(window_ctx: &WindowRenderingContext) -> bool {
    use servo::Servo;
    if std::env::var_os("TERN_NO_REMOTE_VIDEO").is_some() {
        return false;
    }
    let (device, context) = window_ctx.surfman_details();
    let cgl = device.native_context(&context).0 as usize;
    let descriptor = device.context_descriptor(&context);
    let gl3 = device.context_descriptor_attributes(&descriptor).version.major >= 3;
    drop((device, context));
    Servo::initialize_remote_video_presentation(cgl, gl3);
    eprintln!("tern: remote GPU video presentation enabled (CGL {cgl:#x})");
    true
}

#[cfg(not(target_os = "macos"))]
fn setup_remote_video(_: &WindowRenderingContext) -> bool {
    false
}

fn resolve_dark(pref: ThemePreference, system: Option<winit::window::Theme>) -> bool {
    match pref {
        ThemePreference::Dark => true,
        ThemePreference::Light => false,
        ThemePreference::System => !matches!(system, Some(winit::window::Theme::Light)),
    }
}

impl ApplicationHandler<AppEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.state.is_none() {
            self.start(event_loop);
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: AppEvent) {
        let Some(s) = &mut self.state else { return };
        match event {
            AppEvent::Wake => {
                if let Some((_, c)) = &mut s.perf { c[0] += 1; }
                s.browser.servo.spin_event_loop();
                s.browser.process_events();
            },
            AppEvent::Repaint(delay) => {
                if let Some((_, c)) = &mut s.perf { c[1] += 1; }
                if delay.is_zero() {
                    s.window.request_redraw();
                } else {
                    let at = Instant::now() + delay;
                    s.next_repaint = Some(s.next_repaint.map_or(at, |t| t.min(at)));
                }
            },
            AppEvent::ListsDownloaded(results) => {
                let mut ok = 0;
                let mut failed = Vec::new();
                for (id, result) in results {
                    match result {
                        Ok(text) => {
                            if s.browser.shield.install_list(id, &text).is_ok() {
                                ok += 1;
                            }
                        },
                        Err(e) => failed.push(format!("{id}: {e}")),
                    }
                }
                s.ui.lists_status = if failed.is_empty() {
                    format!("Updated {ok} lists. Compiling…")
                } else {
                    format!("Updated {ok}; failed: {}", failed.join("; "))
                };
                let job = s.browser.shield.rebuild_job();
                lists::spawn_rebuild(self.proxy.clone(), job);
            },
            AppEvent::Downloads => {
                s.browser.poll_downloads();
                if s.ui.panel == Some(Panel::Downloads) || s.browser.downloads.active_count() > 0 {
                    s.window.request_redraw();
                }
            },
            AppEvent::EngineBuilt(built) => {
                s.browser.shield.apply_rebuild(*built);
                let info = s.browser.shield.engine_info();
                s.ui.lists_busy = false;
                s.ui.lists_status = format!(
                    "Engine ready: {} rule lines from {} lists in {} ms",
                    info.rule_lines,
                    info.lists.len(),
                    info.build_ms
                );
                s.window.request_redraw();
            },
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let Some(s) = &mut self.state else { return };
        let now = Instant::now();
        if now >= s.next_tick {
            s.browser.tick();
            s.next_tick = now + TICK;
        } else if s.browser.ext_next_wake().is_some_and(|t| t <= now) {
            s.browser.ext_tick();
        }
        if let Some(t) = s.next_repaint {
            if now >= t {
                s.next_repaint = None;
                s.window.request_redraw();
            }
        }
        if let Some(script) = s.script.as_mut().filter(|sc| sc.next_wake().is_some_and(|t| t <= now)) {
            if let crate::automation::Step::Quit = script.run(&mut s.browser, &mut s.ui) {
                s.browser.shutdown();
                event_loop.exit();
                return;
            }
            if script.acted {
                s.window.request_redraw();
            }
        }
        let mut wake = s.next_repaint.map_or(s.next_tick, |t| t.min(s.next_tick));
        if let Some(t) = s.browser.ext_next_wake() {
            wake = wake.min(t.max(now + Duration::from_millis(20)));
        }
        if let Some(t) = s.script.as_ref().and_then(|sc| sc.next_wake()) {
            wake = wake.min(t.max(now + Duration::from_millis(50)));
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(wake));
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(s) = &mut self.state else { return };
        if let Some((_, c)) = &mut s.perf { c[3] += 1; }
        s.browser.servo.spin_event_loop();
        s.browser.process_events();

        if !matches!(event, WindowEvent::ScaleFactorChanged { .. } | WindowEvent::RedrawRequested) {
            let response = s.gui.on_window_event(&s.window, &event);
            if response.repaint {
                s.window.request_redraw();
            }
        }

        match event {
            WindowEvent::CloseRequested => {
                s.browser.shutdown();
                event_loop.exit();
            },
            WindowEvent::Resized(size) => {
                s.browser.window_ctx.resize(size);
                s.browser.session_dirty = true;
                // Draw now, at the new size: waiting for the next RedrawRequested showed a
                // stretched or black frame (and none at all during a live resize).
                s.redraw(&self.proxy, event_loop);
            },
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                s.browser.set_scale(scale_factor as f32);
                s.gui.egui_ctx.set_pixels_per_point(scale_factor as f32);
                s.window.request_redraw();
            },
            WindowEvent::ThemeChanged(theme) => {
                if s.browser.settings.theme == ThemePreference::System {
                    let dark = theme == winit::window::Theme::Dark;
                    s.browser.set_theme_dark(dark);
                    s.ui.set_dark(dark);
                    s.window.request_redraw();
                }
            },
            WindowEvent::ModifiersChanged(m) => s.mods = m.state(),
            WindowEvent::DroppedFile(path) => {
                let ext_package = path.is_dir() && path.join("manifest.json").is_file()
                    || path.extension().is_some_and(|e| e == "crx" || e == "zip");
                if ext_package {
                    if let Err(e) = s.browser.ext_prepare_install(&path) {
                        s.browser.toast(format!("Not an extension: {e}"));
                    }
                } else if crate::is_media_file(&path) {
                    crate::open_in_player(&path);
                    s.browser.toast("Opened in Tern Player");
                } else if let Ok(url) = url::Url::from_file_path(&path) {
                    s.browser.open_tab(Some(url), true);
                }
            },
            WindowEvent::RedrawRequested => s.redraw(&self.proxy, event_loop),
            WindowEvent::CursorMoved { position, .. } => s.mouse_moved(position),
            WindowEvent::CursorLeft { .. } => {
                if s.mouse_in_content {
                    if let Some(w) = s.browser.active_webview() {
                        w.notify_input_event(InputEvent::MouseLeftViewport(MouseLeftViewportEvent::default()));
                    }
                    s.mouse_in_content = false;
                }
            },
            WindowEvent::MouseInput { state, button, .. } => s.mouse_button(state, button),
            WindowEvent::MouseWheel { delta, .. } => s.wheel(delta),
            WindowEvent::Ime(ime) => {
                if !s.gui.egui_ctx.egui_wants_keyboard_input() && !s.ui.modal_open && s.browser.ime.is_some() {
                    use servo::{CompositionEvent, CompositionState, ImeEvent};
                    let event = match ime {
                        winit::event::Ime::Preedit(text, _) => {
                            s.composing = !text.is_empty();
                            Some(ImeEvent::Composition(CompositionEvent { state: CompositionState::Update, data: text }))
                        },
                        winit::event::Ime::Commit(text) => {
                            s.composing = false;
                            Some(ImeEvent::Composition(CompositionEvent { state: CompositionState::End, data: text }))
                        },
                        winit::event::Ime::Disabled => {
                            s.composing = false;
                            Some(ImeEvent::Dismissed)
                        },
                        winit::event::Ime::Enabled => None,
                    };
                    if let (Some(event), Some(w)) = (event, s.browser.active_webview()) {
                        w.notify_input_event(InputEvent::Ime(event));
                    }
                }
            },
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state == ElementState::Pressed && s.shortcut(&event.logical_key, event_loop) {
                    s.window.request_redraw();
                    return;
                }
                // While the input method composes (e.g. Option+E then E -> é), the composed
                // text arrives as an IME commit; the raw key would insert a second character.
                if s.composing || matches!(event.logical_key, Key::Dead(_)) {
                    return;
                }
                if !s.gui.egui_ctx.egui_wants_keyboard_input() && !s.ui.modal_open {
                    if event.state == ElementState::Pressed {
                        s.browser.last_gesture = Some(Instant::now());
                    }
                    let target = s.browser.ext.popup.as_ref().map(|p| p.webview.clone()).or_else(|| s.browser.active_webview().cloned());
                    if let Some(w) = target {
                        w.notify_input_event(InputEvent::Keyboard(input::keyboard_event(&event, s.mods)));
                    }
                }
            },
            _ => {},
        }
    }
}

impl Running {
    fn redraw(&mut self, proxy: &EventLoopProxy<AppEvent>, event_loop: &ActiveEventLoop) {
        if let Some((since, c)) = &mut self.perf {
            c[2] += 1;
            if since.elapsed() > Duration::from_secs(5) {
                eprintln!("tern-perf: per 5s wakes={} egui_repaints={} frames={} window_events={}", c[0], c[1], c[2], c[3]);
                *since = Instant::now();
                *c = [0; 4];
            }
        }
        self.browser.process_events();
        self.step_smooth_scroll();
        let window = self.window.clone();
        let Running { gui, browser, ui, .. } = self;
        let _ = browser.window_ctx.make_current();
        gui.run(&window, |root| ui::draw(root, browser, ui));

        if browser.cursor_dirty {
            browser.cursor_dirty = false;
            if self.mouse_in_content {
                window.set_cursor(cursor_icon(browser.cursor));
            }
        }

        let _ = browser.window_ctx.make_current();
        browser.window_ctx.prepare_for_rendering();
        let clear = ui.palette().bg.to_normalized_gamma_f32();
        let PhysicalSize { width, height } = window.inner_size();
        gui.painter.clear([width, height], clear);
        gui.paint(&window);
        browser.window_ctx.present();

        if !self.first_frame_logged {
            self.first_frame_logged = true;
            eprintln!("tern: first frame after {} ms", self.started.elapsed().as_millis());
        }

        self.sync_ime();
        let (browser, ui) = (&mut self.browser, &mut self.ui);
        if browser.shield.take_rebuild_request() {
            ui.requests.push(UiRequest::RebuildEngine);
        }
        for request in std::mem::take(&mut ui.requests) {
            self.handle_request(request, proxy, event_loop);
        }
    }

    fn handle_request(&mut self, request: UiRequest, proxy: &EventLoopProxy<AppEvent>, event_loop: &ActiveEventLoop) {
        match request {
            UiRequest::NewPrivateWindow => spawn_self(&["--private"]),
            UiRequest::UpdateLists => {
                let lists = self.browser.shield.active_lists();
                self.ui.lists_busy = true;
                self.ui.lists_status = format!("Downloading {} lists…", lists.len());
                lists::spawn_download(proxy.clone(), lists);
            },
            UiRequest::RebuildEngine => {
                self.ui.lists_busy = true;
                self.ui.lists_status = "Compiling filters…".into();
                lists::spawn_rebuild(proxy.clone(), self.browser.shield.rebuild_job());
            },
            UiRequest::ThemeChanged => {
                let dark = resolve_dark(self.browser.settings.theme, self.window.theme());
                self.browser.set_theme_dark(dark);
                self.ui.set_dark(dark);
            },
            UiRequest::Quit => {
                self.browser.shutdown();
                event_loop.exit();
            },
        }
    }

    /// Mouse position in physical pixels relative to the content area, if it is inside it and
    /// not covered by browser UI.
    fn content_point(&self, pos: PhysicalPosition<f64>) -> Option<Point2D<f32, servo::DevicePixel>> {
        let scale = self.window.scale_factor() as f32;
        let p = egui::pos2(pos.x as f32 / scale, pos.y as f32 / scale);
        if !self.ui.content_rect.contains(p) || self.ui.blockers.iter().any(|r| r.contains(p)) || self.ui.modal_open {
            return None;
        }
        let origin = self.ui.content_rect.min;
        Some(Point2D::new((p.x - origin.x) * scale, (p.y - origin.y) * scale))
    }

    /// The extension popup under the pointer, with the point in its own device pixels.
    fn popup_point(&self, pos: PhysicalPosition<f64>) -> Option<(servo::WebView, Point2D<f32, servo::DevicePixel>)> {
        let rect = self.browser.ext.popup_rect?;
        let scale = self.window.scale_factor() as f32;
        let p = egui::pos2(pos.x as f32 / scale, pos.y as f32 / scale);
        let webview = self.browser.ext.popup.as_ref()?.webview.clone();
        rect.contains(p).then(|| (webview, Point2D::new((p.x - rect.min.x) * scale, (p.y - rect.min.y) * scale)))
    }

    fn mouse_moved(&mut self, position: PhysicalPosition<f64>) {
        self.mouse = Some(position);
        if let Some((w, point)) = self.popup_point(position) {
            w.notify_input_event(InputEvent::MouseMove(MouseMoveEvent::new(WebViewPoint::Device(point))));
            return;
        }
        let Some(webview) = self.browser.active_webview().cloned() else { return };
        match self.content_point(position) {
            Some(point) => {
                if !self.mouse_in_content {
                    self.mouse_in_content = true;
                    self.window.set_cursor(cursor_icon(self.browser.cursor));
                }
                webview.notify_input_event(InputEvent::MouseMove(MouseMoveEvent::new(WebViewPoint::Device(point))));
            },
            None => {
                if self.mouse_in_content {
                    self.mouse_in_content = false;
                    webview.notify_input_event(InputEvent::MouseLeftViewport(MouseLeftViewportEvent::default()));
                }
            },
        }
    }

    fn mouse_button(&mut self, state: ElementState, button: MouseButton) {
        let Some(pos) = self.mouse else { return };
        if let Some((w, point)) = self.popup_point(pos) {
            if button == MouseButton::Left {
                let action = if state == ElementState::Pressed { MouseButtonAction::Down } else { MouseButtonAction::Up };
                w.notify_input_event(InputEvent::MouseButton(MouseButtonEvent::new(action, SMouseButton::Primary, WebViewPoint::Device(point))));
            }
            return;
        }
        let Some(point) = self.content_point(pos) else { return };
        if state == ElementState::Pressed {
            match button {
                MouseButton::Back => return self.browser.go_back(),
                MouseButton::Forward => return self.browser.go_forward(),
                _ => {},
            }
            self.ui.content_clicked = true;
            self.browser.last_gesture = Some(Instant::now());
        }
        let Some(webview) = self.browser.active_webview() else { return };
        let button = match button {
            MouseButton::Left => SMouseButton::Primary,
            MouseButton::Right => SMouseButton::Secondary,
            MouseButton::Middle => SMouseButton::Auxiliary,
            MouseButton::Back => SMouseButton::Back,
            MouseButton::Forward => SMouseButton::Forward,
            MouseButton::Other(v) => SMouseButton::Other(v),
        };
        let action = match state {
            ElementState::Pressed => MouseButtonAction::Down,
            ElementState::Released => MouseButtonAction::Up,
        };
        webview.notify_input_event(InputEvent::MouseButton(MouseButtonEvent::new(
            action,
            button,
            WebViewPoint::Device(point),
        )));
    }

    fn wheel(&mut self, delta: MouseScrollDelta) {
        let Some(pos) = self.mouse else { return };
        if let Some((w, point)) = self.popup_point(pos) {
            let (x, y, mode) = match delta {
                MouseScrollDelta::LineDelta(dx, dy) => ((dx * 76.0) as f64, (dy * 76.0) as f64, WheelMode::DeltaLine),
                MouseScrollDelta::PixelDelta(d) => (d.x, d.y, WheelMode::DeltaPixel),
            };
            w.notify_input_event(InputEvent::Wheel(WheelEvent::new(WheelDelta { x, y, z: 0.0, mode }, WebViewPoint::Device(point))));
            return;
        }
        let Some(point) = self.content_point(pos) else { return };
        let Some(webview) = self.browser.active_webview() else { return };
        match delta {
            // Mouse wheel: animate the notch instead of jumping (see SmoothScroll).
            MouseScrollDelta::LineDelta(dx, dy) => {
                let scale = self.window.scale_factor();
                let s = self.smooth_scroll.get_or_insert(SmoothScroll {
                    remaining_x: 0.0,
                    remaining_y: 0.0,
                    last: Instant::now(),
                    point,
                });
                s.remaining_x += dx as f64 * WHEEL_LINE_PX * scale;
                s.remaining_y += dy as f64 * WHEEL_LINE_PX * scale;
                s.point = point;
                self.step_smooth_scroll();
            },
            // Trackpads already deliver smooth pixel deltas with momentum.
            MouseScrollDelta::PixelDelta(d) => {
                self.smooth_scroll = None;
                webview.notify_input_event(InputEvent::Wheel(WheelEvent::new(
                    WheelDelta { x: d.x, y: d.y, z: 0.0, mode: WheelMode::DeltaPixel },
                    WebViewPoint::Device(point),
                )));
            },
        }
    }

    /// Deliver the next slice of a mouse-wheel scroll; keeps frames coming until it settles.
    fn step_smooth_scroll(&mut self) {
        let Some(s) = self.smooth_scroll.as_mut() else { return };
        let now = Instant::now();
        let dt = now.duration_since(s.last).as_secs_f64().clamp(1.0 / 240.0, 0.05);
        s.last = now;
        let k = 1.0 - (-dt / SMOOTH_SCROLL_TAU).exp();
        let (mut x, mut y) = (s.remaining_x * k, s.remaining_y * k);
        // Finish the tail in one go so it never creeps for many frames.
        if s.remaining_x.abs() < 1.0 { x = s.remaining_x; }
        if s.remaining_y.abs() < 1.0 { y = s.remaining_y; }
        s.remaining_x -= x;
        s.remaining_y -= y;
        let point = s.point;
        let done = s.remaining_x.abs() < 0.01 && s.remaining_y.abs() < 0.01;
        if done {
            self.smooth_scroll = None;
        }
        if x != 0.0 || y != 0.0 {
            if let Some(webview) = self.browser.active_webview() {
                webview.notify_input_event(InputEvent::Wheel(WheelEvent::new(
                    WheelDelta { x, y, z: 0.0, mode: WheelMode::DeltaPixel },
                    WebViewPoint::Device(point),
                )));
            }
        }
        if !done {
            self.window.request_redraw();
        }
    }

    /// Turn the macOS input method on/off for page text fields and place its candidate window.
    fn sync_ime(&mut self) {
        if !self.browser.ime_dirty || self.gui.egui_ctx.egui_wants_keyboard_input() {
            return;
        }
        self.browser.ime_dirty = false;
        match self.browser.ime {
            Some((_, rect)) => {
                let scale = self.window.scale_factor() as f32;
                let origin = self.ui.content_rect.min;
                let pos = dpi::PhysicalPosition::new(
                    (origin.x * scale) as f64 + rect.min.x as f64,
                    (origin.y * scale) as f64 + rect.min.y as f64,
                );
                let size = dpi::PhysicalSize::new(rect.width().max(1) as f64, rect.height().max(1) as f64);
                self.window.set_ime_allowed(true);
                self.window.set_ime_cursor_area(pos, size);
            },
            None => {
                self.composing = false;
                self.window.set_ime_allowed(false);
            },
        }
    }

    /// Browser-level keyboard shortcuts. Returns true if the key was handled.
    fn shortcut(&mut self, key: &Key, event_loop: &ActiveEventLoop) -> bool {
        let m = self.mods;
        if m.control_key() && matches!(key, Key::Named(NamedKey::Tab)) {
            self.browser.activate_relative(if m.shift_key() { -1 } else { 1 });
            return true;
        }
        if matches!(key, Key::Named(NamedKey::F5)) {
            self.browser.reload();
            return true;
        }
        // Escape always leaves page fullscreen (the page cannot trap the user).
        if matches!(key, Key::Named(NamedKey::Escape)) && self.browser.page_fullscreen {
            self.browser.exit_page_fullscreen();
            return true;
        }
        if matches!(key, Key::Named(NamedKey::Escape)) && self.ui.find.is_some() && !self.ui.modal_open {
            self.browser.end_find();
            self.ui.find = None;
            return true;
        }
        if matches!(key, Key::Named(NamedKey::Escape)) && self.ui.panel.is_some() && !self.ui.modal_open {
            self.ui.panel = None;
            return true;
        }
        if !input::primary(m) {
            return false;
        }
        let Key::Character(c) = key else { return false };
        let c = c.to_lowercase();
        let shift = m.shift_key();
        match (c.as_str(), shift) {
            ("t", false) => {
                self.browser.open_tab(None, true);
                self.ui.focus_omnibox = true;
            },
            ("t", true) => self.browser.reopen_closed(),
            ("w", false) => {
                let i = self.browser.space().active;
                self.browser.close_tab(i);
            },
            ("n", true) => spawn_self(&["--private"]),
            ("n", false) => spawn_self(&[]),
            ("l", false) => self.ui.focus_omnibox = true,
            ("f", false) => match self.ui.find.as_mut() {
                Some(find) => find.focus = true,
                None => self.ui.find = Some(ui::FindBar::new()),
            },
            ("g", shift) | ("G", shift) => {
                if let Some(find) = self.ui.find.as_mut() {
                    find.step = Some(if shift { -1 } else { 1 });
                }
            },
            ("r", _) => self.browser.reload(),
            ("[", false) => self.browser.go_back(),
            ("]", false) => self.browser.go_forward(),
            ("[", true) | ("{", true) => self.browser.activate_relative(-1),
            ("]", true) | ("}", true) => self.browser.activate_relative(1),
            ("d", false) => ui::toggle_bookmark(&mut self.browser),
            ("h", true) | ("H", true) => match self.browser.home_url() {
                Some(home) => self.browser.navigate(home),
                None => {
                    if let Ok(start) = url::Url::parse(crate::browser::START_URL) {
                        self.browser.navigate(start);
                    }
                },
            },
            ("b", true) | ("B", true) => {
                self.browser.settings.show_bookmarks_bar = !self.browser.settings.show_bookmarks_bar;
                self.browser.profile.save_settings(&self.browser.settings);
            },
            ("y", false) => self.ui.toggle_panel(Panel::Library),
            ("s", true) => self.ui.toggle_panel(Panel::Shield),
            ("j", true) => self.ui.toggle_panel(Panel::Downloads),
            ("e", true) => self.ui.toggle_panel(Panel::Extensions),
            (",", false) => self.ui.toggle_panel(Panel::Settings),
            ("=", _) | ("+", _) => self.browser.set_zoom(None, 0.1),
            ("-", false) => self.browser.set_zoom(None, -0.1),
            ("0", false) => self.browser.set_zoom(Some(1.0), 0.0),
            ("q", false) => {
                self.browser.shutdown();
                event_loop.exit();
            },
            (d, false) if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() && d != "0" => {
                let n = d.parse::<usize>().unwrap_or(1);
                let count = self.browser.space().tabs.len();
                let index = if n == 9 { count - 1 } else { (n - 1).min(count - 1) };
                self.browser.activate(self.browser.active_space, index);
            },
            _ => return false,
        }
        true
    }
}

fn spawn_self(args: &[&str]) {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).args(args).spawn();
    }
}

fn cursor_icon(cursor: servo::Cursor) -> CursorIcon {
    use servo::Cursor as C;
    match cursor {
        C::Pointer => CursorIcon::Pointer,
        C::Text => CursorIcon::Text,
        C::VerticalText => CursorIcon::VerticalText,
        C::Wait => CursorIcon::Wait,
        C::Progress => CursorIcon::Progress,
        C::Help => CursorIcon::Help,
        C::Crosshair => CursorIcon::Crosshair,
        C::Move => CursorIcon::Move,
        C::NotAllowed | C::NoDrop => CursorIcon::NotAllowed,
        C::Grab => CursorIcon::Grab,
        C::Grabbing => CursorIcon::Grabbing,
        C::EResize => CursorIcon::EResize,
        C::WResize => CursorIcon::WResize,
        C::NResize => CursorIcon::NResize,
        C::SResize => CursorIcon::SResize,
        C::EwResize | C::ColResize => CursorIcon::EwResize,
        C::NsResize | C::RowResize => CursorIcon::NsResize,
        C::NeswResize => CursorIcon::NeswResize,
        C::NwseResize => CursorIcon::NwseResize,
        C::ZoomIn => CursorIcon::ZoomIn,
        C::ZoomOut => CursorIcon::ZoomOut,
        C::Copy => CursorIcon::Copy,
        C::Alias => CursorIcon::Alias,
        C::Cell => CursorIcon::Cell,
        C::AllScroll => CursorIcon::AllScroll,
        C::ContextMenu => CursorIcon::ContextMenu,
        _ => CursorIcon::Default,
    }
}
