//! Page-initiated UI (alert/confirm/prompt, <select>, context menus), status text, toasts and
//! the crashed-tab page.

use std::time::Duration;

use egui::{Align2, Area, FontId, Frame, Id, Margin, Modal, Order, Rect, RichText, Sense, Ui, pos2, vec2};
use servo::{ContextMenuItem, EmbedderControl, SelectElementOptionOrOptgroup, SimpleDialog};

use super::icons::{self, Icon};
use super::{UiState, short_url};
use crate::browser::Browser;

pub fn status_text(root: &mut Ui, content: Rect, browser: &Browser, ui: &UiState) {
    let Some(text) = &browser.status_text else { return };
    let p = ui.palette();
    let g = root.painter().layout_no_wrap(text.clone(), FontId::proportional(11.5), p.muted);
    let w = (g.size().x + 20.0).min(content.width() * 0.6);
    let rect = Rect::from_min_size(content.left_bottom() + vec2(8.0, -30.0), vec2(w, 22.0));
    let painter = root.painter_at(content);
    painter.rect(rect, 11.0, p.surface, egui::Stroke::new(1.0, p.line), egui::StrokeKind::Inside);
    painter.with_clip_rect(rect.shrink(4.0)).galley(rect.min + vec2(10.0, 11.0 - g.size().y / 2.0), g, p.muted);
}

pub fn toast(root: &mut Ui, content: Rect, browser: &mut Browser, ui: &UiState) {
    let Some((text, at)) = browser.toast.clone() else { return };
    let age = at.elapsed().as_secs_f32();
    if age > 2.2 {
        browser.toast = None;
        return;
    }
    let p = ui.palette();
    let alpha = (age / 0.15).min(1.0) * ((2.2 - age) / 0.3).min(1.0);
    let rise = (1.0 - (age / 0.2).min(1.0)) * 8.0;
    let g = root.painter().layout_no_wrap(text, FontId::proportional(13.0), p.text);
    let rect = Rect::from_center_size(content.center_bottom() - vec2(0.0, 46.0 - rise), g.size() + vec2(32.0, 16.0));
    let painter = root.painter_at(content).with_layer_id(egui::LayerId::new(Order::Tooltip, Id::new("toast")));
    painter.add(p.shadow().as_shape(rect, 18.0));
    painter.rect_filled(rect, 18.0, p.raised.gamma_multiply(alpha));
    painter.galley(rect.min + vec2(16.0, 8.0), g, p.text.gamma_multiply(alpha));
    root.ctx().request_repaint_after(Duration::from_millis(16));
}

pub fn crashed(root: &mut Ui, content: Rect, browser: &mut Browser, ui: &UiState, reason: &str) {
    let p = ui.palette();
    let mut c = root.new_child(egui::UiBuilder::new().max_rect(content.shrink(40.0)));
    c.vertical_centered(|c| {
        c.add_space(content.height() * 0.2);
        let (r, _) = c.allocate_exact_size(vec2(44.0, 44.0), Sense::hover());
        icons::paint(c.painter(), r, Icon::Leaf, p.danger);
        c.add_space(10.0);
        c.label(RichText::new("This page stopped working").size(20.0));
        c.label(RichText::new("The rest of Tern is fine. You can try loading it again.").color(p.muted));
        c.add_space(6.0);
        c.label(RichText::new(reason.lines().next().unwrap_or("")).size(11.0).color(p.faint));
        c.add_space(14.0);
        if c.button("Reload page").clicked() {
            browser.reload();
        }
    });
}

