//! The slide-over drawer: Shield dashboard, Library (bookmarks + history) and Settings.

use egui::{Align2, Area, Color32, FontId, Frame, Id, Margin, Order, Rect, RichText, ScrollArea, Sense, TextEdit, Ui, pos2, vec2};
use tern_shield::{CATALOG, Protection, SiteMode, site_key};
use tern_store::ThemePreference;

use super::icons::{self, Icon};
use super::{LibraryTab, Palette, Panel, UiRequest, UiState, format_count, icon_button, short_url};
use crate::browser::Browser;

const WIDTH: f32 = 380.0;

pub fn drawer(root: &mut Ui, content: Rect, browser: &mut Browser, ui: &mut UiState) {
    let ctx = root.ctx().clone();
    let open = ui.panel.is_some();
    let t = ctx.animate_bool_with_time(Id::new("tern-drawer"), open, 0.22);
    if t <= 0.001 {
        return;
    }
    let eased = 1.0 - (1.0 - t).powi(3);
    let panel = ui.panel.unwrap_or(ui.last_panel);
    let p = *ui.palette();
    let width = WIDTH.min(content.width() - 20.0);
    let x = content.right() - 10.0 - width * eased + (1.0 - eased) * 20.0;
    let rect = Rect::from_min_size(pos2(x, content.top() + 10.0), vec2(width, content.height() - 20.0));
    ui.blockers.push(rect);

    Area::new(Id::new("tern-drawer-area"))
        .order(Order::Middle)
        .fixed_pos(rect.min)
        .show(&ctx, |a| {
            a.set_opacity(eased.max(0.05));
            Frame::NONE
                .fill(p.surface)
                .stroke(egui::Stroke::new(1.0, p.line))
                .corner_radius(16)
                .shadow(p.shadow())
                .inner_margin(Margin::same(16))
                .show(a, |f| {
                    f.set_width(width - 32.0);
                    f.set_height(rect.height() - 32.0);
                    f.horizontal(|h| {
                        let (icon, title) = match panel {
                            Panel::Shield => (Icon::Shield, "Shield"),
                            Panel::Library => (Icon::Library, "Library"),
                            Panel::Settings => (Icon::Gear, "Settings"),
                            Panel::Media => (Icon::Play, "Media"),
                            Panel::Downloads => (Icon::Download, "Downloads"),
                            Panel::Extensions => (Icon::Gear, "Extensions"),
                        };
                        let (ir, _) = h.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                        icons::paint(h.painter(), ir, icon, p.accent);
                        h.label(RichText::new(title).size(17.0).strong());
                        h.with_layout(egui::Layout::right_to_left(egui::Align::Center), |h| {
                            if icon_button(h, &p, Icon::Close, 26.0, true, false, "Close  Esc").clicked() {
                                ui.panel = None;
                            }
                        });
                    });
                    f.add_space(8.0);
                    ScrollArea::vertical().auto_shrink([false, false]).show(f, |s| match panel {
                        Panel::Shield => shield_panel(s, &p, browser, ui),
                        Panel::Library => library_panel(s, &p, browser, ui),
                        Panel::Settings => settings_panel(s, &p, browser, ui),
                        Panel::Media => media_panel(s, &p),
                        Panel::Downloads => downloads_panel(s, &p, browser),
                        Panel::Extensions => super::extensions::panel(s, &p, browser, ui),
                    });
                });
        });
}

fn card(ui: &mut Ui, p: &Palette, add: impl FnOnce(&mut Ui)) {
    Frame::NONE.fill(if p.dark { p.raised } else { p.bg }).corner_radius(12).inner_margin(Margin::same(12)).show(ui, |c| {
        c.set_width(c.available_width());
        add(c)
    });
    ui.add_space(10.0);
}

fn heading(ui: &mut Ui, p: &Palette, text: &str) {
    ui.label(RichText::new(text).size(10.5).color(p.faint));
    ui.add_space(2.0);
}

/// A pill-style segmented control. Returns the newly selected index.
fn segmented(ui: &mut Ui, p: &Palette, id: &str, options: &[&str], selected: usize) -> Option<usize> {
    let mut out = None;
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, 30.0), Sense::hover());
    ui.painter().rect_filled(rect, 15.0, if p.dark { p.bg } else { p.hover });
    let seg = width / options.len() as f32;
    let sel_x = ui.ctx().animate_value_with_time(Id::new((id, "seg")), selected as f32, 0.18);
    let knob = Rect::from_min_size(pos2(rect.left() + sel_x * seg + 2.0, rect.top() + 2.0), vec2(seg - 4.0, 26.0));
    ui.painter().rect_filled(knob, 13.0, p.surface);
    ui.painter().rect_stroke(knob, 13.0, egui::Stroke::new(1.0, p.line), egui::StrokeKind::Inside);
    for (i, label) in options.iter().enumerate() {
        let r = Rect::from_min_size(pos2(rect.left() + i as f32 * seg, rect.top()), vec2(seg, 30.0));
        let resp = ui.interact(r, Id::new((id, i)), Sense::click());
        let color = if i == selected { p.text } else if resp.hovered() { p.text } else { p.muted };
        ui.painter().text(r.center(), Align2::CENTER_CENTER, *label, FontId::proportional(12.5), color);
        if resp.clicked() && i != selected {
            out = Some(i);
        }
    }
    out
}

