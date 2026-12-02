//! Top bar (workspace switcher, navigation, omnibox), tab strip and loading indicator.

use egui::text::CCursor;
use egui::text_selection::CCursorRange;
use egui::{
    Align, Align2, Area, Color32, CornerRadius, FontId, Frame, Id, Key, Margin, Modifiers, Order, Panel, Rect,
    Sense, Stroke, StrokeKind, TextEdit, Ui, pos2, vec2,
};
use servo::LoadStatus;
use tern_shield::SiteMode;
use tern_store::SuggestionKind;

use super::icons::{self, Icon};
use super::{Panel as DrawerPanel, UiRequest, UiState, icon_button, short_url, tab_favicon, theme};
use crate::browser::{Browser, START_URL};

const BAR_HEIGHT: f32 = 46.0;
const STRIP_HEIGHT: f32 = 38.0;
const OMNIBOX_ID: &str = "tern-omnibox";

fn traffic_light_inset() -> f32 {
    if cfg!(target_os = "macos") { 78.0 } else { 10.0 }
}

pub fn top_bar(root: &mut Ui, browser: &mut Browser, ui: &mut UiState) {
    let p = *ui.palette();
    Panel::top("tern-top-bar")
        .exact_size(BAR_HEIGHT)
        .show_separator_line(false)
        .frame(Frame::NONE.fill(p.bar).inner_margin(Margin { left: traffic_light_inset() as i8, right: 10, top: 0, bottom: 0 }))
        .show(root, |bar| {
            // Empty bar space drags the window (the bar doubles as the title bar).
            let drag = bar.interact(bar.max_rect(), Id::new("tern-bar-drag"), Sense::click_and_drag());
            if drag.drag_started() {
                let _ = browser.window.drag_window();
            }
            if drag.double_clicked() {
                browser.window.set_maximized(!browser.window.is_maximized());
            }

            bar.horizontal_centered(|bar| {
                bar.spacing_mut().item_spacing.x = 4.0;
                workspace_pill(bar, browser, ui);
                bar.add_space(6.0);

                let (back, forward, loading) = browser
                    .active_tab()
                    .map(|t| (t.can_back, t.can_forward, t.is_loading()))
                    .unwrap_or_default();
                if icon_button(bar, &p, Icon::Back, 30.0, back, false, "Back  Cmd+[").clicked() {
                    browser.go_back();
                }
                if icon_button(bar, &p, Icon::Forward, 30.0, forward, false, "Forward  Cmd+]").clicked() {
                    browser.go_forward();
                }
                let reload_icon = if loading { Icon::Stop } else { Icon::Reload };
                if icon_button(bar, &p, reload_icon, 30.0, true, false, "Reload  Cmd+R").clicked() {
                    browser.reload();
                }
                bar.add_space(8.0);

                let right_width = if ui.private { 5.0 * 34.0 + 70.0 } else { 5.0 * 34.0 };
                let available = bar.available_width() - right_width;
                let width = available.clamp(200.0, 860.0);
                let lead = ((available - width) / 2.0).max(0.0);
                bar.add_space(lead);
                omnibox(bar, browser, ui, width);
                bar.add_space(lead + 8.0);

                if ui.private {
                    private_badge(bar, &p);
                }
                super::extensions::toolbar_buttons(bar, &p, browser);
                let shield_active = ui.panel == Some(DrawerPanel::Shield);
                if icon_button(bar, &p, Icon::Shield, 30.0, true, shield_active, "Shield  Shift+Cmd+S").clicked() {
                    ui.toggle_panel(DrawerPanel::Shield);
                }
                let lib_active = ui.panel == Some(DrawerPanel::Library);
                if icon_button(bar, &p, Icon::Library, 30.0, true, lib_active, "Library  Cmd+Y").clicked() {
                    ui.toggle_panel(DrawerPanel::Library);
                }
                let dl_active = ui.panel == Some(DrawerPanel::Downloads);
                let dl = icon_button(bar, &p, Icon::Download, 30.0, true, dl_active, "Downloads  Shift+Cmd+J");
                downloads_badge(bar, &p, dl.rect, browser);
                if dl.clicked() {
                    browser.downloads_attention = None;
                    ui.toggle_panel(DrawerPanel::Downloads);
                }
                let set_active = ui.panel == Some(DrawerPanel::Settings);
                if icon_button(bar, &p, Icon::Gear, 30.0, true, set_active, "Settings  Cmd+,").clicked() {
                    ui.toggle_panel(DrawerPanel::Settings);
                }
                let menu = icon_button(bar, &p, Icon::Dots, 30.0, true, false, "");
                egui::Popup::menu(&menu).show(|m| {
                    m.set_min_width(200.0);
                    if m.button("New tab            Cmd+T").clicked() {
                        browser.open_tab(None, true);
                        ui.focus_omnibox = true;
                    }
                    if m.button("New window        Cmd+N").clicked() {
                        if let Ok(exe) = std::env::current_exe() {
                            let _ = std::process::Command::new(exe).spawn();
                        }
                    }
                    if m.button("New private window  Shift+Cmd+N").clicked() {
                        ui.requests.push(UiRequest::NewPrivateWindow);
                    }
                    m.separator();
                    if m.button("Extensions        Shift+Cmd+E").clicked() {
                        ui.toggle_panel(DrawerPanel::Extensions);
                    }
                    if m.button("Media playback stats").clicked() {
                        ui.toggle_panel(DrawerPanel::Media);
                    }
                    if m.button("Reopen closed tab  Shift+Cmd+T").clicked() {
                        browser.reopen_closed();
                    }
                    if m.button("Bookmark this page  Cmd+D").clicked() {
                        super::toggle_bookmark(browser);
                    }
                    m.separator();
                    if m.button("Quit Tern            Cmd+Q").clicked() {
                        ui.requests.push(UiRequest::Quit);
                    }
                });
            });
        });
}