/// The HTTP authentication prompt (401 / 407) for the active tab: a browser-owned sheet that
/// names the server (or proxy) asking, and warns when the credentials would travel unencrypted.
pub fn http_auth(root: &mut Ui, browser: &mut Browser, ui: &mut UiState) {
    let Some(active) = browser.active_webview().map(|w| w.id()) else { return };
    let Some(index) = browser.auth.iter().position(|a| a.webview == active) else { return };
    ui.modal_open = true;
    let ctx = root.ctx().clone();
    let p = *ui.palette();
    let pending = &mut browser.auth[index];
    let url = pending.request.url().clone();
    let host = match url.port() {
        Some(port) => format!("{}:{port}", url.host_str().unwrap_or("")),
        None => url.host_str().unwrap_or("").to_owned(),
    };
    let for_proxy = pending.request.for_proxy();
    let insecure = url.scheme() != "https";
    let (mut sign_in, mut cancel) = (false, false);
    Modal::new(Id::new(("http-auth", index))).show(&ctx, |m| {
        m.set_width(380.0);
        m.label(RichText::new("Sign in").size(16.0).strong());
        m.add_space(4.0);
        let who = if for_proxy { format!("The proxy {host} requires a username and password.") } else { format!("{host} requires a username and password.") };
        m.label(RichText::new(who).size(13.0));
        if insecure {
            m.add_space(4.0);
            m.label(RichText::new("Your connection to this site is not private: the password will be sent unencrypted.").size(12.0).color(p.danger));
        }
        m.add_space(10.0);
        m.label(RichText::new("Username").size(12.0).color(p.muted));
        let user = m.add(egui::TextEdit::singleline(&mut pending.user).desired_width(f32::INFINITY));
        if !m.memory(|mem| mem.has_focus(user.id)) && pending.user.is_empty() && m.memory(|mem| mem.focused().is_none()) {
            user.request_focus();
        }
        m.add_space(6.0);
        m.label(RichText::new("Password").size(12.0).color(p.muted));
        let pass = m.add(egui::TextEdit::singleline(&mut pending.pass).password(true).desired_width(f32::INFINITY));
        if (user.lost_focus() || pass.lost_focus()) && m.input(|i| i.key_pressed(egui::Key::Enter)) {
            sign_in = true;
        }
        m.add_space(12.0);
        m.horizontal(|h| {
            if h.button("Cancel").clicked() {
                cancel = true;
            }
            if h.button(RichText::new("Sign in").strong()).clicked() {
                sign_in = true;
            }
        });
        if m.input(|i| i.key_pressed(egui::Key::Escape)) {
            cancel = true;
        }
    });
    if sign_in {
        let creds = (std::mem::take(&mut pending.user), std::mem::take(&mut pending.pass));
        browser.answer_auth(active, Some(creds));
    } else if cancel {
        browser.answer_auth(active, None);
    }
}

/// A site's permission request for the active tab: a browser-owned sheet hanging from the
/// toolbar (outside the page, so content cannot draw over it) that names the requesting origin.
/// It is not modal: the page keeps working, and Escape dismisses (denies without remembering).
/// The buttons ignore clicks for the first half second, so a click aimed at the page cannot
/// land on Allow.
pub fn permission_sheet(root: &mut Ui, content: Rect, browser: &mut Browser, ui: &mut UiState) {
    const ARM_DELAY: Duration = Duration::from_millis(500);
    let Some(active) = browser.active_webview().map(|w| w.id()) else { return };
    let Some(index) = browser.permission_prompts.iter().position(|p| p.webview == active) else { return };
    let ctx = root.ctx().clone();
    let p = *ui.palette();
    let private = browser.private;
    let queued = browser.permission_prompts.iter().filter(|q| q.webview == active).count() - 1;
    let pending = &mut browser.permission_prompts[index];
    let shown = *pending.shown.get_or_insert_with(std::time::Instant::now);
    let armed = shown.elapsed() >= ARM_DELAY;
    if !armed {
        ctx.request_repaint_after(ARM_DELAY.saturating_sub(shown.elapsed()));
    }
    let site = crate::permissions::display_origin(&pending.origin);
    let embedded_in = (pending.top_origin != pending.origin).then(|| crate::permissions::display_origin(&pending.top_origin));
    let mut answer: Option<Option<bool>> = None;
    let anchor = pos2(content.left() + 12.0, content.top() + 6.0);
    let area = Area::new(Id::new("permission-sheet")).order(Order::Foreground).fixed_pos(anchor).show(&ctx, |a| {
        Frame::popup(a.style()).fill(p.surface).inner_margin(Margin::same(14)).show(a, |f| {
            f.set_max_width(360.0);
            f.label(RichText::new(format!("{site} wants to")).size(14.0).strong());
            if let Some(top) = &embedded_in {
                f.label(RichText::new(format!("(a frame embedded in {top})")).size(11.5).color(p.muted));
            }
            f.add_space(4.0);
            f.label(RichText::new(crate::permissions::describe(pending.key)).size(13.0));
            f.add_space(8.0);
            let remember = if private { "Remember until this private window closes" } else { "Remember for this site" };
            f.checkbox(&mut pending.remember, RichText::new(remember).size(12.0));
            if queued > 0 {
                f.label(RichText::new(format!("{queued} more request(s) waiting")).size(11.0).color(p.faint));
            }
            f.add_space(8.0);
            f.horizontal(|h| {
                if h.add_enabled(armed, egui::Button::new("Block")).clicked() {
                    answer = Some(Some(false));
                }
                if h.add_enabled(armed, egui::Button::new(RichText::new("Allow").strong())).clicked() {
                    answer = Some(Some(true));
                }
            });
        });
    });
    ui.blockers.push(area.response.rect);
    let remember = pending.remember;
    if answer.is_none() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) && !ui.modal_open {
        answer = Some(None);
    }
    if let Some(allow) = answer {
        browser.answer_permission(active, allow, remember);
    }
}

