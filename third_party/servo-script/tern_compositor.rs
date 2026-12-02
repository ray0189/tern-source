/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Tern patch: compositor-driven `opacity` and transform animations.
//!
//! Servo rebuilt the whole display list (and WebRender its scene) on every animation frame, so
//! one small decorative animation cost most of a CPU core (servo#50144, servo#49836). Like
//! other engines, Tern now lets WebRender animate these properties: when layout builds a
//! display list, elements whose live animations touch only `opacity` and/or transforms get
//! WebRender property bindings (`BOUND`). On later frames, if the only style changes were to
//! those bound properties (`note_style_change`), layout skips the stacking-context and
//! display-list rebuild and sends just the new values to the compositor.
//!
//! Style runs on several threads, so the shared state is behind locks; layout reads and
//! resets it once per reflow on the script thread.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, RwLock};

use style::properties::ComputedValues;
use style::selector_parser::PseudoElement;

pub use style::animation::{TERN_COMPOSITOR_OPACITY as OPACITY, TERN_COMPOSITOR_TRANSFORM as TRANSFORM};

/// An element not painted because its transform is not invertible (CSS Transforms: such an
/// element and its content are not displayed). Changes to its `opacity`/transform that keep
/// the transform non-invertible change nothing on screen.
pub const CULLED: u8 = 4;

/// Bound properties per (node, pseudo code), for the display lists currently shown.
static BOUND: LazyLock<RwLock<HashMap<(usize, u8), u8>>> = LazyLock::new(Default::default);
/// The entries each layout (by an id of its choosing) published, to replace them later.
static OWNED: LazyLock<Mutex<HashMap<usize, Vec<(usize, u8)>>>> = LazyLock::new(Default::default);
/// This reflow's compositor-only style changes.
static CHANGED: LazyLock<Mutex<Vec<(usize, u8)>>> = LazyLock::new(Default::default);
/// Set when this reflow had any other style change with damage.
static OTHER_CHANGE: AtomicBool = AtomicBool::new(false);

/// 0 for the element itself, 1 for `::before`, 2 for `::after`; `None` for other pseudos.
pub fn pseudo_code(pseudo: Option<&PseudoElement>) -> Option<u8> {
    match pseudo {
        None => Some(0),
        Some(PseudoElement::Before) => Some(1),
        Some(PseudoElement::After) => Some(2),
        Some(_) => None,
    }
}

/// The WebRender property binding key for a bound property. The top bit keeps these apart
/// from the keys Servo allocates itself (caret, pinch zoom).
pub fn binding_key(node: usize, pseudo: u8, property: u8) -> u64 {
    (1 << 63) | ((node as u64 & 0x0000_ffff_ffff_ffff) << 4) | ((pseudo as u64) << 2) | property as u64
}

/// Layout: replace the bindings `layout_id` published with `entries`.
pub fn publish_bindings(layout_id: usize, entries: Vec<((usize, u8), u8)>) {
    let mut bound = BOUND.write().unwrap_or_else(|e| e.into_inner());
    let mut owned = OWNED.lock().unwrap_or_else(|e| e.into_inner());
    for key in owned.remove(&layout_id).unwrap_or_default() {
        bound.remove(&key);
    }
    let keys = entries.iter().map(|(k, _)| *k).collect();
    for (key, mask) in entries {
        *bound.entry(key).or_default() |= mask;
    }
    owned.insert(layout_id, keys);
}

pub fn bound_mask(node: usize, pseudo: u8) -> u8 {
    BOUND
        .read()
        .map(|b| b.get(&(node, pseudo)).copied().unwrap_or(0))
        .unwrap_or(0)
}

/// Style: an element's (or pseudo element's) style changed with damage.
pub(crate) static SVG_CHANGES: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Style: an SVG element's computed style changed.
pub fn note_svg_style_change(node: usize) {
    SVG_CHANGES.lock().unwrap_or_else(|e| e.into_inner()).push(node);
}

/// Script, right after the reflow: the SVG elements whose style it changed.
pub fn take_svg_changes() -> Vec<usize> {
    std::mem::take(&mut *SVG_CHANGES.lock().unwrap_or_else(|e| e.into_inner()))
}

pub fn note_style_change(node: usize, pseudo: Option<&PseudoElement>, old: &ComputedValues, new: &ComputedValues) {
    let compositor_only = pseudo_code(pseudo).is_some_and(|code| {
        let mask = bound_mask(node, code);
        let mask = if mask & CULLED != 0 { mask | OPACITY | TRANSFORM } else { mask };
        mask != 0 && only_bound_properties_changed(old, new, mask) && {
            CHANGED.lock().unwrap_or_else(|e| e.into_inner()).push((node, code));
            true
        }
    });
    if !compositor_only {
        OTHER_CHANGE.store(true, Ordering::Relaxed);
    }
}

/// Layout: start of a reflow.
pub fn reset() {
    CHANGED.lock().unwrap_or_else(|e| e.into_inner()).clear();
    OTHER_CHANGE.store(false, Ordering::Relaxed);
}

/// Layout: this reflow's compositor-only changes, or `None` if anything else changed.
pub fn take_changes() -> Option<Vec<(usize, u8)>> {
    let changes = std::mem::take(&mut *CHANGED.lock().unwrap_or_else(|e| e.into_inner()));
    (!OTHER_CHANGE.swap(false, Ordering::Relaxed)).then_some(changes)
}

/// Whether `old` and `new` differ only in the properties of `mask`.
fn only_bound_properties_changed(old: &ComputedValues, new: &ComputedValues, mask: u8) -> bool {
    macro_rules! same {
        ($($get:ident),*) => { $(old.$get() == new.$get())&&* };
    }
    let rest_same = same!(
        get_background, get_border, get_column, get_counters, get_font, get_inherited_box,
        get_inherited_svg, get_inherited_table, get_inherited_text, get_inherited_ui, get_list,
        get_margin, get_outline, get_padding, get_position, get_svg, get_table, get_text, get_ui
    ) && old.writing_mode == new.writing_mode &&
        old.effective_zoom == new.effective_zoom &&
        old.custom_properties() == new.custom_properties();
    if !rest_same {
        return false;
    }
    let effects_ok = {
        let mut e = new.get_effects().clone();
        if mask & OPACITY != 0 {
            e.opacity = old.get_effects().opacity;
        }
        e == *old.get_effects()
    };
    let box_ok = {
        let mut b = new.get_box().clone();
        if mask & TRANSFORM != 0 {
            let o = old.get_box();
            b.transform = o.transform.clone();
            b.translate = o.translate.clone();
            b.rotate = o.rotate.clone();
            b.scale = o.scale.clone();
        }
        b == *old.get_box()
    };
    effects_ok && box_ok
}
