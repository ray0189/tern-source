//! Tern's browser chrome, drawn with egui on top of the shared GL context.

mod chrome;
pub mod extensions;
mod icons;
mod overlays;
mod panels;
mod start;
mod theme;

use std::sync::Arc;

use egui::{Color32, FontFamily, FontId, Rect, Response, Sense, TextStyle, Ui, Vec2, pos2, vec2};
use egui_glow::CallbackFn;
use tern_store::Suggestion;

use crate::browser::{Browser, Tab};
pub use icons::Icon;
pub use theme::Palette;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Shield,
    Library,
    Settings,
    Media,
    Downloads,
    Extensions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LibraryTab {
    Bookmarks,
    History,
}

/// Things the UI asks the application layer to do after the frame.
pub enum UiRequest {
    NewPrivateWindow,
    UpdateLists,
    RebuildEngine,
    ThemeChanged,
    Quit,
}

pub struct UiState {
    palette: Palette,
    dark: bool,
    private: bool,
    // omnibox
    pub omnibox: String,
    omnibox_tab: Option<u64>,
    omnibox_had_focus: bool,
    omnibox_focus_url: Option<String>,
    pub focus_omnibox: bool,
    /// Find in page: `Some` while the find bar is open.
    pub find: Option<FindBar>,
    suggestions: Vec<Suggestion>,
    suggestion_query: String,
    selected: Option<usize>,
    // layout results consumed by the input router
    pub content_rect: Rect,
    pub blockers: Vec<Rect>,
    pub modal_open: bool,
    pub content_clicked: bool,
    // panels
    pub panel: Option<Panel>,
    last_panel: Panel,
    library_tab: LibraryTab,
    library_query: String,
    custom_filters: Option<String>,
    pub lists_status: String,
    pub lists_busy: bool,
    confirm_clear_history: bool,
    /// "Clear browsing data" choices: history, cookies and site data, cached files.
    clear_choices: (bool, bool, bool),
    // workspaces
    workspace_menu: bool,
    renaming: Option<(usize, String)>,
    // start page
    start_query: String,
    pub requests: Vec<UiRequest>,
    pub ext: extensions::ExtUi,
}

impl UiState {
    pub fn new(dark: bool, private: bool) -> Self {
        Self {
            palette: Palette::new(dark, 0, private),
            dark,
            private,
            omnibox: String::new(),
            omnibox_tab: None,
            omnibox_had_focus: false,
            omnibox_focus_url: None,
            focus_omnibox: false,
            find: None,
            suggestions: Vec::new(),
            suggestion_query: String::new(),
            selected: None,
            content_rect: Rect::NOTHING,
            blockers: Vec::new(),
            modal_open: false,
            content_clicked: false,
            panel: None,
            last_panel: Panel::Shield,
            library_tab: LibraryTab::Bookmarks,
            library_query: String::new(),
            custom_filters: None,
            lists_status: String::new(),
            lists_busy: false,
            confirm_clear_history: false,
            clear_choices: (true, false, false),
            workspace_menu: false,
            renaming: None,
            start_query: String::new(),
            requests: Vec::new(),
            ext: Default::default(),
        }
    }

    pub fn palette(&self) -> &Palette {
        &self.palette
    }

    pub fn set_dark(&mut self, dark: bool) {
        self.dark = dark;
    }

    pub fn toggle_panel(&mut self, panel: Panel) {
        self.panel = if self.panel == Some(panel) { None } else { Some(panel) };
        if let Some(p) = self.panel {
            self.last_panel = p;
        }
    }
}

pub fn install_fonts(ctx: &egui::Context) {
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Small, FontId::new(11.0, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(13.5, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(13.0, FontFamily::Proportional)),
            (TextStyle::Heading, FontId::new(19.0, FontFamily::Proportional)),
            (TextStyle::Monospace, FontId::new(12.0, FontFamily::Monospace)),
        ]
        .into();
        style.spacing.item_spacing = vec2(8.0, 6.0);
        style.spacing.button_padding = vec2(10.0, 5.0);
        style.spacing.interact_size.y = 26.0;
        style.animation_time = 0.16;
    });
}

/// The find-in-page bar's state.
pub struct FindBar {
    pub query: String,
    /// Last query sent to the page (a changed query restarts at the first match).
    pub sent: String,
    pub result: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    pub shown: String,
    pub focus: bool,
    /// Pending step from a shortcut (Cmd+G / Cmd+Shift+G).
    pub step: Option<i32>,
}

impl FindBar {
    pub fn new() -> Self {
        Self { query: String::new(), sent: String::new(), result: Default::default(), shown: String::new(), focus: true, step: None }
    }
}