/// Progress ring around the downloads button while transfers run, and a brief pulse when
/// one starts.
fn downloads_badge(ui: &mut Ui, p: &theme::Palette, rect: Rect, browser: &Browser) {
    let active: Vec<_> = browser.downloads.items().filter(|d| d.state == tern_downloads::State::InProgress).collect();
    let painter = ui.painter();
    if !active.is_empty() {
        let (got, total) = active.iter().fold((0u64, 0u64), |(g, t), d| (g + d.received, t + d.total.unwrap_or(0)));
        let c = rect.center();
        let r = rect.width() * 0.46;
        painter.circle_stroke(c, r, egui::Stroke::new(2.0, p.line));
        if total > 0 {
            let frac = (got as f32 / total as f32).clamp(0.0, 1.0);
            let n = 48;
            let pts: Vec<_> = (0..=((n as f32 * frac) as usize))
                .map(|i| {
                    let a = -std::f32::consts::FRAC_PI_2 + i as f32 / n as f32 * std::f32::consts::TAU;
                    c + vec2(a.cos(), a.sin()) * r
                })
                .collect();
            painter.add(egui::Shape::line(pts, egui::Stroke::new(2.0, p.accent)));
        } else {
            icons::spinner(painter, rect.expand(2.0), p.accent, ui.input(|i| i.time));
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    } else if let Some(t) = browser.downloads_attention {
        let age = t.elapsed().as_secs_f32();
        if age < 1.2 {
            painter.circle_stroke(rect.center(), rect.width() * (0.4 + age * 0.3), egui::Stroke::new(2.0, p.accent.gamma_multiply(1.0 - age / 1.2)));
            ui.ctx().request_repaint();
        }
    }
}

fn private_badge(ui: &mut Ui, p: &theme::Palette) {
    let (rect, _) = ui.allocate_exact_size(vec2(66.0, 24.0), Sense::hover());
    ui.painter().rect_filled(rect, 12.0, p.private.gamma_multiply(0.18));
    icons::paint(ui.painter(), Rect::from_center_size(rect.left_center() + vec2(13.0, 0.0), vec2(14.0, 14.0)), Icon::Mask, p.private);
    ui.painter().text(rect.left_center() + vec2(24.0, 0.0), Align2::LEFT_CENTER, "Private", FontId::proportional(11.5), p.private);
}

fn workspace_pill(bar: &mut Ui, browser: &mut Browser, ui: &mut UiState) {
    let p = *ui.palette();
    let name = browser.space().name.clone();
    let galley = bar.painter().layout_no_wrap(name, FontId::proportional(12.5), p.text);
    let width = galley.size().x + 34.0;
    let (rect, resp) = bar.allocate_exact_size(vec2(width, 28.0), Sense::click());
    let hover = bar.ctx().animate_bool_with_time(resp.id, resp.hovered() || ui.workspace_menu, 0.12);
    bar.painter().rect_filled(rect, 14.0, p.raised.lerp_to_gamma(p.hover, hover));
    bar.painter().circle_filled(rect.left_center() + vec2(14.0, 0.0), 4.5, p.accent);
    bar.painter().galley(rect.left_center() + vec2(25.0, -galley.size().y / 2.0), galley, p.text);
    if resp.clicked() {
        ui.workspace_menu = !ui.workspace_menu;
    }
    let resp = resp.on_hover_text("Workspaces");

    if !ui.workspace_menu {
        return;
    }
    let area = Area::new(Id::new("tern-workspaces"))
        .order(Order::Foreground)
        .fixed_pos(rect.left_bottom() + vec2(0.0, 6.0))
        .show(bar.ctx(), |m| {
            Frame::popup(m.style()).fill(p.surface).inner_margin(Margin::same(8)).show(m, |m| {
                m.set_width(240.0);
                m.label(egui::RichText::new("WORKSPACES").size(10.5).color(p.faint));
                m.add_space(2.0);
                let mut switch = None;
                let mut remove = None;
                for (i, ws) in browser.spaces.iter_mut().enumerate() {
                    m.horizontal(|row| {
                        let (dot, _) = row.allocate_exact_size(vec2(12.0, 22.0), Sense::hover());
                        row.painter().circle_filled(dot.center(), 4.5, theme::accent(p.dark, ws.accent));
                        if let Some((ri, text)) = &mut ui.renaming {
                            if *ri == i {
                                let r = row.add(TextEdit::singleline(text).desired_width(140.0));
                                r.request_focus();
                                if r.lost_focus() {
                                    if !text.trim().is_empty() {
                                        ws.name = text.trim().to_owned();
                                    }
                                    ui.renaming = None;
                                }
                                return;
                            }
                        }
                        let label = format!("{}  ·  {}", ws.name, ws.tabs.len());
                        let r = row.selectable_label(i == browser.active_space, label);
                        if r.clicked() {
                            switch = Some(i);
                        }
                        if r.double_clicked() {
                            ui.renaming = Some((i, ws.name.clone()));
                        }
                        r.context_menu(|c| {
                            if c.button("Rename").clicked() {
                                ui.renaming = Some((i, ws.name.clone()));
                                c.close();
                            }
                            if c.button("Change colour").clicked() {
                                ws.accent = (ws.accent + 1) % crate::browser::ACCENT_COUNT;
                            }
                            if c.button("Delete workspace").clicked() {
                                remove = Some(i);
                                c.close();
                            }
                        });
                    });
                }
                m.separator();
                if m.button("+  New workspace").clicked() {
                    browser.add_workspace();
                    ui.workspace_menu = false;
                }
                m.label(egui::RichText::new("Double-click to rename · right-click for more").size(10.5).color(p.faint));
                if let Some(i) = switch {
                    browser.switch_workspace(i);
                    ui.workspace_menu = false;
                }
                if let Some(i) = remove {
                    browser.remove_workspace(i);
                }
            });
        });
    ui.blockers.push(area.response.rect);
    if area.response.clicked_elsewhere() && !resp.clicked() && !resp.hovered() && ui.renaming.is_none() {
        ui.workspace_menu = false;
    }
}

fn omnibox(bar: &mut Ui, browser: &mut Browser, ui: &mut UiState, width: f32) {
    let p = *ui.palette();
    let id = Id::new(OMNIBOX_ID);
    let ctx = bar.ctx().clone();

    // Keep the text in sync with the active tab unless the user is editing.
    let focused = ctx.memory(|m| m.has_focus(id));
    let tab_id = browser.active_tab().map(|t| t.id);
    let tab_url = browser.active_tab().map(|t| if t.is_start_page() { String::new() } else { t.url.clone() });
    if !focused && (ui.omnibox_tab != tab_id || tab_url.as_deref() != Some(ui.omnibox.as_str())) {
        ui.omnibox = tab_url.unwrap_or_default();
        ui.omnibox_tab = tab_id;
    }

    // A navigation that did not come from the omnibox (link, start page, script) ends editing.
    if focused {
        let current = browser.active_tab().map(|t| t.url.clone());
        match &ui.omnibox_focus_url {
            None => ui.omnibox_focus_url = current,
            Some(u) if Some(u) != current.as_ref() => {
                ctx.memory_mut(|m| m.surrender_focus(id));
                ui.omnibox_focus_url = None;
                ui.omnibox = browser.active_tab().map(|t| t.url.clone()).unwrap_or_default();
                ui.omnibox_tab = tab_id;
            },
            _ => {},
        }
    } else {
        ui.omnibox_focus_url = None;
    }
    let (rect, _) = bar.allocate_exact_size(vec2(width, 32.0), Sense::hover());
    let glow = ctx.animate_bool_with_time(id.with("focus"), focused, 0.15);
    if glow > 0.0 {
        bar.painter().add(p.aura(glow).as_shape(rect, 16.0));
    }
    let fill = p.surface.lerp_to_gamma(if p.dark { p.raised } else { Color32::WHITE }, glow);
    bar.painter().rect(
        rect,
        CornerRadius::same(16),
        fill,
        Stroke::new(1.0 + glow * 0.5, p.line.lerp_to_gamma(p.accent, glow)),
        StrokeKind::Inside,
    );

    // Leading glyph: secure/insecure/search.
    let lead = Rect::from_center_size(rect.left_center() + vec2(18.0, 0.0), vec2(14.0, 14.0));
    let page_url = browser.active_tab().map(|t| t.url.clone()).unwrap_or_default();
    let lead_icon = if focused || page_url.is_empty() || page_url == START_URL { Icon::Search } else { Icon::Globe };
    let lead_color = if page_url.starts_with("http://") && !focused { p.danger } else { p.muted };
    icons::paint(bar.painter(), lead, lead_icon, lead_color);

    // Trailing: bookmark star and shield badge.
    let on_page = !page_url.is_empty() && page_url != START_URL;
    let mut trailing = 8.0;
    if on_page {
        let blocked = browser.active_tab().map(|t| t.blocked).unwrap_or(0);
        let mode = browser.shield.site_mode(&page_url);
        let off = mode == SiteMode::Allow || browser.shield.config().protection == tern_shield::Protection::Off;
        let label = if off { "off".to_owned() } else { blocked.to_string() };
        let galley = bar.painter().layout_no_wrap(label, FontId::proportional(11.5), if off { p.muted } else { p.on_accent });
        let badge_w = galley.size().x + 30.0;
        let badge = Rect::from_min_size(pos2(rect.right() - trailing - badge_w, rect.center().y - 11.0), vec2(badge_w, 22.0));
        let resp = bar.interact(badge, id.with("shield"), Sense::click());
        let bg = if off { p.hover } else { p.accent };
        let hover = ctx.animate_bool_with_time(resp.id, resp.hovered(), 0.12);
        bar.painter().rect_filled(badge, 11.0, bg.gamma_multiply(0.85 + hover * 0.15));
        let ic = Rect::from_center_size(badge.left_center() + vec2(12.0, 0.0), vec2(13.0, 13.0));
        icons::paint(bar.painter(), ic, if off { Icon::ShieldOff } else { Icon::Shield }, if off { p.muted } else { p.on_accent });
        bar.painter().galley(badge.left_center() + vec2(22.0, -galley.size().y / 2.0), galley, p.text);
        if resp.on_hover_text("Shield for this site").clicked() {
            ui.toggle_panel(DrawerPanel::Shield);
        }
        trailing += badge_w + 4.0;

        let starred = browser.profile.is_bookmarked(&page_url).unwrap_or(false);
        let star = Rect::from_center_size(pos2(rect.right() - trailing - 12.0, rect.center().y), vec2(24.0, 24.0));
        let resp = bar.interact(star, id.with("star"), Sense::click());
        if resp.hovered() {
            bar.painter().rect_filled(star, 12.0, p.hover);
        }
        icons::paint(
            bar.painter(),
            star.shrink(5.0),
            if starred { Icon::StarFilled } else { Icon::Star },
            if starred { p.accent } else { p.muted },
        );
        if resp.on_hover_text("Bookmark  Cmd+D").clicked() {
            super::toggle_bookmark(browser);
        }
        trailing += 28.0;
    }

    // Arrow keys drive the suggestion list rather than the caret.
    if focused && !ui.suggestions.is_empty() {
        let n = ui.suggestions.len() + 1;
        if bar.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown)) {
            ui.selected = Some(ui.selected.map_or(0, |s| (s + 1) % n));
        }
        if bar.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp)) {
            ui.selected = Some(ui.selected.map_or(n - 1, |s| (s + n - 1) % n));
        }
    }
    let escape = focused && bar.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));

    let text_rect = Rect::from_min_max(pos2(rect.left() + 34.0, rect.top()), pos2(rect.right() - trailing, rect.bottom()));
    // At rest the address reads as its site: the host in full colour, the rest receded.
    let emphasize = !focused && on_page;
    let mut layouter = |u: &Ui, text: &dyn egui::TextBuffer, _wrap: f32| {
        let text = text.as_str();
        let mut job = egui::text::LayoutJob::default();
        let font = FontId::proportional(13.5);
        let fmt = |color: Color32| egui::TextFormat { font_id: font.clone(), color, valign: Align::Center, ..Default::default() };
        let host_range = if emphasize { host_span(text) } else { None };
        match host_range {
            Some((a, b)) => {
                job.append(&text[..a], 0.0, fmt(p.faint));
                job.append(&text[a..b], 0.0, fmt(p.text));
                job.append(&text[b..], 0.0, fmt(p.muted));
            },
            None => job.append(text, 0.0, fmt(p.text)),
        }
        u.ctx().fonts_mut(|f| f.layout_job(job))
    };
    let edit = TextEdit::singleline(&mut ui.omnibox)
        .id(id)
        .layouter(&mut layouter)
        .frame(Frame::NONE)
        .hint_text(egui::RichText::new("Search or enter address").color(p.faint))
        .font(FontId::proportional(13.5))
        .text_color(p.text)
        .vertical_align(Align::Center)
        .desired_width(text_rect.width());
    // A detached child keeps the bar's layout cursor after the whole omnibox.
    let mut field = bar.new_child(egui::UiBuilder::new().max_rect(text_rect).layout(egui::Layout::left_to_right(Align::Center)));
    let resp = field.add(edit);

    if ui.focus_omnibox {
        ui.focus_omnibox = false;
        resp.request_focus();
        select_all(&ctx, id, ui.omnibox.chars().count());
    } else if resp.gained_focus() {
        select_all(&ctx, id, ui.omnibox.chars().count());
    }
    if resp.changed() {
        ui.selected = None;
    }
    if focused && ui.suggestion_query != ui.omnibox {
        ui.suggestion_query = ui.omnibox.clone();
        ui.suggestions = browser.profile.suggest(&ui.omnibox, 6).unwrap_or_default();
    }
    if escape {
        ui.omnibox_tab = None; // forces a resync to the page URL
        ui.suggestions.clear();
        resp.surrender_focus();
    }
    let enter = resp.lost_focus() && bar.input(|i| i.key_pressed(Key::Enter));
    if enter {
        let target = match ui.selected {
            Some(i) if i > 0 => ui.suggestions.get(i - 1).map(|s| s.url.clone()),
            _ => None,
        };
        let input = target.unwrap_or_else(|| ui.omnibox.clone());
        if let Some(url) = browser.resolve_input(&input) {
            browser.navigate(url);
        }
        ui.omnibox_tab = None;
        ui.suggestions.clear();
        ui.suggestion_query.clear();
    }
    ui.omnibox_had_focus = focused || resp.has_focus();
    // Remember where the omnibox is so suggestions can hang below it.
    ctx.data_mut(|d| d.insert_temp(id.with("rect"), rect));
}