/// Dialogs and pickers requested by the page in the active tab.
pub fn controls(root: &mut Ui, content: Rect, browser: &mut Browser, ui: &mut UiState) {
    let Some(active) = browser.active_webview().map(|w| w.id()) else { return };
    let Some(index) = browser.controls.iter().position(|c| c.webview == active) else { return };
    let ctx = root.ctx().clone();
    let p = *ui.palette();
    let origin = browser.active_tab().map(|t| short_url(&t.page_url)).unwrap_or_default();
    let origin = origin.split('/').next().unwrap_or("").to_owned();
    let scale = ctx.pixels_per_point();

    enum Outcome {
        Keep,
        Done,
    }
    let mut outcome = Outcome::Keep;
    // Extension context-menu items, computed before `pending` borrows the browser mutably.
    let ext_menu = match &browser.controls[index].control {
        EmbedderControl::ContextMenu(menu) => {
            let info = menu.element_info();
            let target = crate::extensions::MenuTarget {
                page_url: browser.active_tab().map(|t| t.url.clone()).unwrap_or_default(),
                link_url: info.link_url.as_ref().map(|u| u.to_string()),
                image_url: info.image_url.as_ref().map(|u| u.to_string()),
                editable: info.flags.contains(servo::ContextMenuElementInformationFlags::EditableText),
                selection: info.flags.contains(servo::ContextMenuElementInformationFlags::Selection),
            };
            let items = browser.ext_menu_items(&target);
            Some((target, items))
        },
        _ => None,
    };
    let pending = &mut browser.controls[index];

    // Take ownership of the control when we finish with it.
    match &mut pending.control {
        EmbedderControl::SimpleDialog(dialog) => {
            ui.modal_open = true;
            let message = dialog.message().to_owned();
            let kind = match dialog {
                SimpleDialog::Alert(_) => 0,
                SimpleDialog::Confirm(_) => 1,
                SimpleDialog::Prompt(_) => 2,
            };
            let mut confirm = false;
            let mut dismiss = false;
            let text = &mut pending.prompt_text;
            Modal::new(Id::new(("page-dialog", index))).show(&ctx, |m| {
                m.set_width(400.0);
                // Page dialogs are clearly attributed to the site, never styled as browser UI.
                m.label(RichText::new(format!("{origin} says")).size(12.0).color(p.muted));
                m.add_space(6.0);
                m.label(RichText::new(&message).size(14.0));
                m.add_space(8.0);
                if kind == 2 {
                    let r = m.text_edit_singleline(text);
                    r.request_focus();
                    if r.lost_focus() && m.input(|i| i.key_pressed(egui::Key::Enter)) {
                        confirm = true;
                    }
                }
                m.add_space(8.0);
                m.horizontal(|h| {
                    if kind != 0 && h.button("Cancel").clicked() {
                        dismiss = true;
                    }
                    if h.button(RichText::new("OK").strong()).clicked() {
                        confirm = true;
                    }
                });
                if m.input(|i| i.key_pressed(egui::Key::Escape)) {
                    dismiss = true;
                }
                if kind != 2 && m.input(|i| i.key_pressed(egui::Key::Enter)) {
                    confirm = true;
                }
            });
            if confirm || dismiss {
                if let SimpleDialog::Prompt(prompt) = dialog {
                    prompt.set_current_value(text);
                }
                outcome = Outcome::Done;
                let control = browser.controls.remove(index).control;
                if let EmbedderControl::SimpleDialog(d) = control {
                    match (d, confirm) {
                        (SimpleDialog::Alert(a), _) => a.confirm(),
                        (SimpleDialog::Confirm(c), true) => c.confirm(),
                        (SimpleDialog::Confirm(c), false) => c.dismiss(),
                        (SimpleDialog::Prompt(pr), true) => pr.confirm(),
                        (SimpleDialog::Prompt(pr), false) => pr.dismiss(),
                    }
                }
                return;
            }
        },
        EmbedderControl::SelectElement(select) => {
            let pos = select.position();
            let anchor = content.min + vec2(pos.min.x as f32 / scale, pos.max.y as f32 / scale);
            let width = ((pos.max.x - pos.min.x) as f32 / scale).max(160.0);
            let current = select.selected_options();
            let mut picked: Option<usize> = None;
            let area = Area::new(Id::new(("select", index))).order(Order::Foreground).fixed_pos(anchor).show(&ctx, |a| {
                Frame::popup(a.style()).fill(p.surface).inner_margin(Margin::same(4)).show(a, |f| {
                    f.set_min_width(width);
                    egui::ScrollArea::vertical().max_height(320.0).show(f, |s| {
                        for item in select.options() {
                            match item {
                                SelectElementOptionOrOptgroup::Option(o) => {
                                    let r = s.add_enabled(!o.is_disabled, egui::Button::selectable(current.contains(&o.id), &o.label));
                                    if r.clicked() {
                                        picked = Some(o.id);
                                    }
                                },
                                SelectElementOptionOrOptgroup::Optgroup { label, options } => {
                                    s.label(RichText::new(label).size(11.0).color(p.faint));
                                    for o in options {
                                        let r = s.add_enabled(!o.is_disabled, egui::Button::selectable(current.contains(&o.id), format!("   {}", o.label)));
                                        if r.clicked() {
                                            picked = Some(o.id);
                                        }
                                    }
                                },
                            }
                        }
                    });
                });
            });
            ui.blockers.push(area.response.rect);
            if let Some(id) = picked {
                select.select(vec![id]);
                outcome = Outcome::Done;
            } else if area.response.clicked_elsewhere() || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                outcome = Outcome::Done;
            }
            if let Outcome::Done = outcome {
                if let EmbedderControl::SelectElement(s) = browser.controls.remove(index).control {
                    s.submit();
                }
                return;
            }
        },
        EmbedderControl::ColorPicker(picker) => {
            // <input type=color>: a popover anchored under the input; the value is sent when
            // the user confirms (Done / Enter), Escape or a click elsewhere cancels.
            let pos = picker.position();
            let anchor = content.min + vec2(pos.min.x as f32 / scale, pos.max.y as f32 / scale);
            let c = picker.current_color().unwrap_or(servo::RgbColor { red: 0, green: 0, blue: 0 });
            let mut color = egui::Color32::from_rgb(c.red, c.green, c.blue);
            let (mut done, mut cancel) = (false, false);
            let area = Area::new(Id::new(("color", index))).order(Order::Foreground).fixed_pos(anchor).show(&ctx, |a| {
                Frame::popup(a.style()).fill(p.surface).inner_margin(Margin::same(8)).show(a, |f| {
                    egui::color_picker::color_picker_color32(f, &mut color, egui::color_picker::Alpha::Opaque);
                    f.add_space(6.0);
                    f.horizontal(|h| {
                        if h.button("Cancel").clicked() {
                            cancel = true;
                        }
                        if h.button(RichText::new("Done").strong()).clicked() {
                            done = true;
                        }
                    });
                });
            });
            ui.blockers.push(area.response.rect);
            picker.select(Some(servo::RgbColor { red: color.r(), green: color.g(), blue: color.b() }));
            if ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
                done = true;
            }
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) || area.response.clicked_elsewhere() {
                cancel = true;
            }
            if done || cancel {
                if let EmbedderControl::ColorPicker(mut picker) = browser.controls.remove(index).control {
                    if cancel {
                        picker.select(None);
                    }
                    picker.submit();
                }
                return;
            }
        },
        EmbedderControl::ContextMenu(menu) => {
            let pos = menu.position();
            let anchor = content.min + vec2(pos.min.x as f32 / scale, pos.min.y as f32 / scale);
            let mut chosen = None;
            let info = menu.element_info().clone();
            let mut open_link_tab = None;
            let mut ext_chosen = None;
            let (target, ext_items) = ext_menu.unwrap_or_default();
            let area = Area::new(Id::new(("ctx", index))).order(Order::Foreground).fixed_pos(anchor).show(&ctx, |a| {
                Frame::popup(a.style()).fill(p.surface).inner_margin(Margin::same(5)).show(a, |f| {
                    f.set_min_width(190.0);
                    if let Some(link) = &info.link_url {
                        if f.button("Open link in new tab").clicked() {
                            open_link_tab = Some(link.clone());
                        }
                        f.separator();
                    }
                    for item in menu.items() {
                        match item {
                            ContextMenuItem::Item { label, action, enabled } => {
                                if f.add_enabled(*enabled, egui::Button::new(label.as_str())).clicked() {
                                    chosen = Some(Some(*action));
                                }
                            },
                            ContextMenuItem::Separator => {
                                f.separator();
                            },
                        }
                    }
                    ext_chosen = super::extensions::context_menu_items(f, &ext_items);
                });
            });
            ui.blockers.push(area.response.rect);
            let dismiss = area.response.clicked_elsewhere() || ctx.input(|i| i.key_pressed(egui::Key::Escape));
            if chosen.is_some() || dismiss || open_link_tab.is_some() || ext_chosen.is_some() {
                if let EmbedderControl::ContextMenu(m) = browser.controls.remove(index).control {
                    match chosen.flatten() {
                        Some(action) => m.select(action),
                        None => m.dismiss(),
                    }
                }
                if let Some((ext, item)) = ext_chosen {
                    browser.ext_menu_clicked(&ext, &item, &target);
                }
                if let Some(link) = open_link_tab {
                    browser.open_tab(Some(link), false);
                    browser.toast("Opened in background tab");
                }
                return;
            }
        },
        _ => {
            browser.controls.remove(index);
            return;
        },
    }
    let _ = (outcome, pos2(0.0, 0.0), Align2::CENTER_CENTER);
}


