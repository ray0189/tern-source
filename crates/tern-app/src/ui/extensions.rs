//! Extensions UI: the drawer panel, toolbar action buttons, the extension popup and the
//! consent prompt. Kept in its own file; `chrome.rs`, `panels.rs`, `overlays.rs` and `mod.rs`
//! only call into it.

use std::sync::Arc;

use egui::{Align2, Area, Color32, FontId, Frame, Id, Margin, Modal, Order, Rect, RichText, Sense, TextEdit, Ui, pos2, vec2};
use egui_glow::CallbackFn;

use super::{Palette, UiState, icon_button};
use super::icons::Icon;
use crate::browser::Browser;
use crate::extensions::MenuItem;

#[derive(Default)]
pub struct ExtUi {
    install_path: String,
    expanded: Option<String>,
    error: Option<String>,
}

/// Drawer panel body.
pub fn panel(s: &mut Ui, p: &Palette, browser: &mut Browser, ui: &mut UiState) {
    if !browser.ext.active {
        s.label(RichText::new("Extensions do not run in private windows.").color(p.muted));
        return;
    }
    s.label(RichText::new("Install from a folder, .zip or .crx").size(10.5).color(p.faint));
    if s.button("Load unpacked…").on_hover_text("Choose an extension folder (with manifest.json)").clicked() {
        if let Some(dir) = rfd::FileDialog::new().set_title("Choose an extension folder").pick_folder() {
            ui.ext.install_path = dir.to_string_lossy().into_owned();
            ui.ext.error = browser.ext_prepare_install(&dir).err();
        }
    }
    s.horizontal(|h| {
        h.add(TextEdit::singleline(&mut ui.ext.install_path).hint_text("/path/to/extension").desired_width(240.0));
        if h.button("Install").clicked() {
            let path = std::path::PathBuf::from(ui.ext.install_path.trim());
            ui.ext.error = browser.ext_prepare_install(&path).err();
        }
    });
    s.label(RichText::new("Tip: drop a folder, .zip or .crx on the window.").size(10.5).color(p.faint));
    if let Some(e) = &ui.ext.error {
        s.colored_label(Color32::from_rgb(0xd9, 0x30, 0x25), e);
    }
    s.add_space(8.0);
    let Some(reg) = browser.ext.registry() else { return };
    let rows: Vec<(String, String, String, bool, Vec<String>, Vec<String>, Vec<String>, bool, Vec<String>)> = reg
        .extensions
        .iter()
        .map(|e| {
            (
                e.id.clone(),
                e.name().to_owned(),
                e.manifest.version.clone(),
                e.enabled,
                e.granted.apis.iter().cloned().collect(),
                e.manifest.requested_hosts().iter().map(|h| h.as_str().to_owned()).collect(),
                e.manifest.warnings.iter().chain(&e.errors).cloned().collect(),
                e.manifest.options_page.is_some(),
                e.granted.hosts.clone(),
            )
        })
        .collect();
    if rows.is_empty() {
        s.label(RichText::new("No extensions installed.").color(p.muted));
    }
    let mut action: Option<(String, &'static str, String)> = None;
    for (id, name, version, enabled, apis, hosts, warnings, has_options, granted_hosts) in rows {
        Frame::NONE.fill(if p.dark { p.raised } else { p.bg }).corner_radius(12).inner_margin(Margin::same(10)).show(s, |c| {
            c.set_width(c.available_width());
            c.horizontal(|h| {
                h.label(RichText::new(&name).strong());
                h.label(RichText::new(&version).color(p.faint));
                h.with_layout(egui::Layout::right_to_left(egui::Align::Center), |h| {
                    let mut on = enabled;
                    if h.checkbox(&mut on, "").on_hover_text("Enabled").changed() {
                        action = Some((id.clone(), if on { "enable" } else { "disable" }, String::new()));
                    }
                });
            });
            c.label(RichText::new(&id).monospace().size(10.0).color(p.faint));
            c.horizontal(|h| {
                if h.small_button("Details").clicked() {
                    ui.ext.expanded = if ui.ext.expanded.as_deref() == Some(id.as_str()) { None } else { Some(id.clone()) };
                }
                if has_options && h.small_button("Options").clicked() {
                    action = Some((id.clone(), "options", String::new()));
                }
                if h.small_button("Reload").clicked() {
                    action = Some((id.clone(), "reload", String::new()));
                }
                if h.small_button("Remove").clicked() {
                    action = Some((id.clone(), "remove", String::new()));
                }
            });
            if ui.ext.expanded.as_deref() == Some(id.as_str()) {
                c.label(RichText::new("Permissions").size(10.5).color(p.faint));
                for a in &apis {
                    c.label(format!("• {a}"));
                }
                c.label(RichText::new("Site access (untick to revoke)").size(10.5).color(p.faint));
                for host in &hosts {
                    let mut on = granted_hosts.contains(host);
                    if c.checkbox(&mut on, host).changed() {
                        action = Some((id.clone(), if on { "grant" } else { "revoke" }, host.clone()));
                    }
                }
                for w in &warnings {
                    c.label(RichText::new(format!("⚠ {w}")).size(11.0).color(p.muted));
                }
            }
        });
        s.add_space(6.0);
    }
    if let Some((id, what, extra)) = action {
        match what {
            "enable" => browser.ext_set_enabled(&id, true),
            "disable" => browser.ext_set_enabled(&id, false),
            "remove" => browser.ext_uninstall(&id),
            "reload" => {
                if let Err(e) = browser.ext_reload(&id) {
                    ui.ext.error = Some(e);
                }
            },
            "options" => {
                let url = browser.ext.registry().and_then(|r| r.get(&id)).and_then(|e| e.manifest.options_page.clone().map(|o| e.url(&o)));
                if let Some(u) = url.and_then(|u| url::Url::parse(&u).ok()) {
                    browser.ext_open_options(&id, u);
                }
            },
            "grant" => browser.ext_grant_host(&id, &extra),
            "revoke" => browser.ext_revoke_host(&id, &extra),
            _ => {},
        }
    }
}

/// Toolbar buttons for enabled extensions that declare an `action`.
pub fn toolbar_buttons(bar: &mut Ui, p: &Palette, browser: &mut Browser) {
    let Some(reg) = browser.ext.registry() else { return };
    let tab = browser.active_tab().map(|t| t.id);
    let items: Vec<(String, String, String, [u8; 4])> = reg
        .enabled()
        .filter(|e| e.manifest.action.is_some())
        .map(|e| {
            let st = browser.ext.actions.get(&e.id);
            let title = st.and_then(|s| s.title.clone()).unwrap_or_else(|| e.name().to_owned());
            let badge = st.map(|s| s.badge_for(tab).to_owned()).unwrap_or_default();
            (e.id.clone(), title, badge, st.map(|s| s.badge_color).unwrap_or([90, 90, 90, 255]))
        })
        .collect();
    let mut clicked = None;
    for (id, title, badge, color) in items {
        let (rect, resp) = bar.allocate_exact_size(vec2(30.0, 30.0), Sense::click());
        let hover = resp.hovered();
        bar.painter().rect_filled(rect, 8.0, if hover { p.hover } else { Color32::TRANSPARENT });
        let letter = title.chars().next().unwrap_or('?').to_uppercase().to_string();
        bar.painter().circle_filled(rect.center(), 10.0, p.accent_soft);
        bar.painter().text(rect.center(), Align2::CENTER_CENTER, letter, FontId::proportional(12.0), p.accent);
        if !badge.is_empty() {
            let br = Rect::from_min_size(pos2(rect.right() - 16.0, rect.bottom() - 12.0), vec2(16.0, 11.0));
            bar.painter().rect_filled(br, 3.0, Color32::from_rgba_unmultiplied(color[0], color[1], color[2], color[3]));
            bar.painter().text(br.center(), Align2::CENTER_CENTER, &badge, FontId::proportional(8.5), Color32::WHITE);
        }
        if resp.on_hover_text(&title).clicked() {
            clicked = Some(id);
        }
    }
    if let Some(id) = clicked {
        browser.ext_action_clicked(&id);
    }
    let _ = icon_button;
    let _ = Icon::Close;
}

/// Popup (anchored top-right of the content area) and the consent prompt.
pub fn overlays(root: &mut Ui, content: Rect, browser: &mut Browser, ui: &mut UiState) {
    let ctx = root.ctx().clone();
    let p = *ui.palette();
    if let Some((w, h)) = browser.ext.popup.as_ref().map(|pp| pp.size) {
        let rect = Rect::from_min_size(pos2(content.right() - w - 12.0, content.top() + 6.0), vec2(w, h));
        browser.ext.popup_rect = Some(rect);
        ui.blockers.push(rect.expand(4.0));
        browser.ext_paint_popup();
        let blit = browser.ext.popup.as_ref().and_then(|pp| pp.ctx.render_to_parent_callback());
        let area = Area::new(Id::new("tern-ext-popup")).order(Order::Foreground).fixed_pos(rect.min).show(&ctx, |a| {
            let (r, _) = a.allocate_exact_size(rect.size(), Sense::click());
            a.painter().rect_filled(r.expand(1.0), 6.0, p.line);
            if let Some(blit) = blit {
                let blit = Arc::new(blit);
                a.painter().add(egui::PaintCallback {
                    rect: r,
                    callback: Arc::new(CallbackFn::new(move |info, painter| {
                        let clip = info.viewport_in_pixels();
                        let target = euclid::Rect::new(euclid::Point2D::new(clip.left_px, clip.from_bottom_px), euclid::Size2D::new(clip.width_px, clip.height_px));
                        blit(painter.gl(), target);
                    })),
                });
            }
        });
        let opened_long_enough = browser.ext.popup.as_ref().is_some_and(|pp| pp.opened.elapsed().as_millis() > 300);
        if opened_long_enough && (area.response.clicked_elsewhere() || ctx.input(|i| i.key_pressed(egui::Key::Escape))) {
            browser.ext_close_popup();
        }
    } else {
        browser.ext.popup_rect = None;
    }

    if browser.ext.prompt.is_some() {
        ui.modal_open = true;
        let (title, lines) = browser.ext.prompt.as_ref().map(|pr| (pr.title(), pr.lines().to_vec())).unwrap();
        let mut answer = None;
        Modal::new(Id::new("tern-ext-prompt")).show(&ctx, |m| {
            m.set_width(380.0);
            m.label(RichText::new(title).size(16.0).strong());
            m.add_space(6.0);
            if lines.is_empty() {
                m.label("It needs no special permissions.");
            } else {
                m.label("It can:");
                for l in &lines {
                    m.label(format!("• {l}"));
                }
            }
            m.add_space(10.0);
            m.horizontal(|h| {
                if h.button("Cancel").clicked() {
                    answer = Some(false);
                }
                if h.button(RichText::new("Allow").strong()).clicked() {
                    answer = Some(true);
                }
            });
        });
        if let Some(a) = answer {
            browser.ext_answer_prompt(a);
        }
    }
}

/// Extension items for a page context menu. Returns `(extension id, item id)` if one was chosen.
pub fn context_menu_items(f: &mut Ui, items: &[(String, MenuItem)]) -> Option<(String, String)> {
    if items.is_empty() {
        return None;
    }
    let mut chosen = None;
    f.separator();
    for (ext_name, item) in items {
        if item.kind == "separator" {
            f.separator();
            continue;
        }
        let label = if item.parent.is_some() { format!("  {}", item.title) } else { item.title.clone() };
        let resp = f.add_enabled(item.enabled, egui::Button::new(label)).on_hover_text(ext_name);
        if resp.clicked() {
            chosen = Some((item.ext.clone(), item.id.clone()));
        }
    }
    chosen
}