/// Byte range of the registrable-looking host in a URL (after the scheme and any `www.`).
fn host_span(url: &str) -> Option<(usize, usize)> {
    let start = url.find("://")? + 3;
    let rest = &url[start..];
    let end = start + rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let start = if url[start..end].starts_with("www.") { start + 4 } else { start };
    (start < end).then_some((start, end))
}

fn select_all(ctx: &egui::Context, id: Id, len: usize) {
    if let Some(mut state) = TextEdit::load_state(ctx, id) {
        state.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(len))));
        TextEdit::store_state(ctx, id, state);
    }
}

pub fn omnibox_suggestions(root: &mut Ui, browser: &mut Browser, ui: &mut UiState) {
    let ctx = root.ctx().clone();
    let id = Id::new(OMNIBOX_ID);
    let Some(rect) = ctx.data(|d| d.get_temp::<Rect>(id.with("rect"))) else { return };
    let popup_id = id.with("popup");
    let pointer_over_popup = ctx
        .data(|d| d.get_temp::<Rect>(popup_id))
        .zip(ctx.pointer_latest_pos())
        .is_some_and(|(r, pos)| r.contains(pos));
    if !(ui.omnibox_had_focus || pointer_over_popup) || ui.omnibox.trim().is_empty() {
        // Forget where the list was: otherwise hovering that area later (it hangs over the
        // tab strip) would bring the list back and swallow tab clicks. The hover check only
        // exists to keep the list alive for the click that takes focus from the omnibox.
        ctx.data_mut(|d| d.remove::<Rect>(popup_id));
        return;
    }
    let p = *ui.palette();
    let typed = ui.omnibox.trim().to_owned();
    let resolved = browser.resolve_input(&typed);
    let search_prefix = browser.settings.search_url.split("%s").next().unwrap_or("").to_owned();
    let is_search = resolved.as_ref().is_none_or(|u| u.as_str().starts_with(&search_prefix));
    let mut chosen: Option<String> = None;
    let area = Area::new(popup_id)
        .order(Order::Foreground)
        .fixed_pos(rect.left_bottom() + vec2(0.0, 6.0))
        .show(&ctx, |a| {
            Frame::popup(a.style()).fill(p.surface).corner_radius(CornerRadius::same(14)).inner_margin(Margin::same(6)).show(a, |a| {
                a.set_width(rect.width() - 12.0);
                let first_label = if is_search { format!("Search for “{typed}”") } else { format!("Go to {typed}") };
                if suggestion_row(a, &p, if is_search { Icon::Search } else { Icon::Globe }, &first_label, "", ui.selected == Some(0) || ui.selected.is_none()).clicked() {
                    chosen = Some(typed.clone());
                }
                for (i, s) in ui.suggestions.iter().enumerate() {
                    let icon = match s.kind {
                        SuggestionKind::Bookmark => Icon::StarFilled,
                        SuggestionKind::History => Icon::Clock,
                    };
                    let title = if s.title.is_empty() { short_url(&s.url) } else { s.title.clone() };
                    if suggestion_row(a, &p, icon, &title, &short_url(&s.url), ui.selected == Some(i + 1)).clicked() {
                        chosen = Some(s.url.clone());
                    }
                }
            });
        });
    ctx.data_mut(|d| d.insert_temp(popup_id, area.response.rect));
    ui.blockers.push(area.response.rect);
    if let Some(target) = chosen {
        if let Some(url) = browser.resolve_input(&target) {
            browser.navigate(url);
        }
        ui.omnibox_tab = None;
        ui.suggestions.clear();
        ui.suggestion_query.clear();
        ui.omnibox_had_focus = false;
        ctx.memory_mut(|m| m.surrender_focus(id));
        ctx.data_mut(|d| d.remove::<Rect>(popup_id));
    }
}

