/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Tern patch: layout side of compositor-driven `opacity`/transform animations (see
//! `script::tern_compositor`). Bindings are made while building the stacking context tree
//! (transforms: reference frames) and the display list (opacity: stacking context filters);
//! on a frame whose only style changes are to bound properties, layout sends the new values
//! (`values_for_bindings`) instead of a new display list.

use std::cell::RefCell;
use std::sync::Arc;

use app_units::Au;
use servo_arc::Arc as ServoArc;
use style::animation::{AnimationSetKey, DocumentAnimationSet};
use style::properties::ComputedValues;
use webrender_api::units::LayoutTransform;
use webrender_api::{PropertyBindingKey, PropertyValue};

use crate::fragment_tree::BoxFragment;
use crate::geom::PhysicalRect;
use crate::style_ext::ComputedValuesExt;

thread_local! {
    /// The animations of the document being laid out (set at the start of each reflow).
    static ANIMATIONS: RefCell<Option<DocumentAnimationSet>> = const { RefCell::new(None) };
}

pub(crate) fn set_animations(animations: &DocumentAnimationSet) {
    ANIMATIONS.with(|a| *a.borrow_mut() = Some(animations.clone()));
}

/// A WebRender property binding of a compositor-animated property.
#[derive(Clone)]
pub(crate) struct Binding {
    pub key: u64,
    pub node: usize,
    pub pseudo: u8,
    pub property: u8,
    pub fragment: Arc<BoxFragment>,
    /// For transforms: the border rect the matrix is computed for.
    pub border_rect: PhysicalRect<Au>,
}

/// The (node, pseudo code) of a fragment and the compositor-animatable property bits of its
/// live animations, if it may be bound.
pub(crate) fn eligible(fragment: &BoxFragment) -> Option<(usize, u8, u8)> {
    let tag = fragment.base.tag?;
    if tag.pseudo_element_chain.secondary.is_some() {
        return None;
    }
    let pseudo = tag.pseudo_element_chain.primary;
    let code = script::tern_compositor::pseudo_code(pseudo.as_ref())?;
    let mask = ANIMATIONS.with(|a| {
        let animations = a.borrow();
        let sets = animations.as_ref()?.sets.read();
        sets.get(&AnimationSetKey::new(tag.node, pseudo))?.tern_compositor_mask()
    })?;
    Some((tag.node.0, code, mask))
}

/// Make a binding for `property` of `fragment` if it is eligible.
pub(crate) fn binding(fragment: &Arc<BoxFragment>, property: u8, border_rect: PhysicalRect<Au>) -> Option<Binding> {
    let (node, pseudo, mask) = eligible(fragment)?;
    (mask & property != 0).then(|| Binding {
        key: script::tern_compositor::binding_key(node, pseudo, property),
        node,
        pseudo,
        property,
        fragment: fragment.clone(),
        border_rect,
    })
}

/// A fragment culled for a non-invertible transform (any element, animated or not).
pub(crate) fn culled(fragment: &Arc<BoxFragment>, border_rect: PhysicalRect<Au>) -> Option<Binding> {
    let tag = fragment.base.tag?;
    if tag.pseudo_element_chain.secondary.is_some() {
        return None;
    }
    let pseudo = script::tern_compositor::pseudo_code(tag.pseudo_element_chain.primary.as_ref())?;
    Some(Binding {
        key: 0,
        node: tag.node.0,
        pseudo,
        property: script::tern_compositor::CULLED,
        fragment: fragment.clone(),
        border_rect,
    })
}

/// Publish the bindings of the display list just built.
pub(crate) fn publish(layout_id: usize, bindings: &[Binding]) {
    let entries = bindings
        .iter()
        .map(|b| ((b.node, b.pseudo), b.property))
        .collect();
    script::tern_compositor::publish_bindings(layout_id, entries);
}

/// The current values of the bindings for the changed (node, pseudo) pairs, from the
/// fragments' (already repaired) styles. `None` if a changed element has no binding of
/// the right kind or its new value cannot be used, so a full rebuild is needed. Changes to
/// elements that are still culled (non-invertible transform) need no value.
pub(crate) fn values_for_bindings(
    bindings: &[Binding],
    changes: &[(usize, u8)],
) -> Option<(Vec<PropertyValue<f32>>, Vec<PropertyValue<LayoutTransform>>)> {
    let mut floats = Vec::new();
    let mut transforms = Vec::new();
    for change in changes {
        let mut found = false;
        for b in bindings.iter().filter(|b| (b.node, b.pseudo) == *change) {
            found = true;
            let style: ServoArc<ComputedValues> = b.fragment.style().clone();
            let invertible_transform = || {
                style.has_effective_transform(b.fragment.base.flags)
                    .then(|| b.fragment.calculate_transform_matrix(&b.border_rect))
                    .flatten()
                    .filter(|t| t.is_invertible())
            };
            match b.property {
                script::tern_compositor::CULLED => {
                    // Displayed again: the stacking context tree must be rebuilt.
                    if invertible_transform().is_some() {
                        return None;
                    }
                },
                script::tern_compositor::OPACITY => floats.push(PropertyValue {
                    key: PropertyBindingKey::new(b.key),
                    value: style.get_effects().opacity,
                }),
                _ => transforms.push(PropertyValue {
                    key: PropertyBindingKey::new(b.key),
                    value: invertible_transform()?,
                }),
            }
        }
        if !found {
            return None;
        }
    }
    Some((floats, transforms))
}