/// Draw one frame of browser UI. Also positions and paints the active WebView.
pub fn draw(root: &mut Ui, browser: &mut Browser, ui: &mut UiState) {
    let ctx = root.ctx().clone();
    let accent = browser.space().accent;
    let palette = Palette::new(ui.dark, accent, ui.private);
    ui.palette = palette;
    ctx.set_visuals(palette.visuals());
    ui.blockers.clear();
    ui.modal_open = false;

    update_favicons(&ctx, browser);

    // Fullscreen API: the page gets the whole window (no toolbar or tab strip).
    if !browser.page_fullscreen {
        chrome::top_bar(root, browser, ui);
        chrome::tab_strip(root, browser, ui);
        if browser.settings.show_bookmarks_bar {
            chrome::bookmarks_bar(root, browser, ui);
        }
    }

    // Everything that remains is the web content area: inset with rounded corners so the page
    // sits in the window like a card (not in page fullscreen, where it takes every pixel).
    let outer = root.available_rect_before_wrap();
    let inset = !browser.page_fullscreen;
    let content = if inset {
        Rect::from_min_max(pos2(outer.left() + CONTENT_INSET, outer.top()), pos2(outer.right() - CONTENT_INSET, outer.bottom() - CONTENT_INSET))
    } else {
        outer
    };
    if inset {
        root.painter().rect_filled(outer, 0.0, palette.bar);
        // Aura: the page card floats on a faint glow of the workspace accent.
        root.painter().add(palette.aura(1.0).as_shape(content, CONTENT_RADIUS));
    }
    ui.content_rect = content;
    let ppp = ctx.pixels_per_point();
    let size_px = dpi::PhysicalSize::new(
        (content.width() * ppp).round().max(1.0) as u32,
        (content.height() * ppp).round().max(1.0) as u32,
    );
    browser.set_content_size(size_px);

    let painter = root.painter_at(content);
    painter.rect_filled(content, 0.0, palette.bg);

    let tab_state = browser.active_tab().map(|t| (t.is_start_page(), t.crashed.clone(), t.webview.is_some()));
    match tab_state {
        Some((true, _, _)) => start::draw(root, content, browser, ui),
        Some((_, Some(reason), _)) => overlays::crashed(root, content, browser, ui, &reason),
        Some((_, None, true)) => {
            browser.paint_active();
            if let Some(blit) = browser.offscreen.render_to_parent_callback() {
                let blit = Arc::new(blit);
                painter.add(egui::PaintCallback {
                    rect: content,
                    callback: Arc::new(CallbackFn::new(move |info, painter| {
                        let clip = info.viewport_in_pixels();
                        let target = euclid::Rect::new(
                            euclid::Point2D::new(clip.left_px, clip.from_bottom_px),
                            euclid::Size2D::new(clip.width_px, clip.height_px),
                        );
                        blit(painter.gl(), target);
                    })),
                });
            }
        },
        _ => {},
    }

    if inset {
        round_content_corners(root, content, &palette);
    }
    chrome::loading_bar(root, content, browser, ui);
    overlays::status_text(root, content, browser, ui);
    panels::drawer(root, content, browser, ui);
    extensions::overlays(root, content, browser, ui);
    overlays::controls(root, content, browser, ui);
    overlays::http_auth(root, browser, ui);
    overlays::permission_sheet(root, content, browser, ui);
    overlays::find_bar(root, content, browser, ui);
    overlays::toast(root, content, browser, ui);
    chrome::omnibox_suggestions(root, browser, ui);

    if ui.content_clicked {
        ui.content_clicked = false;
        ui.workspace_menu = false;
        ctx.memory_mut(|m| m.stop_text_input());
    }
}

/// Gap between the window edge and the page (logical px), and the page's corner radius.
const CONTENT_INSET: f32 = 8.0;
const CONTENT_RADIUS: f32 = 12.0;

/// The page is drawn by a GL callback into a square rectangle; mask its corners with the
/// window background and outline it, so it reads as a rounded card.
fn round_content_corners(root: &Ui, content: Rect, p: &Palette) {
    let painter = root.ctx().layer_painter(egui::LayerId::new(egui::Order::Middle, egui::Id::new("tern-content-corners")));
    let painter = painter.with_clip_rect(content);
    let r = CONTENT_RADIUS;
    let corners = [
        (content.left_top(), vec2(1.0, 1.0)),
        (content.right_top(), vec2(-1.0, 1.0)),
        (content.right_bottom(), vec2(-1.0, -1.0)),
        (content.left_bottom(), vec2(1.0, -1.0)),
    ];
    for (corner, dir) in corners {
        // Fan from the square corner over the quarter arc: exactly the area outside the curve.
        let centre = corner + vec2(dir.x * r, dir.y * r);
        let mut mesh = egui::Mesh::default();
        mesh.colored_vertex(corner, p.bar);
        let steps = 10;
        for i in 0..=steps {
            let a = std::f32::consts::FRAC_PI_2 * i as f32 / steps as f32;
            let pt = centre + vec2(-dir.x * r * a.cos(), -dir.y * r * a.sin());
            mesh.colored_vertex(pt, p.bar);
            if i > 0 {
                mesh.add_triangle(0, i as u32, i as u32 + 1);
            }
        }
        painter.add(mesh);
    }
    root.ctx()
        .layer_painter(egui::LayerId::new(egui::Order::Middle, egui::Id::new("tern-content-border")))
        .rect_stroke(content, r, egui::Stroke::new(1.0, p.line.lerp_to_gamma(p.accent, 0.25)), egui::StrokeKind::Inside);
}