fn suggestion_row(ui: &mut Ui, p: &theme::Palette, icon: Icon, title: &str, detail: &str, selected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
    let hover = resp.hovered() || selected;
    if hover {
        ui.painter().rect_filled(rect, 9.0, if selected { p.accent_soft } else { p.hover });
    }
    let ic = Rect::from_center_size(rect.left_center() + vec2(16.0, 0.0), vec2(14.0, 14.0));
    icons::paint(ui.painter(), ic, icon, if selected { p.accent } else { p.muted });
    let title_galley = ui.painter().layout_no_wrap(title.to_owned(), FontId::proportional(13.0), p.text);
    let tw = title_galley.size().x.min(rect.width() * 0.6);
    let clip = Rect::from_min_max(rect.min + vec2(32.0, 0.0), pos2(rect.min.x + 32.0 + tw, rect.max.y));
    ui.painter().with_clip_rect(clip).galley(pos2(clip.left(), rect.center().y - title_galley.size().y / 2.0), title_galley, p.text);
    if !detail.is_empty() {
        let d = ui.painter().layout_no_wrap(format!("— {detail}"), FontId::proportional(12.0), p.faint);
        let clip2 = Rect::from_min_max(pos2(clip.right() + 8.0, rect.top()), pos2(rect.right() - 8.0, rect.bottom()));
        ui.painter().with_clip_rect(clip2).galley(pos2(clip2.left(), rect.center().y - d.size().y / 2.0), d, p.faint);
    }
    resp
}