/// Find in page (Cmd+F): a small bar at the top right of the page.
pub fn find_bar(root: &mut Ui, content: Rect, browser: &mut Browser, ui: &mut UiState) {
    let p = *ui.palette();
    let Some(mut find) = ui.find.take() else { return };
    let ctx = root.ctx().clone();
    if let Some(r) = find.result.lock().unwrap().take() {
        find.shown = r;
    }
    let mut step = find.step.take();
    let mut close = false;
    let anchor = pos2(content.right() - 360.0, content.top() + 8.0);
    let area = Area::new(Id::new("find-bar")).order(Order::Foreground).fixed_pos(anchor).show(&ctx, |a| {
        Frame::popup(a.style()).fill(p.surface).inner_margin(Margin::symmetric(8, 6)).show(a, |f| {
            f.horizontal(|h| {
                let r = h.add(egui::TextEdit::singleline(&mut find.query).desired_width(180.0).hint_text("Find in page"));
                if find.focus {
                    r.request_focus();
                    find.focus = false;
                }
                if r.lost_focus() && h.input(|i| i.key_pressed(egui::Key::Enter)) {
                    step = Some(if h.input(|i| i.modifiers.shift) { -1 } else { 1 });
                    r.request_focus();
                }
                let count = if find.query.is_empty() { String::new() } else if find.shown == "0/0" { "No matches".into() } else { find.shown.clone() };
                h.label(RichText::new(count).size(11.5).color(p.muted));
                if h.small_button("‹").on_hover_text("Previous (Shift+Enter)").clicked() {
                    step = Some(-1);
                }
                if h.small_button("›").on_hover_text("Next (Enter)").clicked() {
                    step = Some(1);
                }
                if h.small_button("✕").on_hover_text("Close (Esc)").clicked() {
                    close = true;
                }
            });
        });
    });
    ui.blockers.push(area.response.rect);
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        close = true;
    }
    if close {
        browser.end_find();
        return;
    }
    if find.query != find.sent {
        find.sent = find.query.clone();
        browser.find_in_page(&find.query, 0, find.result.clone());
    } else if let Some(dir) = step {
        browser.find_in_page(&find.query, dir, find.result.clone());
    }
    ui.find = Some(find);
}