fn update_favicons(ctx: &egui::Context, browser: &mut Browser) {
    for tab in browser.spaces.iter_mut().flat_map(|w| w.tabs.iter_mut()) {
        if !tab.favicon_dirty {
            continue;
        }
        tab.favicon_dirty = false;
        let Some(webview) = &tab.webview else { continue };
        let image = webview.favicon().map(|img| to_color_image(&img));
        if let Some(image) = image {
            tab.favicon = Some(ctx.load_texture(format!("favicon-{}", tab.id), image, egui::TextureOptions::LINEAR));
        }
    }
}

fn to_color_image(image: &servo::Image) -> egui::ColorImage {
    use servo::PixelFormat;
    let size = [image.width as usize, image.height as usize];
    let data = image.data();
    match image.format {
        PixelFormat::K8 => egui::ColorImage::from_gray(size, data),
        PixelFormat::KA8 => {
            let rgba: Vec<u8> = data.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect();
            egui::ColorImage::from_rgba_unmultiplied(size, &rgba)
        },
        PixelFormat::RGB8 => egui::ColorImage::from_rgb(size, data),
        PixelFormat::RGBA8 => egui::ColorImage::from_rgba_unmultiplied(size, data),
        PixelFormat::BGRA8 => {
            let rgba: Vec<u8> = data.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], p[3]]).collect();
            egui::ColorImage::from_rgba_unmultiplied(size, &rgba)
        },
    }
}

pub fn toggle_bookmark(browser: &mut Browser) {
    let Some(tab) = browser.active_tab() else { return };
    if tab.is_start_page() {
        return;
    }
    let (url, title) = (tab.url.clone(), tab.display_title().to_owned());
    if browser.profile.is_bookmarked(&url).unwrap_or(false) {
        let _ = browser.profile.remove_bookmark(&url);
        browser.toast("Bookmark removed");
    } else {
        let _ = browser.profile.add_bookmark(&url, &title, "");
        browser.toast("Bookmarked");
    }
}

// ----- Shared widgets ---------------------------------------------------------------------

pub(crate) fn icon_button(ui: &mut Ui, p: &Palette, icon: Icon, size: f32, enabled: bool, active: bool, tip: &str) -> Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), sense);
    let hover = ui.ctx().animate_bool_with_time(resp.id.with("hover"), resp.hovered() && enabled, 0.12);
    let mut bg = Color32::TRANSPARENT.lerp_to_gamma(p.hover, hover);
    if active {
        bg = p.accent_soft;
    }
    if resp.is_pointer_button_down_on() && enabled {
        bg = p.line;
    }
    ui.painter().rect_filled(rect, 8.0, bg);
    let color = if !enabled {
        p.faint
    } else if active {
        p.accent
    } else {
        p.muted.lerp_to_gamma(p.text, hover)
    };
    icons::paint(ui.painter(), rect.shrink(size * 0.24), icon, color);
    if tip.is_empty() { resp } else { resp.on_hover_text(tip) }
}

pub(crate) fn tab_favicon(ui: &Ui, p: &Palette, rect: Rect, tab: &Tab, time: f64) {
    if tab.is_loading() {
        icons::spinner(ui.painter(), rect, p.accent, time);
    } else if let Some(tex) = &tab.favicon {
        ui.painter().image(tex.id(), rect, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
    } else if tab.is_start_page() {
        icons::paint(ui.painter(), rect, Icon::Leaf, p.accent);
    } else {
        icons::paint(ui.painter(), rect, Icon::Globe, p.muted);
    }
}

pub(crate) fn short_url(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) => {
            let host = u.host_str().unwrap_or("").trim_start_matches("www.");
            let path = u.path().trim_end_matches('/');
            if path.is_empty() { host.to_owned() } else { format!("{host}{path}") }
        },
        Err(_) => url.to_owned(),
    }
}

pub(crate) fn format_count(n: u64) -> String {
    match n {
        0..=9_999 => n.to_string(),
        10_000..=999_999 => format!("{:.1}k", n as f64 / 1000.0),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}


/// Use the platform's UI font for the browser chrome (San Francisco on macOS) instead of
/// egui's bundled font, keeping the bundled fonts as fallbacks (symbols, emoji, other scripts).
pub fn install_system_fonts(ctx: &egui::Context) {
    #[cfg(target_os = "macos")]
    let candidates: [(&str, &str, egui::FontFamily); 2] = [
        ("system-ui", "/System/Library/Fonts/SFNS.ttf", egui::FontFamily::Proportional),
        ("system-mono", "/System/Library/Fonts/SFNSMono.ttf", egui::FontFamily::Monospace),
    ];
    #[cfg(not(target_os = "macos"))]
    let candidates: [(&str, &str, egui::FontFamily); 0] = [];
    let mut fonts = egui::FontDefinitions::default();
    let mut changed = false;
    for (name, path, family) in candidates {
        let Ok(bytes) = std::fs::read(path) else { continue };
        fonts.font_data.insert(name.to_owned(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
        fonts.families.entry(family).or_default().insert(0, name.to_owned());
        changed = true;
    }
    if changed {
        ctx.set_fonts(fonts);
    }
}