fn bar_row(ui: &mut Ui, p: &Palette, label: &str, value: u64, max: u64) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
    let frac = if max == 0 { 0.0 } else { value as f32 / max as f32 };
    let bar = Rect::from_min_size(rect.min + vec2(0.0, 3.0), vec2(rect.width() * frac.max(0.02), 16.0));
    ui.painter().rect_filled(bar, 5.0, p.accent_soft);
    let g = ui.painter().layout_no_wrap(label.to_owned(), FontId::proportional(12.0), p.text);
    let clip = Rect::from_min_max(rect.min + vec2(6.0, 0.0), rect.max - vec2(56.0, 0.0));
    ui.painter().with_clip_rect(clip).galley(pos2(clip.left(), rect.center().y - g.size().y / 2.0), g, p.text);
    ui.painter().text(rect.right_center(), Align2::RIGHT_CENTER, format_count(value), FontId::proportional(12.0), p.muted);
}

// ----- Shield ---------------------------------------------------------------------------

fn shield_panel(s: &mut Ui, p: &Palette, browser: &mut Browser, ui: &mut UiState) {
    let page = browser.active_tab().filter(|t| !t.is_start_page()).map(|t| (t.page_url.clone(), t.blocked, t.blocked_hosts.clone()));

    if let Some((page_url, blocked, hosts)) = page {
        let site = site_key(&page_url);
        card(s, p, |c| {
            heading(c, p, "THIS SITE");
            c.label(RichText::new(&site).size(15.0).strong());
            c.label(RichText::new(format!("{blocked} requests blocked on this page")).color(p.muted));
            c.add_space(6.0);
            let mode = browser.shield.site_mode(&page_url);
            let idx = match mode {
                SiteMode::Default => 0,
                SiteMode::Strict => 1,
                SiteMode::Allow => 2,
            };
            if let Some(new) = segmented(c, p, "site-mode", &["Protected", "Strict", "Shield off"], idx) {
                let m = [SiteMode::Default, SiteMode::Strict, SiteMode::Allow][new];
                browser.shield.set_site_mode(&site, m);
                browser.reload();
                browser.toast(match m {
                    SiteMode::Allow => format!("Shield off for {site}"),
                    SiteMode::Strict => format!("Strict protection for {site}"),
                    SiteMode::Default => format!("Shield on for {site}"),
                });
            }
            if browser.settings.block_third_party_cookies {
                if let Some(cookie_site) = crate::browser::Browser::cookie_site(&page_url) {
                    let mut allowed = browser.settings.third_party_cookie_sites.contains(&cookie_site);
                    if c.checkbox(&mut allowed, "Allow third-party cookies on this site").changed() {
                        browser.settings.third_party_cookie_sites.retain(|s| *s != cookie_site);
                        if allowed {
                            browser.settings.third_party_cookie_sites.push(cookie_site);
                        }
                        browser.profile.save_settings(&browser.settings);
                        browser.apply_cookie_policy();
                        browser.reload();
                    }
                }
            }
            if !hosts.is_empty() {
                c.add_space(8.0);
                let mut v: Vec<_> = hosts.into_iter().collect();
                v.sort_by(|a, b| b.1.cmp(&a.1));
                let max = v.first().map(|x| x.1 as u64).unwrap_or(1);
                for (host, n) in v.into_iter().take(8) {
                    bar_row(c, p, &host, n as u64, max);
                }
            }
        });
    }

    let stats = browser.shield.stats().clone();
    card(s, p, |c| {
        heading(c, p, "PROTECTION");
        let level = browser.shield.config().protection;
        let idx = match level {
            Protection::Off => 0,
            Protection::Standard => 1,
            Protection::Aggressive => 2,
        };
        if let Some(new) = segmented(c, p, "protection", &["Off", "Standard", "Aggressive"], idx) {
            let level = [Protection::Off, Protection::Standard, Protection::Aggressive][new];
            browser.shield.set_protection(level);
            let missing = browser.shield.active_lists().iter().any(|l| !browser.shield.list_downloaded(l.id));
            if missing && !browser.private {
                ui.requests.push(UiRequest::UpdateLists);
            }
        }
        c.add_space(4.0);
        c.label(RichText::new(match level {
            Protection::Off => "Nothing is blocked.",
            Protection::Standard => "Blocks ads, trackers and known tracking scripts.",
            Protection::Aggressive => "Also blocks annoyances, cookie banners and any tracker host, whatever it loads.",
        }).size(12.0).color(p.muted));
        c.add_space(4.0);
        let mut cosmetic = browser.shield.config().cosmetic_filtering;
        if c.checkbox(&mut cosmetic, "Hide empty ad slots (cosmetic filtering)").changed() {
            browser.shield.set_cosmetic_filtering(cosmetic);
        }
        if c.checkbox(&mut browser.settings.block_third_party_cookies, "Block third-party cookies").changed() {
            browser.profile.save_settings(&browser.settings);
            browser.apply_cookie_policy();
        }
    });

    card(s, p, |c| {
        heading(c, p, "BLOCKED");
        c.horizontal(|h| {
            for (value, label) in [
                (format_count(stats.total_blocked), "all time"),
                (format_count(stats.session_blocked), "this session"),
                (format!("{:.0}%", stats.block_ratio() * 100.0), "of requests"),
            ] {
                h.vertical(|v| {
                    v.label(RichText::new(value).size(22.0).color(p.accent));
                    v.label(RichText::new(label).size(11.0).color(p.muted));
                });
                h.add_space(18.0);
            }
        });
        let top = stats.top_hosts(6);
        if !top.is_empty() {
            c.add_space(8.0);
            heading(c, p, "TOP BLOCKED DOMAINS");
            let max = top.first().map(|t| t.1).unwrap_or(1);
            for (host, n) in top {
                bar_row(c, p, host, n, max);
            }
        }
        if !stats.by_kind.is_empty() {
            c.add_space(8.0);
            heading(c, p, "BY TYPE");
            c.horizontal_wrapped(|h| {
                let mut kinds: Vec<_> = stats.by_kind.iter().collect();
                kinds.sort_by(|a, b| b.1.cmp(a.1));
                for (k, n) in kinds {
                    chip(h, p, &format!("{k}  {}", format_count(*n)));
                }
            });
        }
        c.add_space(6.0);
        if c.small_button("Reset statistics").clicked() {
            browser.shield.reset_stats();
        }
    });

    card(s, p, |c| {
        heading(c, p, "FILTER LISTS");
        let level = browser.shield.config().protection;
        for list in CATALOG {
            let active_level = level >= list.level && level != Protection::Off;
            let mut enabled = !browser.shield.config().disabled_lists.contains(list.id);
            c.horizontal(|h| {
                let r = h.add_enabled(active_level, egui::Checkbox::without_text(&mut enabled));
                if r.changed() {
                    browser.shield.set_list_enabled(list.id, enabled);
                }
                h.vertical(|v| {
                    v.label(RichText::new(list.name).size(12.5));
                    let state = if !active_level {
                        format!("{} level", if list.level == Protection::Aggressive { "Aggressive" } else { "Standard" })
                    } else if browser.shield.list_downloaded(list.id) {
                        "Installed".to_owned()
                    } else {
                        "Not downloaded yet".to_owned()
                    };
                    v.label(RichText::new(format!("{} · {}", list.description, state)).size(11.0).color(p.faint));
                });
            });
        }
        c.add_space(6.0);
        c.horizontal(|h| {
            if h.add_enabled(!ui.lists_busy && !browser.private, egui::Button::new("Update lists now")).clicked() {
                ui.requests.push(UiRequest::UpdateLists);
            }
            if ui.lists_busy {
                h.spinner();
            }
        });
        if !ui.lists_status.is_empty() {
            c.label(RichText::new(&ui.lists_status).size(11.0).color(p.muted));
        }
        let info = browser.shield.engine_info();
        c.label(
            RichText::new(format!(
                "Engine: {} rule lines · {} · loaded in {} ms",
                info.rule_lines,
                if info.from_cache { "from cache" } else { "compiled" },
                info.build_ms
            ))
            .size(11.0)
            .color(p.faint),
        );
    });

    card(s, p, |c| {
        heading(c, p, "MY FILTERS");
        c.label(RichText::new("Adblock syntax, one rule per line. Examples: ||ads.example^  ·  example.com##.promo  ·  @@||allowed.example^").size(11.0).color(p.muted));
        let mut text = ui.custom_filters.take().unwrap_or_else(|| browser.shield.config().custom_filters.join("\n"));
        c.add(
            TextEdit::multiline(&mut text)
                .code_editor()
                .desired_rows(5)
                .desired_width(f32::INFINITY)
                .hint_text("||tracker.example^"),
        );
        let mut revert = false;
        c.horizontal(|h| {
            if h.button("Apply").clicked() {
                let n = browser.shield.set_custom_filters(&text);
                browser.toast(format!("{n} custom rules active"));
            }
            revert = h.small_button("Revert").clicked();
        });
        if !revert {
            ui.custom_filters = Some(text);
        }
    });
}

