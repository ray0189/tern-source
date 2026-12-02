//! The native start page (new tab). Rendered by Tern itself, so opening a tab costs no
//! web-engine work at all until the user navigates.

use egui::{Align2, Color32, FontId, Frame, Id, Margin, Rect, Sense, TextEdit, Ui, UiBuilder, pos2, vec2};

use super::icons::{self, Icon};
use super::{UiState, format_count, short_url};
use crate::browser::Browser;

pub fn draw(root: &mut Ui, content: Rect, browser: &mut Browser, ui: &mut UiState) {
    let p = *ui.palette();
    let painter = root.painter_at(content);

    // Soft accent wash from the top of the page.
    let mut mesh = egui::Mesh::default();
    let top = p.accent.gamma_multiply(if p.dark { 0.10 } else { 0.08 });
    let mid = content.lerp_inside(vec2(0.0, 0.55));
    mesh.colored_vertex(content.left_top(), top);
    mesh.colored_vertex(content.right_top(), top);
    mesh.colored_vertex(pos2(content.right(), mid.y), Color32::TRANSPARENT);
    mesh.colored_vertex(pos2(content.left(), mid.y), Color32::TRANSPARENT);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(mesh);

    let width = content.width().min(720.0) - 48.0;
    let column = Rect::from_min_size(
        pos2(content.center().x - width / 2.0, content.top() + (content.height() * 0.13).clamp(28.0, 120.0)),
        vec2(width, content.height()),
    );
    let mut col = root.new_child(UiBuilder::new().max_rect(column).id_salt("start-page"));
    col.set_clip_rect(content);

    // Greeting
    let greeting = greeting();
    col.vertical_centered(|c| {
        c.label(egui::RichText::new(greeting).size(30.0).color(p.text));
        let space = &browser.space().name;
        let sub = if ui.private {
            "Private window — nothing you do here is saved.".to_owned()
        } else {
            format!("{space} workspace")
        };
        c.label(egui::RichText::new(sub).size(13.0).color(p.muted));
    });
    col.add_space(22.0);

    // Search field
    let (field, _) = col.allocate_exact_size(vec2(width, 48.0), Sense::hover());
    col.painter().rect(field, 24.0, p.surface, egui::Stroke::new(1.0, p.line), egui::StrokeKind::Inside);
    icons::paint(col.painter(), Rect::from_center_size(field.left_center() + vec2(24.0, 0.0), vec2(16.0, 16.0)), Icon::Search, p.muted);
    let text_rect = Rect::from_min_max(field.min + vec2(46.0, 0.0), field.max - vec2(20.0, 0.0));
    let resp = col.put(
        text_rect,
        TextEdit::singleline(&mut ui.start_query)
            .id(Id::new("start-search"))
            .frame(Frame::NONE)
            .font(FontId::proportional(16.0))
            .hint_text(egui::RichText::new("Search privately or type a URL").color(p.faint))
            .vertical_align(egui::Align::Center)
            .desired_width(text_rect.width()),
    );
    if resp.lost_focus() && col.input(|i| i.key_pressed(egui::Key::Enter)) {
        let q = std::mem::take(&mut ui.start_query);
        if let Some(url) = browser.resolve_input(&q) {
            browser.navigate(url);
            return;
        }
    }
    col.add_space(26.0);

    // Shield stats — real numbers from the blocking engine.
    let stats = browser.shield.stats();
    let tiles = [
        (format_count(stats.total_blocked), "ads & trackers blocked"),
        (format_count(stats.session_blocked), "blocked this session"),
        (format!("{:.0}%", stats.block_ratio() * 100.0), "of requests were junk"),
    ];
    let tile_w = (width - 16.0) / 3.0;
    col.horizontal(|row| {
        row.spacing_mut().item_spacing.x = 8.0;
        for (value, label) in tiles {
            let (rect, _) = row.allocate_exact_size(vec2(tile_w, 74.0), Sense::hover());
            row.painter().rect(rect, 16.0, p.surface, egui::Stroke::new(1.0, p.line), egui::StrokeKind::Inside);
            row.painter().text(rect.left_top() + vec2(16.0, 14.0), Align2::LEFT_TOP, value, FontId::proportional(24.0), p.accent);
            row.painter().text(rect.left_bottom() + vec2(16.0, -14.0), Align2::LEFT_BOTTOM, label, FontId::proportional(11.5), p.muted);
        }
    });
    col.add_space(26.0);

    // Bookmarks and recent history as quick tiles.
    let bookmarks = browser.profile.bookmarks().unwrap_or_default();
    let recent = if ui.private { Vec::new() } else { browser.profile.recent_history(6).unwrap_or_default() };
    let mut open: Option<String> = None;
    if !bookmarks.is_empty() {
        section_label(&mut col, &p, "BOOKMARKS");
        let per_row = ((width + 8.0) / 128.0).floor().max(1.0) as usize;
        let tw = (width - 8.0 * (per_row as f32 - 1.0)) / per_row as f32;
        for chunk in bookmarks.chunks(per_row).take(2) {
            col.horizontal(|row| {
                row.spacing_mut().item_spacing.x = 8.0;
                for b in chunk {
                    let (rect, resp) = row.allocate_exact_size(vec2(tw, 64.0), Sense::click());
                    let hover = row.ctx().animate_bool_with_time(Id::new(("bm", b.id)), resp.hovered(), 0.12);
                    row.painter().rect_filled(rect, 14.0, p.surface.lerp_to_gamma(p.hover, hover));
                    let letter = initial(&b.url);
                    let badge = Rect::from_center_size(rect.left_top() + vec2(22.0, 22.0), vec2(22.0, 22.0));
                    row.painter().rect_filled(badge, 7.0, p.accent_soft);
                    row.painter().text(badge.center(), Align2::CENTER_CENTER, letter, FontId::proportional(12.0), p.accent);
                    let title = if b.title.is_empty() { short_url(&b.url) } else { b.title.clone() };
                    let g = row.painter().layout_no_wrap(title, FontId::proportional(12.0), p.text);
                    let clip = Rect::from_min_max(rect.left_bottom() + vec2(11.0, -24.0), rect.right_bottom() - vec2(8.0, 6.0));
                    row.painter().with_clip_rect(clip).galley(clip.min, g, p.text);
                    if resp.on_hover_text(&b.url).clicked() {
                        open = Some(b.url.clone());
                    }
                }
            });
        }
        col.add_space(18.0);
    }
    if !recent.is_empty() {
        section_label(&mut col, &p, "RECENTLY VISITED");
        Frame::NONE.fill(p.surface).corner_radius(14).inner_margin(Margin::same(6)).show(&mut col, |f| {
            f.set_width(width - 12.0);
            for h in recent {
                let (rect, resp) = f.allocate_exact_size(vec2(f.available_width(), 32.0), Sense::click());
                if resp.hovered() {
                    f.painter().rect_filled(rect, 9.0, p.hover);
                }
                icons::paint(f.painter(), Rect::from_center_size(rect.left_center() + vec2(16.0, 0.0), vec2(13.0, 13.0)), Icon::Clock, p.faint);
                let title = if h.title.is_empty() { short_url(&h.url) } else { h.title.clone() };
                let g = f.painter().layout_no_wrap(title, FontId::proportional(12.5), p.text);
                let clip = Rect::from_min_max(rect.min + vec2(32.0, 0.0), rect.max - vec2(150.0, 0.0));
                f.painter().with_clip_rect(clip).galley(pos2(clip.left(), rect.center().y - g.size().y / 2.0), g, p.text);
                let host = short_url(&h.url);
                let host = host.split('/').next().unwrap_or("").to_owned();
                f.painter().text(rect.right_center() - vec2(10.0, 0.0), Align2::RIGHT_CENTER, host, FontId::proportional(11.5), p.faint);
                if resp.clicked() {
                    open = Some(h.url.clone());
                }
            }
        });
    }
    if bookmarks.is_empty() && !ui.private {
        col.add_space(4.0);
        col.vertical_centered(|c| {
            c.label(egui::RichText::new("Tip: press Cmd+D on any page to pin it here.").size(12.0).color(p.faint));
        });
    }
    if let Some(url) = open.and_then(|u| url::Url::parse(&u).ok()) {
        browser.navigate(url);
    }
}