/// The bookmarks bar (Settings, or Cmd+Shift+B): one button per bookmark, newest last.
/// Click opens in this tab; Cmd-click or middle-click opens a new tab.
pub fn bookmarks_bar(root: &mut Ui, browser: &mut Browser, ui: &mut UiState) {
    let p = *ui.palette();
    // Re-read from the profile at most every 2 s (bookmarks change rarely).
    let id = Id::new("bookmarks-bar-cache");
    let now = root.input(|i| i.time);
    let cached: Option<(f64, Vec<(String, String)>)> = root.data(|d| d.get_temp(id));
    let items = match cached {
        Some((at, items)) if now - at < 2.0 => items,
        _ => {
            let items: Vec<(String, String)> = browser
                .profile
                .bookmarks()
                .unwrap_or_default()
                .into_iter()
                .rev()
                .map(|b| (b.url, b.title))
                .collect();
            root.data_mut(|d| d.insert_temp(id, (now, items.clone())));
            items
        },
    };
    let mut open: Option<(String, bool)> = None;
    Panel::top("tern-bookmarks-bar")
        .exact_size(28.0)
        .show_separator_line(false)
        .frame(Frame::NONE.fill(p.bar).inner_margin(Margin { left: 10, right: 10, top: 0, bottom: 4 }))
        .show(root, |bar| {
            bar.horizontal(|row| {
                row.spacing_mut().item_spacing.x = 2.0;
                if items.is_empty() {
                    row.label(egui::RichText::new("Bookmarks you add with Cmd+D appear here").size(11.5).color(p.faint));
                }
                for (url, title) in &items {
                    let label = if title.trim().is_empty() { short_url(url) } else { title.clone() };
                    let label: String = if label.chars().count() > 24 { label.chars().take(23).collect::<String>() + "…" } else { label };
                    let r = row.add(egui::Button::new(egui::RichText::new(label).size(12.0)).frame(false)).on_hover_text(url);
                    let new_tab = r.middle_clicked() || (r.clicked() && row.input(|i| i.modifiers.command));
                    if r.clicked() || r.middle_clicked() {
                        open = Some((url.clone(), new_tab));
                    }
                }
            });
        });
    if let Some((url, new_tab)) = open {
        if let Ok(url) = url::Url::parse(&url) {
            if new_tab {
                browser.open_tab(Some(url), false);
            } else {
                browser.navigate(url);
            }
        }
    }
}