fn chip(ui: &mut Ui, p: &Palette, text: &str) {
    let g = ui.painter().layout_no_wrap(text.to_owned(), FontId::proportional(11.5), p.text);
    let (rect, _) = ui.allocate_exact_size(g.size() + vec2(16.0, 8.0), Sense::hover());
    ui.painter().rect_filled(rect, rect.height() / 2.0, p.hover);
    ui.painter().galley(rect.min + vec2(8.0, 4.0), g, p.text);
}

// ----- Library --------------------------------------------------------------------------

fn library_panel(s: &mut Ui, p: &Palette, browser: &mut Browser, ui: &mut UiState) {
    let idx = if ui.library_tab == LibraryTab::Bookmarks { 0 } else { 1 };
    if let Some(n) = segmented(s, p, "library", &["Bookmarks", "History"], idx) {
        ui.library_tab = if n == 0 { LibraryTab::Bookmarks } else { LibraryTab::History };
    }
    s.add_space(8.0);
    s.add(TextEdit::singleline(&mut ui.library_query).hint_text("Filter…").desired_width(f32::INFINITY));
    s.add_space(8.0);
    let q = ui.library_query.to_lowercase();
    let mut open: Option<String> = None;
    match ui.library_tab {
        LibraryTab::Bookmarks => {
            let items = browser.profile.bookmarks().unwrap_or_default();
            let items: Vec<_> = items
                .into_iter()
                .filter(|b| q.is_empty() || b.title.to_lowercase().contains(&q) || b.url.to_lowercase().contains(&q))
                .collect();
            if items.is_empty() {
                s.label(RichText::new("No bookmarks yet. Press Cmd+D on a page or click the star in the address bar.").color(p.muted));
            }
            for b in items {
                let action = row(s, p, Icon::StarFilled, if b.title.is_empty() { &b.url } else { &b.title }, &short_url(&b.url), "");
                match action {
                    RowAction::Open => open = Some(b.url.clone()),
                    RowAction::Delete => {
                        let _ = browser.profile.remove_bookmark(&b.url);
                    },
                    RowAction::None => {},
                }
            }
        },
        LibraryTab::History => {
            if browser.private {
                s.label(RichText::new("History is not recorded in private windows.").color(p.muted));
                return;
            }
            let items = if q.is_empty() {
                browser.profile.recent_history(200).unwrap_or_default()
            } else {
                browser.profile.search_history(&q, 200).unwrap_or_default()
            };
            if items.is_empty() {
                s.label(RichText::new("Nothing here yet.").color(p.muted));
            }
            let now = tern_store::now();
            for h in items {
                let ago = time_ago(now - h.last_visit);
                let action = row(s, p, Icon::Clock, if h.title.is_empty() { &h.url } else { &h.title }, &short_url(&h.url), &ago);
                match action {
                    RowAction::Open => open = Some(h.url.clone()),
                    RowAction::Delete => {
                        let _ = browser.profile.delete_history_entry(&h.url);
                    },
                    RowAction::None => {},
                }
            }
            s.add_space(10.0);
            if !ui.confirm_clear_history {
                if s.button("Clear browsing data…").clicked() {
                    ui.confirm_clear_history = true;
                }
            } else {
                let (history, site_data, cache) = &mut ui.clear_choices;
                s.checkbox(history, "Browsing history");
                s.checkbox(site_data, "Cookies and site data (signs you out of most sites)");
                s.checkbox(cache, "Cached images and files");
                s.label(
                    RichText::new("Cookies, site data and cache are cleared for all time. Site data covers localStorage, sessionStorage, Cache Storage and IndexedDB.")
                        .size(11.0)
                        .color(p.faint),
                );
                let (history, site_data, cache) = ui.clear_choices;
                s.label("Clear history from:");
                s.horizontal(|h| {
                    let now = tern_store::now();
                    for (label, since) in [("Last hour", now - 3600), ("Today", now - 86_400), ("Everything", 0)] {
                        if h.button(label).clicked() {
                            let msg = browser.clear_browsing_data(history.then_some(since), site_data, cache);
                            browser.toast(msg);
                            ui.confirm_clear_history = false;
                        }
                    }
                    if h.button("Cancel").clicked() {
                        ui.confirm_clear_history = false;
                    }
                });
            }
        },
    }
    if let Some(url) = open.and_then(|u| url::Url::parse(&u).ok()) {
        browser.navigate(url);
    }
}