fn section_label(ui: &mut Ui, p: &super::Palette, text: &str) {
    ui.label(egui::RichText::new(text).size(10.5).color(p.faint));
    ui.add_space(2.0);
}

fn initial(url: &str) -> String {
    short_url(url).chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().to_string()).unwrap_or_else(|| "•".into())
}

fn greeting() -> &'static str {
    // Local hour without pulling in a timezone crate: libc localtime via std is not exposed,
    // so derive it from the system's UTC offset where available.
    let hour = local_hour();
    match hour {
        5..=11 => "Good morning",
        12..=17 => "Good afternoon",
        18..=22 => "Good evening",
        _ => "Hello, night owl",
    }
}

fn local_hour() -> u32 {
    #[cfg(unix)]
    {
        // SAFETY: localtime_r writes into the provided struct only.
        unsafe {
            let now = libc_time();
            let mut tm: Tm = std::mem::zeroed();
            if localtime_r(&now, &mut tm).is_null() {
                return 12;
            }
            tm.tm_hour as u32
        }
    }
    #[cfg(not(unix))]
    {
        12
    }
}

#[cfg(unix)]
#[repr(C)]
struct Tm {
    tm_sec: i32,
    tm_min: i32,
    tm_hour: i32,
    tm_mday: i32,
    tm_mon: i32,
    tm_year: i32,
    tm_wday: i32,
    tm_yday: i32,
    tm_isdst: i32,
    tm_gmtoff: std::ffi::c_long,
    tm_zone: *const std::ffi::c_char,
}

#[cfg(unix)]
unsafe extern "C" {
    fn localtime_r(time: *const i64, result: *mut Tm) -> *mut Tm;
}

#[cfg(unix)]
fn libc_time() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