pub fn tab_strip(root: &mut Ui, browser: &mut Browser, ui: &mut UiState) {
    let p = *ui.palette();
    Panel::top("tern-tab-strip")
        .exact_size(STRIP_HEIGHT)
        .show_separator_line(false)
        .frame(Frame::NONE.fill(p.bar).inner_margin(Margin { left: 10, right: 10, top: 2, bottom: 6 }))
        .show(root, |strip| {
            let time = strip.input(|i| i.time);
            let count = browser.space().tabs.len();
            let avail = strip.available_width() - 40.0;
            let base_w = (avail / count.max(1) as f32).clamp(40.0, 220.0);
            let mut activate = None;
            let mut close = None;
            let mut menu_action: Option<(usize, TabAction)> = None;
            let active = browser.space().active;
            let mut animating = false;
            let mut tab_rects: Vec<Rect> = Vec::with_capacity(count);
            let (mut drag_from, mut dragging, mut drop_from): (Option<usize>, Option<usize>, Option<usize>) = (None, None, None);
            strip.horizontal(|row| {
                row.spacing_mut().item_spacing.x = 4.0;
                for (i, tab) in browser.space().tabs.iter().enumerate() {
                    let age = tab.created.elapsed().as_secs_f32();
                    let grow = ease_out((age / 0.18).min(1.0));
                    if grow < 1.0 {
                        animating = true;
                    }
                    // Tabs slide to their new width when others open or close.
                    let target_w = base_w;
                    let slid = row.ctx().animate_value_with_time(Id::new(("tab-w", tab.id)), target_w, 0.16);
                    if (slid - target_w).abs() > 0.5 {
                        animating = true;
                    }
                    let w = (slid * grow).max(1.0);
                    let (rect, resp) = row.allocate_exact_size(vec2(w, 30.0), Sense::click_and_drag());
                    tab_rects.push(rect);
                    if resp.drag_started() {
                        drag_from = Some(i);
                    }
                    if resp.dragged() {
                        dragging = Some(i);
                    }
                    if resp.drag_stopped() {
                        drop_from = Some(i);
                    }
                    let is_active = i == active;
                    let hover = row.ctx().animate_bool_with_time(Id::new(("tab-hover", tab.id)), resp.hovered(), 0.12);
                    let sel = row.ctx().animate_bool_with_time(Id::new(("tab-active", tab.id)), is_active, 0.18);
                    if sel > 0.0 {
                        // Active tab: a raised pill with an accent aura.
                        row.painter().add(p.aura(0.8 * sel).as_shape(rect, 10.0));
                    }
                    let base = Color32::TRANSPARENT.lerp_to_gamma(p.hover.gamma_multiply(0.6), hover);
                    let active_fill = p.surface.lerp_to_gamma(p.accent, if p.dark { 0.10 } else { 0.06 });
                    let fill = base.lerp_to_gamma(active_fill, sel);
                    row.painter().rect_filled(rect, 10.0, fill);
                    if sel > 0.01 {
                        row.painter().rect_stroke(rect, 10.0, Stroke::new(1.0, p.accent.gamma_multiply(0.35 * sel)), StrokeKind::Inside);
                        // Glowing marker under the title.
                        let mark = Rect::from_center_size(rect.center_bottom() - vec2(0.0, 1.0), vec2(26.0 * sel, 2.0));
                        row.painter().add(egui::Shadow { offset: [0, 0], blur: 8, spread: 0, color: p.accent.gamma_multiply(0.6 * sel) }.as_shape(mark, 1.0));
                        row.painter().rect_filled(mark, 1.0, p.accent);
                    }
                    if w < 30.0 {
                        continue;
                    }
                    let icon_rect = Rect::from_center_size(rect.left_center() + vec2(16.0, 0.0), vec2(15.0, 15.0));
                    tab_favicon(row, &p, icon_rect, tab, time);
                    if tab.is_loading() {
                        animating = true;
                    }
                    let show_close = (resp.hovered() || is_active) && w > 70.0;
                    let text_right = rect.right() - if show_close { 28.0 } else { 10.0 };
                    if w > 54.0 {
                        let color = if tab.is_discarded() { p.faint } else if is_active { p.text } else { p.muted };
                        let galley = row.painter().layout_no_wrap(tab.display_title().to_owned(), FontId::proportional(12.5), color);
                        let clip = Rect::from_min_max(pos2(rect.left() + 30.0, rect.top()), pos2(text_right, rect.bottom()));
                        let fade_from = clip.right() - 18.0;
                        let painter = row.painter().with_clip_rect(clip);
                        painter.galley(pos2(clip.left(), rect.center().y - galley.size().y / 2.0), galley.clone(), color);
                        if galley.size().x > clip.width() {
                            // Soft fade for truncated titles.
                            let fade = Rect::from_min_max(pos2(fade_from, rect.top() + 4.0), pos2(clip.right(), rect.bottom() - 4.0));
                            let mut mesh = egui::Mesh::default();
                            let c0 = fill.gamma_multiply(0.0);
                            mesh.colored_vertex(fade.left_top(), c0);
                            mesh.colored_vertex(fade.right_top(), fill);
                            mesh.colored_vertex(fade.right_bottom(), fill);
                            mesh.colored_vertex(fade.left_bottom(), c0);
                            mesh.add_triangle(0, 1, 2);
                            mesh.add_triangle(0, 2, 3);
                            if fill.a() > 0 {
                                painter.add(mesh);
                            }
                        }
                    }
                    let mut close_clicked = false;
                    if show_close {
                        let cr = Rect::from_center_size(rect.right_center() - vec2(15.0, 0.0), vec2(18.0, 18.0));
                        let cresp = row.interact(cr, Id::new(("tab-close", tab.id)), Sense::click());
                        if cresp.hovered() {
                            row.painter().rect_filled(cr, 9.0, p.hover);
                        }
                        icons::paint(row.painter(), cr.shrink(4.5), Icon::Close, if cresp.hovered() { p.text } else { p.muted });
                        close_clicked = cresp.clicked();
                    }
                    if close_clicked || resp.middle_clicked() {
                        close = Some(i);
                    } else if resp.clicked() {
                        activate = Some(i);
                    }
                    let resp = resp.on_hover_text(format!("{}\n{}", tab.display_title(), short_url(&tab.url)));
                    resp.context_menu(|m| {
                        for (label, action) in [
                            ("Reload", TabAction::Reload),
                            ("Duplicate", TabAction::Duplicate),
                            ("Unload to save memory", TabAction::Discard),
                            ("Close other tabs", TabAction::CloseOthers),
                            ("Close tab", TabAction::Close),
                        ] {
                            if m.button(label).clicked() {
                                menu_action = Some((i, action));
                                m.close();
                            }
                        }
                        if browser.spaces.len() > 1 {
                            m.separator();
                            m.label(egui::RichText::new("Move to workspace").size(11.0).color(p.faint));
                            for (wi, ws) in browser.spaces.iter().enumerate() {
                                if wi != browser.active_space && m.button(format!("   {}", ws.name)).clicked() {
                                    menu_action = Some((i, TabAction::MoveTo(wi)));
                                    m.close();
                                }
                            }
                        }
                    });
                }
                if icon_button(row, &p, Icon::Plus, 28.0, true, false, "New tab  Cmd+T").clicked() {
                    browser.open_tab(None, true);
                    ui.focus_omnibox = true;
                }
            });
            // Drag to reorder: show where the tab will land, move it on release.
            let pointer_x = strip.ctx().pointer_latest_pos().map(|p| p.x);
            let slot_for = |x: f32| tab_rects.iter().position(|r| x < r.center().x).unwrap_or(tab_rects.len().saturating_sub(1));
            if let (Some(_), Some(x)) = (dragging.or(drag_from), pointer_x) {
                let slot = slot_for(x);
                if let Some(r) = tab_rects.get(slot) {
                    let mark_x = if x < r.center().x { r.left() - 2.0 } else { r.right() + 2.0 };
                    strip.painter().rect_filled(Rect::from_center_size(pos2(mark_x, r.center().y), vec2(2.0, 20.0)), 1.0, p.accent);
                }
                animating = true;
            }
            if let (Some(from), Some(x)) = (drop_from, pointer_x) {
                let to = slot_for(x);
                if to != from {
                    browser.move_tab(from, to);
                    activate = None;
                }
            }
            if animating {
                strip.ctx().request_repaint();
            }
            if let Some(i) = close {
                browser.close_tab(i);
            } else if let Some(i) = activate {
                browser.activate(browser.active_space, i);
            }
            if let Some((i, action)) = menu_action {
                apply_tab_action(browser, ui, i, action);
            }
        });
}