enum RowAction {
    None,
    Open,
    Delete,
}

fn row(ui: &mut Ui, p: &Palette, icon: Icon, title: &str, detail: &str, right: &str) -> RowAction {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::click());
    let hover = resp.hovered();
    if hover {
        ui.painter().rect_filled(rect, 10.0, p.hover);
    }
    icons::paint(ui.painter(), Rect::from_center_size(rect.left_center() + vec2(14.0, 0.0), vec2(13.0, 13.0)), icon, p.muted);
    let text_clip = Rect::from_min_max(rect.min + vec2(30.0, 0.0), rect.max - vec2(if hover { 34.0 } else { 70.0 }, 0.0));
    let painter = ui.painter().with_clip_rect(text_clip);
    painter.text(text_clip.left_top() + vec2(0.0, 5.0), Align2::LEFT_TOP, title, FontId::proportional(12.5), p.text);
    painter.text(text_clip.left_bottom() + vec2(0.0, -5.0), Align2::LEFT_BOTTOM, detail, FontId::proportional(11.0), p.faint);
    let mut action = if resp.clicked() { RowAction::Open } else { RowAction::None };
    if hover {
        let del = Rect::from_center_size(rect.right_center() - vec2(16.0, 0.0), vec2(24.0, 24.0));
        let dr = ui.interact(del, resp.id.with("del"), Sense::click());
        if dr.hovered() {
            ui.painter().rect_filled(del, 8.0, p.line);
        }
        icons::paint(ui.painter(), del.shrink(6.0), Icon::Trash, if dr.hovered() { p.danger } else { p.muted });
        if dr.clicked() {
            action = RowAction::Delete;
        }
    } else if !right.is_empty() {
        ui.painter().text(rect.right_center() - vec2(8.0, 0.0), Align2::RIGHT_CENTER, right, FontId::proportional(11.0), p.faint);
    }
    action
}