#[derive(Clone, Copy)]
enum TabAction {
    Reload,
    Duplicate,
    Discard,
    CloseOthers,
    Close,
    MoveTo(usize),
}

fn apply_tab_action(browser: &mut Browser, _ui: &mut UiState, i: usize, action: TabAction) {
    match action {
        TabAction::Reload => {
            browser.activate(browser.active_space, i);
            browser.reload();
        },
        TabAction::Duplicate => {
            if let Some(url) = browser.space().tabs.get(i).and_then(|t| url::Url::parse(&t.url).ok()) {
                browser.open_tab(Some(url), true);
            }
        },
        TabAction::Discard => browser.discard_tab(i),
        TabAction::CloseOthers => {
            let keep = browser.space().tabs[i].id;
            while let Some(j) = browser.space().tabs.iter().position(|t| t.id != keep) {
                browser.close_tab(j);
            }
        },
        TabAction::Close => browser.close_tab(i),
        TabAction::MoveTo(target) => {
            let from = browser.active_space;
            if target == from || target >= browser.spaces.len() {
                return;
            }
            if browser.spaces[from].tabs.len() <= 1 {
                browser.toast("A workspace needs at least one tab");
                return;
            }
            let mut tab = browser.spaces[from].tabs.remove(i);
            if let Some(w) = &tab.webview {
                w.hide();
            }
            tab.last_active = std::time::Instant::now();
            browser.spaces[target].tabs.push(tab);
            let active = browser.spaces[from].active.min(browser.spaces[from].tabs.len() - 1);
            browser.activate(from, active);
            browser.toast(format!("Moved to {}", browser.spaces[target].name));
        },
    }
}