fn time_ago(secs: i64) -> String {
    match secs {
        i64::MIN..=59 => "just now".into(),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}

// ----- Settings -------------------------------------------------------------------------

const SEARCH_ENGINES: &[(&str, &str)] = &[
    ("Google", "https://www.google.com/search?q=%s"),
    ("DuckDuckGo", "https://duckduckgo.com/?q=%s"),
    ("Startpage", "https://www.startpage.com/do/search?q=%s"),
    ("Mojeek", "https://www.mojeek.com/search?q=%s"),
    ("Ecosia", "https://www.ecosia.org/search?q=%s"),
    ("Bing", "https://www.bing.com/search?q=%s"),
];

fn settings_panel(s: &mut Ui, p: &Palette, browser: &mut Browser, ui: &mut UiState) {
    let mut changed = false;
    card(s, p, |c| {
        heading(c, p, "APPEARANCE");
        let idx = match browser.settings.theme {
            ThemePreference::System => 0,
            ThemePreference::Light => 1,
            ThemePreference::Dark => 2,
        };
        if let Some(n) = segmented(c, p, "theme", &["System", "Light", "Dark"], idx) {
            browser.settings.theme = [ThemePreference::System, ThemePreference::Light, ThemePreference::Dark][n];
            ui.requests.push(UiRequest::ThemeChanged);
            changed = true;
        }
        c.add_space(6.0);
        c.label(RichText::new("Workspace colour").size(12.0).color(p.muted));
        c.horizontal(|h| {
            for i in 0..crate::browser::ACCENT_COUNT {
                let (r, resp) = h.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
                let col = super::theme::accent(p.dark, i);
                h.painter().circle_filled(r.center(), 9.0, col);
                if browser.space().accent == i {
                    h.painter().circle_stroke(r.center(), 11.5, egui::Stroke::new(1.5, col));
                }
                if resp.clicked() {
                    browser.space_mut().accent = i;
                    browser.session_dirty = true;
                }
            }
        });
    });

    card(s, p, |c| {
        heading(c, p, "DOWNLOADS");
        let id = Id::new("download-dir-edit");
        let mut text: String = c
            .data(|d| d.get_temp::<String>(id))
            .unwrap_or_else(|| browser.downloads.dir().to_string_lossy().into_owned());
        let resp = c.add(TextEdit::singleline(&mut text).desired_width(f32::INFINITY).hint_text("Downloads folder"));
        if resp.changed() {
            c.data_mut(|d| d.insert_temp(id, text.clone()));
        }
        if resp.lost_focus() {
            c.data_mut(|d| d.remove::<String>(id));
            let default = crate::browser::download_dir(&tern_store::Settings::default());
            let chosen = (std::path::Path::new(text.trim()) != default).then(|| text.trim().to_owned());
            browser.set_download_dir(chosen);
        }
        c.label(RichText::new("Files are saved here without asking. Leave as the system folder to follow it.").size(11.0).color(p.faint));
    });

    card(s, p, |c| {
        heading(c, p, "SEARCH");
        let current = SEARCH_ENGINES.iter().find(|(_, u)| *u == browser.settings.search_url).map(|(n, _)| *n).unwrap_or("Custom");
        egui::ComboBox::from_id_salt("search-engine").selected_text(current).width(c.available_width()).show_ui(c, |m| {
            for (name, url) in SEARCH_ENGINES {
                if m.selectable_label(browser.settings.search_url == *url, *name).clicked() {
                    browser.settings.search_url = (*url).to_owned();
                    changed = true;
                }
            }
        });
    });

    card(s, p, |c| {
        heading(c, p, "STARTUP & PERFORMANCE");
        c.label(RichText::new("New tabs open").size(12.0));
        let id = Id::new("home-url-edit");
        let mut home: String = c.data(|d| d.get_temp::<String>(id)).unwrap_or_else(|| {
            if browser.settings.home_url == crate::browser::START_URL { String::new() } else { browser.settings.home_url.clone() }
        });
        let r = c.add(TextEdit::singleline(&mut home).desired_width(f32::INFINITY).hint_text("Tern start page (or a URL, e.g. https://example.com)"));
        if r.changed() {
            c.data_mut(|d| d.insert_temp(id, home.clone()));
        }
        if r.lost_focus() {
            c.data_mut(|d| d.remove::<String>(id));
            let trimmed = home.trim();
            let value = if trimmed.is_empty() {
                crate::browser::START_URL.to_owned()
            } else if trimmed.contains("://") {
                trimmed.to_owned()
            } else {
                format!("https://{trimmed}")
            };
            if url::Url::parse(&value).is_ok() || value == crate::browser::START_URL {
                browser.settings.home_url = value;
                changed = true;
            }
        }
        c.add_space(4.0);
        if c.checkbox(&mut browser.settings.restore_session, "Restore tabs and workspaces on launch").changed() {
            changed = true;
        }
        if c.checkbox(&mut browser.settings.show_bookmarks_bar, "Show bookmarks bar (Cmd+Shift+B)").changed() {
            changed = true;
        }
        c.add_space(4.0);
        c.label(RichText::new("Unload background tabs after").size(12.0));
        let mut minutes = browser.settings.discard_after_minutes;
        let hint = if minutes == 0 { "never" } else { "" };
        let r = c.add(egui::Slider::new(&mut minutes, 0..=120).suffix(" min").text(hint));
        if r.changed() {
            browser.settings.discard_after_minutes = minutes;
            changed = true;
        }
        let tabs: usize = browser.spaces.iter().map(|w| w.tabs.len()).sum();
        c.label(
            RichText::new(format!(
                "{} of {} tabs are loaded. Hidden tabs are throttled; unloaded tabs use no engine memory and reload when opened.",
                browser.live_webviews(),
                tabs
            ))
            .size(11.0)
            .color(p.faint),
        );
    });

    card(s, p, |c| {
        heading(c, p, "PRIVACY");
        if c.button("Open a private window").clicked() {
            ui.requests.push(UiRequest::NewPrivateWindow);
        }
        c.label(RichText::new("Private windows run in a separate process with an in-memory profile: no history, cookies, cache or site data reach disk.").size(11.0).color(p.faint));
    });

    card(s, p, |c| {
        heading(c, p, "SITE PERMISSIONS");
        let entries = browser.profile.site_permissions().unwrap_or_default();
        if entries.is_empty() {
            c.label(RichText::new("No site has a remembered permission.").size(12.0).color(p.muted));
        }
        let mut revoke = None;
        for e in &entries {
            c.horizontal(|h| {
                h.vertical(|v| {
                    v.label(RichText::new(crate::permissions::display_origin(&e.origin)).size(12.5));
                    let state = if e.allow { "Allowed" } else { "Blocked" };
                    let color = if e.allow { p.good } else { p.danger };
                    v.label(RichText::new(format!("{} · {state}", crate::permissions::title(&e.permission))).size(11.0).color(color));
                });
                h.with_layout(egui::Layout::right_to_left(egui::Align::Center), |r| {
                    if r.small_button("Reset").on_hover_text("Forget this decision; the site will ask again").clicked() {
                        revoke = Some((e.origin.clone(), e.permission.clone()));
                    }
                });
            });
        }
        if let Some((origin, key)) = revoke {
            browser.revoke_permission(&origin, &key);
        }
        let note = if browser.private {
            "Decisions made in this private window are forgotten when it closes."
        } else {
            "Sites ask before keeping data persistently or showing notifications. Camera, microphone and location are not available in Tern and are always blocked."
        };
        c.label(RichText::new(note).size(11.0).color(p.faint));
    });

    card(s, p, |c| {
        heading(c, p, "ABOUT");
        c.label(RichText::new(format!("Tern {}", env!("CARGO_PKG_VERSION"))).strong());
        c.label(RichText::new("Rendering by Servo 0.8 · Blocking by adblock-rust 0.13 (Brave, MPL-2.0) · UI by egui").size(11.0).color(p.muted));
        if let Some(dir) = browser.profile.dir() {
            c.label(RichText::new(format!("Profile: {}", dir.display())).size(11.0).color(p.faint));
        }
    });

    if changed {
        browser.profile.save_settings(&browser.settings);
    }
    let _ = Color32::TRANSPARENT;
}

// ----- Media ----------------------------------------------------------------------------

fn media_panel(s: &mut Ui, p: &Palette) {
    s.ctx().request_repaint_after(std::time::Duration::from_millis(500));
    card(s, p, |c| {
        heading(c, p, "ENGINE");
        c.label(format!("GStreamer {}", tern_media::gstreamer_version()));
        c.label(
            RichText::new("Decoders are chosen by GStreamer per stream. 'Hardware' is shown only for decoders that require the hardware path and have actually produced frames.")
                .size(11.0)
                .color(p.faint),
        );
    });
    let pipelines = tern_media::relay::snapshot_all();
    if pipelines.is_empty() {
        s.label(RichText::new("No media has played yet in this window.").color(p.muted));
    }
    for m in pipelines.iter().rev() {
        card(s, p, |c| {
            let state = if m.active { "PLAYING" } else { "IDLE" };
            heading(c, p, &format!("PLAYER {} · {state}", m.pipeline.split('@').nth(1).unwrap_or("").to_uppercase()));
            for d in &m.decoders {
                let active = d.frames_out > 0;
                c.horizontal(|h| {
                    let tag = if !active { "unused / rejected" } else if d.hardware { "HARDWARE" } else { "software" };
                    let col = if !active { p.faint } else if d.hardware { p.good } else { p.text };
                    h.label(RichText::new(&d.factory).strong().color(if active { p.text } else { p.faint }));
                    h.label(RichText::new(tag).size(11.0).color(col));
                });
                if active {
                    c.label(RichText::new(format!("{} · {} frames", d.family, d.frames_out)).size(11.0).color(p.muted));
                    let mem = if d.output_caps.contains("GLMemory") { "GPU memory" } else { "system memory" };
                    let fmt = d.output_caps.split("format=(string)").nth(1).and_then(|x| x.split(',').next()).unwrap_or("?");
                    c.label(RichText::new(format!("output: {fmt} in {mem}")).size(11.0).color(p.faint));
                }
            }
            c.add_space(4.0);
            c.horizontal_wrapped(|h| {
                for (k, v) in [
                    ("fps", format!("{:.0}", m.sink_fps)),
                    ("frames", m.frames_at_sink.to_string()),
                    ("late", m.late_frames.to_string()),
                    ("dropped (QoS)", m.qos_dropped.to_string()),
                    ("buffer", format!("{}%", m.buffering_percent.max(0))),
                    ("rebuffers", m.rebuffer_events.to_string()),
                    ("first frame ms", m.first_frame_ms.map(|v| format!("{v:.0}")).unwrap_or("-".into())),
                ] {
                    h.vertical(|v2| {
                        v2.label(RichText::new(v).size(15.0).color(p.accent));
                        v2.label(RichText::new(k).size(10.5).color(p.muted));
                    });
                    h.add_space(10.0);
                }
            });
            for e in &m.errors {
                c.label(RichText::new(e).size(11.0).color(p.danger));
            }
        });
    }
}

// ----- Downloads ------------------------------------------------------------------------

enum DownloadAction {
    Open(std::path::PathBuf),
    Reveal(std::path::PathBuf),
    Cancel(i64),
    Retry(i64),
    Remove(i64),
}

fn downloads_panel(s: &mut Ui, p: &Palette, browser: &mut Browser) {
    use tern_downloads::{State, format_bytes};
    if browser.downloads.active_count() > 0 {
        s.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }
    let mut action = None;
    let mut clear = false;
    s.horizontal(|h| {
        h.with_layout(egui::Layout::right_to_left(egui::Align::Center), |h| {
            if h.small_button("Clear").on_hover_text("Remove finished entries from the list (files stay)").clicked() {
                clear = true;
            }
            if icon_button(h, p, Icon::Folder, 24.0, true, false, "Open downloads folder").clicked() {
                crate::browser::open_path(browser.downloads.dir());
            }
            h.with_layout(egui::Layout::left_to_right(egui::Align::Center), |h| {
                let dir = short_path(browser.downloads.dir());
                h.add(egui::Label::new(RichText::new(&dir).size(11.5).color(p.muted)).truncate()).on_hover_text(dir);
            });
        });
    });
    s.add_space(6.0);
    if browser.downloads.items().next().is_none() {
        s.label(RichText::new("No downloads yet.").color(p.muted));
    }
    for d in browser.downloads.items() {
        card(s, p, |c| {
            let done = d.state == State::Completed;
            let title = c.add(
                egui::Label::new(RichText::new(&d.filename).strong().color(if done || d.state == State::InProgress { p.text } else { p.muted }))
                    .truncate()
                    .sense(Sense::click()),
            );
            if done && title.on_hover_text("Open").double_clicked() {
                if let Some(path) = &d.path {
                    action = Some(DownloadAction::Open(path.clone()));
                }
            }
            c.label(RichText::new(short_url(&d.request.url)).size(11.0).color(p.faint));
            if d.state == State::InProgress {
                let frac = d.fraction();
                let (bar, _) = c.allocate_exact_size(vec2(c.available_width(), 6.0), Sense::hover());
                c.painter().rect_filled(bar, 3.0, p.line);
                match frac {
                    Some(f) => {
                        c.painter().rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * f, bar.height())), 3.0, p.accent);
                    },
                    None => {
                        // Unknown size: a sliding segment.
                        let t = (c.input(|i| i.time) * 0.7).fract() as f32;
                        let x = bar.left() + (bar.width() - 60.0) * t;
                        c.painter().rect_filled(Rect::from_min_size(pos2(x, bar.top()), vec2(60.0, bar.height())), 3.0, p.accent);
                    },
                }
            }
            let status = match d.state {
                State::InProgress => {
                    let size = match d.total {
                        Some(t) => format!("{} of {}", format_bytes(d.received), format_bytes(t)),
                        None => format_bytes(d.received),
                    };
                    if d.rate > 1.0 {
                        let eta = d.total.map(|t| t.saturating_sub(d.received) as f64 / d.rate);
                        let eta = eta.map(|e| format!(" · {} left", format_duration(e))).unwrap_or_default();
                        format!("{size} · {}/s{eta}", format_bytes(d.rate as u64))
                    } else {
                        size
                    }
                },
                State::Completed => format_bytes(d.total.unwrap_or(d.received)),
                State::Cancelled => "Cancelled".to_owned(),
                State::Failed => {
                    let partial = if d.can_resume() { format!(" · {} saved, can resume", format_bytes(d.received)) } else { String::new() };
                    format!("Failed: {}{partial}", d.error.as_deref().unwrap_or("error"))
                },
            };
            let status_color = if d.state == State::Failed { p.danger } else { p.muted };
            c.label(RichText::new(status).size(11.5).color(status_color));
            c.horizontal(|h| {
                match d.state {
                    State::InProgress => {
                        if h.small_button("Cancel").clicked() {
                            action = Some(DownloadAction::Cancel(d.id));
                        }
                    },
                    State::Completed => {
                        if let Some(path) = &d.path {
                            let exists = path.exists();
                            if h.add_enabled(exists, egui::Button::new("Open").small()).clicked() {
                                action = Some(DownloadAction::Open(path.clone()));
                            }
                            if h.add_enabled(exists, egui::Button::new("Show in folder").small()).clicked() {
                                action = Some(DownloadAction::Reveal(path.clone()));
                            }
                            if !exists {
                                h.label(RichText::new("File moved or deleted").size(11.0).color(p.faint));
                            }
                        }
                    },
                    State::Failed | State::Cancelled => {
                        let label = if d.can_resume() { "Resume" } else { "Retry" };
                        if h.small_button(label).clicked() {
                            action = Some(DownloadAction::Retry(d.id));
                        }
                        if d.state == State::Failed && d.can_resume() && h.small_button("Discard").clicked() {
                            action = Some(DownloadAction::Cancel(d.id));
                        }
                    },
                }
                if d.state != State::InProgress {
                    h.with_layout(egui::Layout::right_to_left(egui::Align::Center), |h| {
                        if icon_button(h, p, Icon::Close, 22.0, true, false, "Remove from list").clicked() {
                            action = Some(DownloadAction::Remove(d.id));
                        }
                    });
                }
            });
        });
    }
    if clear {
        browser.clear_downloads();
    }
    match action {
        Some(DownloadAction::Open(path)) => crate::browser::open_path(&path),
        Some(DownloadAction::Reveal(path)) => crate::browser::reveal_path(&path),
        Some(DownloadAction::Cancel(id)) => browser.cancel_download(id),
        Some(DownloadAction::Retry(id)) => browser.retry_download(id),
        Some(DownloadAction::Remove(id)) => browser.remove_download(id),
        None => {},
    }
}

fn short_path(path: &std::path::Path) -> String {
    let home = dirs::home_dir();
    match home.as_deref().and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

fn format_duration(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    match s {
        0..=59 => format!("{s} s"),
        60..=3599 => format!("{} min", s / 60),
        _ => format!("{} h {} min", s / 3600, (s % 3600) / 60),
    }
}