pub fn loading_bar(root: &mut Ui, content: Rect, browser: &Browser, ui: &UiState) {
    let p = ui.palette();
    let Some(tab) = browser.active_tab() else { return };
    let ctx = root.ctx();
    let target = match tab.load {
        Some(LoadStatus::Started) => 0.3 + (tab.load_started.elapsed().as_secs_f32() * 0.12).min(0.3),
        Some(LoadStatus::HeadParsed) => 0.75,
        _ => 1.0,
    };
    let id = Id::new(("load-progress", tab.id));
    let progress = ctx.animate_value_with_time(id, target, 0.25);
    let visible = ctx.animate_bool_with_time(id.with("vis"), tab.is_loading(), 0.4);
    if visible <= 0.001 {
        return;
    }
    // Tide: a glowing accent line along the top edge of the page, with a soft bloom below it
    // and a brighter crest that rolls across while the page loads.
    let painter = root.painter_at(content);
    let bar = Rect::from_min_size(content.min, vec2(content.width() * progress, 2.0));
    let bloom = Rect::from_min_size(content.min, vec2(bar.width(), 1.0));
    painter.add(egui::Shadow { offset: [0, 2], blur: 10, spread: 0, color: p.accent.gamma_multiply(0.55 * visible) }.as_shape(bloom, 1.0));
    painter.rect_filled(bar, 1.0, p.accent.gamma_multiply(visible));
    let t = (ctx.input(|i| i.time) * 0.8).fract() as f32;
    let hx = bar.left() + bar.width() * ease_out(t);
    let crest = Rect::from_center_size(pos2(hx, bar.center().y), vec2(90.0, 2.0)).intersect(bar);
    painter.rect_filled(crest, 1.0, Color32::WHITE.gamma_multiply(0.45 * visible));
    ctx.request_repaint();
}

fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}
