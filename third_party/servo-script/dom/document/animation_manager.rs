/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The set of animations for a document.

#![cfg_attr(crown, allow(crown::jscontext_first_arg))]

use std::cell::Cell;
use std::sync::Arc;
use std::time::Duration;

use cssparser::ToCss;
use embedder_traits::{AnimationState as AnimationsPresentState, UntrustedNodeAddress};
use js::context::NoGC;
use stylo_atoms::Atom;
use layout_api::AnimatingImages;
use libc::c_void;
use paint_api::ImageUpdate;
use parking_lot::RwLock;
use rustc_hash::FxHashMap;
use script_bindings::cell::DomRefCell;
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::refcounted::Trusted;
use serde::{Deserialize, Serialize};
use servo_base::id::PipelineId;
use servo_constellation_traits::ScriptToConstellationMessage;
use style::animation::{
    Animation, AnimationSetKey, AnimationState, DocumentAnimationSet, ElementAnimationSet,
    KeyframesIterationState, Transition,
};
use style::dom::OpaqueNode;
use style::selector_parser::PseudoElement;
use timers::TimerId;

use crate::dom::NodeFlags;
use crate::dom::animation::CssAnimationBinding;
use crate::dom::bindings::codegen::Bindings::AnimationEffectBinding::{
    FillMode, OptionalEffectTiming, PlaybackDirection,
};
use crate::dom::bindings::codegen::UnionTypes::UnrestrictedDoubleOrString;
use crate::dom::animationevent::AnimationEvent;
use crate::dom::bindings::codegen::Bindings::AnimationEventBinding::AnimationEventInit;
use crate::dom::bindings::codegen::Bindings::EventBinding::EventInit;
use crate::dom::bindings::codegen::Bindings::TransitionEventBinding::TransitionEventInit;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::trace::NoTrace;
use crate::dom::event::Event;
use crate::dom::node::{Node, NodeDamage, NodeTraits, from_untrusted_node_address};
use crate::dom::transitionevent::TransitionEvent;
use crate::dom::window::Window;
use crate::event_loop::script_thread::with_script_thread;

/// The set of animations for a document.
#[derive(Default, JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct AnimationManager {
    /// The map of nodes to their animation states.
    #[no_trace]
    sets: DocumentAnimationSet,

    /// The set of [`AnimatingImages`] which is used to communicate the addition
    /// and removal of animating images from layout.
    #[no_trace]
    #[conditional_malloc_size_of]
    animating_images: Arc<RwLock<AnimatingImages>>,

    /// Whether or not we have animations that are running.
    has_running_animations: Cell<bool>,

    /// A map of nodes with in-progress CSS transitions or pending events.
    rooted_animation_nodes: DomRefCell<FxHashMap<NoTrace<OpaqueNode>, Dom<Node>>>,

    /// A map of nodes with in-progress image animations. This is kept outside
    /// of [`Self::animating_images`] as that data structure is shared with layout.
    rooted_image_nodes: DomRefCell<FxHashMap<NoTrace<OpaqueNode>, Dom<Node>>>,

    /// A list of pending animation-related events.
    pending_events: DomRefCell<Vec<TransitionOrAnimationEvent>>,

    /// Tern patch: `Animation` objects handed out by `getAnimations()` for CSS animations and
    /// transitions that have not finished or been canceled yet.
    dom_animations: DomRefCell<Vec<Dom<crate::dom::animation::Animation>>>,

    /// Tern patch: script-created animations that are pending, playing or in effect, in
    /// composite order (<https://drafts.csswg.org/web-animations-1/#animation-composite-order>).
    script_animations: DomRefCell<Vec<Dom<crate::dom::animation::Animation>>>,

    /// Tern patch: the last identifier given to a script animation's stylo entry.
    next_script_animation_id: Cell<u64>,

    /// Tern patch: queued `finish` / `cancel` events of `Animation` objects
    /// (<https://drafts.csswg.org/web-animations-1/#pending-animation-event-queue>).
    pending_playback_events: DomRefCell<Vec<PendingPlaybackEvent>>,

    /// The timeline value at the last time all animations were marked dirty.
    /// This is used to prevent marking animations dirty when the timeline
    /// has not changed.
    timeline_value_at_last_dirty: Cell<f64>,

    /// The [`TimerId`] of the currently scheduled animated image update callback.
    #[no_trace]
    image_callback_timer_id: Cell<Option<TimerId>>,
}

impl AnimationManager {
    pub(crate) fn new() -> Self {
        AnimationManager {
            sets: Default::default(),
            animating_images: Default::default(),
            has_running_animations: Cell::new(false),
            rooted_animation_nodes: Default::default(),
            rooted_image_nodes: Default::default(),
            pending_events: Default::default(),
            dom_animations: Default::default(),
            script_animations: Default::default(),
            next_script_animation_id: Cell::new(0),
            pending_playback_events: Default::default(),
            timeline_value_at_last_dirty: Cell::new(0.0),
            image_callback_timer_id: Default::default(),
        }
    }

    pub(crate) fn animating_images(&self) -> Arc<RwLock<AnimatingImages>> {
        self.animating_images.clone()
    }

    pub(crate) fn sets(&self) -> DocumentAnimationSet {
        self.sets.clone()
    }

    pub(crate) fn clear(&self) {
        self.sets.sets.write().clear();
        self.animating_images.write().node_to_state_map.clear();
        self.rooted_animation_nodes.borrow_mut().clear();
        self.rooted_image_nodes.borrow_mut().clear();
        self.pending_events.borrow_mut().clear();
        self.dom_animations.borrow_mut().clear();
        self.script_animations.borrow_mut().clear();
        self.pending_playback_events.borrow_mut().clear();
    }

    /// Tern patch: a new identifier for a script animation's entry in the animation set.
    pub(crate) fn next_script_animation_id(&self) -> u64 {
        self.next_script_animation_id
            .set(self.next_script_animation_id.get() + 1);
        self.next_script_animation_id.get()
    }

    /// Tern patch: keep `animation` (a script animation) updated every animation frame.
    pub(crate) fn register_script_animation(
        &self,
        _window: &Window,
        animation: &crate::dom::animation::Animation,
    ) {
        let mut list = self.script_animations.borrow_mut();
        if !list.iter().any(|a| std::ptr::eq(&**a, animation)) {
            list.push(Dom::from_ref(animation));
        }
    }

    /// Tern patch: ask for animation frames now (a script animation started or has events).
    pub(crate) fn ensure_animation_frames(&self, window: &Window) {
        if !self.has_running_animations.get() {
            self.has_running_animations.set(true);
            self.handle_animation_presence_or_pending_events_change(window);
        }
    }

    fn script_animations_need_ticks(&self) -> bool {
        self.script_animations
            .borrow()
            .iter()
            .any(|a| a.needs_ticks() || a.finish_notification_pending())
    }

    /// Tern patch: put the value of script animation `id` for `target` in the animation set
    /// (moving it from `old_key` if the target changed) and mark the target for restyle.
    /// Returns the key the animation is now stored under.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn set_script_animation_value(
        &self,
        no_gc: &NoGC,
        id: u64,
        old_key: Option<AnimationSetKey>,
        target: &crate::dom::element::Element,
        pseudo_element: Option<PseudoElement>,
        progress: Option<f64>,
        effect: &crate::dom::animations::keyframeeffect::KeyframeEffect,
        keyframes_changed: bool,
        progress_changed: bool,
    ) -> AnimationSetKey {
        let node = target.upcast::<Node>();
        let key = AnimationSetKey::new(node.to_opaque(), pseudo_element);
        let moved = old_key.as_ref().is_some_and(|old| *old != key);
        if moved {
            self.remove_script_animation_value(no_gc, id, old_key.as_ref().unwrap());
        }
        let needs_insert = old_key.is_none() || moved;
        {
            let mut sets = self.sets.sets.write();
            let set = sets.entry(key.clone()).or_default();
            match set.script_animations.iter_mut().find(|a| a.id == id) {
                Some(entry) => {
                    if keyframes_changed {
                        entry.set_keyframes(effect.stylo_keyframes(), effect.stylo_composition());
                    }
                    entry.progress = progress;
                },
                None => {
                    let mut entry = style::animation::ScriptAnimation::new(
                        id,
                        effect.stylo_keyframes(),
                        effect.stylo_composition(),
                    );
                    entry.progress = progress;
                    set.script_animations.push(entry);
                },
            }
        }
        // The node must stay alive while the animation set refers to it by address, and
        // stylo only asks for animation rules of nodes that may have animations.
        self.rooted_animation_nodes
            .borrow_mut()
            .entry(NoTrace(key.node))
            .or_insert_with(|| Dom::from_ref(node));
        node.set_flag(NodeFlags::HAS_EVER_ANIMATED, true);
        if needs_insert || keyframes_changed || progress_changed {
            node.dirty(no_gc, NodeDamage::Style);
        }
        key
    }

    /// Tern patch: remove script animation `id`'s values from the animation set.
    pub(crate) fn remove_script_animation_value(&self, no_gc: &NoGC, id: u64, key: &AnimationSetKey) {
        let removed = {
            let mut sets = self.sets.sets.write();
            match sets.get_mut(key) {
                Some(set) => {
                    let before = set.script_animations.len();
                    set.script_animations.retain(|a| a.id != id);
                    before != set.script_animations.len()
                },
                None => false,
            }
        };
        if removed {
            if let Some(node) = self.rooted_animation_nodes.borrow().get(&NoTrace(key.node)) {
                node.dirty(no_gc, NodeDamage::Style);
            }
        }
    }

    /// Tern patch: run pending tasks and update the finished state and values of script
    /// animations for the current animation frame.
    pub(crate) fn update_script_animations(&self, cx: &mut js::context::JSContext, window: &Window) {
        let animations: Vec<DomRoot<crate::dom::animation::Animation>> = self
            .script_animations
            .borrow()
            .iter()
            .map(|a| DomRoot::from_ref(&**a))
            .collect();
        for animation in &animations {
            animation.tick(cx);
        }
        self.script_animations.borrow_mut().retain(|a| {
            a.needs_ticks() || a.has_style_value() || a.finish_notification_pending()
        });
        if self.script_animations_need_ticks() {
            self.ensure_animation_frames(window);
        }
    }

    /// Tern patch: queue a `finish` or `cancel` event of `animation`.
    pub(crate) fn queue_playback_event(
        &self,
        window: &Window,
        animation: &crate::dom::animation::Animation,
        type_: Atom,
        current_time: Option<f64>,
        timeline_time: Option<f64>,
    ) {
        self.pending_playback_events
            .borrow_mut()
            .push(PendingPlaybackEvent {
                animation: Dom::from_ref(animation),
                type_,
                current_time,
                timeline_time,
            });
        self.ensure_animation_frames(window);
    }

    /// Tern patch: script animations targeting nodes accepted by `filter` that are relevant,
    /// in composite order.
    fn relevant_script_animations(
        &self,
        filter: &dyn Fn(&Node, Option<PseudoElement>) -> bool,
    ) -> Vec<DomRoot<crate::dom::animation::Animation>> {
        self.script_animations
            .borrow()
            .iter()
            .filter(|a| a.is_relevant())
            .filter(|a| {
                a.target()
                    .is_some_and(|t| filter(t.upcast::<Node>(), a.target_pseudo_element()))
            })
            .map(|a| DomRoot::from_ref(&**a))
            .collect()
    }

    /// Tern patch: `Animation.cancel()` on a CSS animation or transition.
    pub(crate) fn cancel_css_animation(&self, no_gc: &NoGC, binding: &CssAnimationBinding) {
        let canceled = {
            let mut sets = self.sets.sets.write();
            match sets.get_mut(&binding.key) {
                Some(set) if binding.is_transition => {
                    let mut found = false;
                    for t in set.transitions.iter_mut() {
                        if t.property_animation.property_id().name() == binding.name &&
                            t.state != AnimationState::Finished
                        {
                            t.state = AnimationState::Canceled;
                            found = true;
                        }
                    }
                    found
                },
                Some(set) => set.cancel_css_animation_from_script(&Atom::from(binding.name.as_str())),
                None => false,
            }
        };
        if canceled {
            if let Some(node) = self.rooted_animation_nodes.borrow().get(&NoTrace(binding.key.node)) {
                node.dirty(no_gc, NodeDamage::Style);
            }
        }
    }

    /// Tern patch: `Animation.pause()` / `play()` on a CSS animation.
    pub(crate) fn set_css_animation_paused(
        &self,
        no_gc: &NoGC,
        window: &Window,
        binding: &CssAnimationBinding,
        paused: bool,
        now: f64,
    ) {
        {
            let mut sets = self.sets.sets.write();
            let Some(set) = sets.get_mut(&binding.key) else {
                return;
            };
            for a in set.animations.iter_mut() {
                if *a.name == *binding.name && a.state != AnimationState::Canceled {
                    if paused {
                        a.pause_from_script(now);
                    } else {
                        a.play_from_script(now);
                    }
                }
            }
            set.dirty = true;
        }
        if let Some(node) = self.rooted_animation_nodes.borrow().get(&NoTrace(binding.key.node)) {
            node.dirty(no_gc, NodeDamage::Style);
        }
        if !paused {
            self.ensure_animation_frames(window);
        }
    }

    /// Tern patch: the current time (ms) of a CSS animation: time since its start including
    /// the delay and finished iterations.
    pub(crate) fn css_current_time_ms(&self, binding: &CssAnimationBinding, now: f64) -> Option<f64> {
        let sets = self.sets.sets.read();
        let set = sets.get(&binding.key)?;
        if binding.is_transition {
            let t = set
                .transitions
                .iter()
                .find(|t| t.property_animation.property_id().name() == binding.name)?;
            return Some((now - t.start_time + t.delay) * 1000.);
        }
        let a = set.animations.iter().find(|a| *a.name == *binding.name)?;
        let iterations_done = match a.iteration_state {
            KeyframesIterationState::Finite(current, _) |
            KeyframesIterationState::Infinite(current) => current,
        };
        let progress = a.raw_progress(now)?;
        Some(((progress + iterations_done) * a.duration + a.delay) * 1000.)
    }

    /// Tern patch: the start time (ms on the document timeline) of a running CSS animation.
    pub(crate) fn css_start_time_ms(&self, binding: &CssAnimationBinding) -> Option<f64> {
        let sets = self.sets.sets.read();
        let set = sets.get(&binding.key)?;
        if binding.is_transition {
            let t = set
                .transitions
                .iter()
                .find(|t| t.property_animation.property_id().name() == binding.name)?;
            return Some((t.start_time - t.delay) * 1000.);
        }
        let a = set.animations.iter().find(|a| *a.name == *binding.name)?;
        if matches!(a.state, AnimationState::Paused(_) | AnimationState::Canceled) {
            return None;
        }
        let iterations_done = match a.iteration_state {
            KeyframesIterationState::Finite(current, _) |
            KeyframesIterationState::Infinite(current) => current,
        };
        Some((a.started_at - a.delay - iterations_done * a.duration) * 1000.)
    }

    /// Tern patch: the current state of the CSS animation or transition `binding` refers to.
    pub(crate) fn css_state(&self, binding: &CssAnimationBinding) -> Option<AnimationState> {
        css_state_in(&self.sets.sets.read(), binding)
    }

    /// Tern patch: drop `Animation` objects whose CSS animation left the animation set.
    fn prune_dom_animations(&self, sets: &style::FxHashMap<AnimationSetKey, ElementAnimationSet>) {
        // Keep objects that still have a queued end/cancel event: it settles them.
        let pending = self.pending_events.borrow();
        self.dom_animations.borrow_mut().retain(|a| {
            a.css_binding().is_some_and(|binding| {
                css_state_in(sets, &binding).is_some() ||
                    pending.iter().any(|e| {
                        e.node == binding.key.node &&
                            e.pseudo_element == binding.key.pseudo_element &&
                            e.property_or_animation_name == binding.name &&
                            e.event_type.is_transition_event() == binding.is_transition
                    })
            })
        });
    }

    /// Tern patch: <https://drafts.csswg.org/web-animations-1/#dom-animatable-getanimations>
    /// for CSS animations and transitions. Returns the same `Animation` object for the same
    /// running animation across calls.
    pub(crate) fn get_animations(
        &self,
        cx: &mut js::context::JSContext,
        window: &Window,
        filter: &dyn Fn(&Node, Option<PseudoElement>) -> bool,
    ) -> Vec<DomRoot<crate::dom::animation::Animation>> {
        // Stylo keeps times as f32 seconds: round to whole microseconds so 0.4s reads as 400ms.
        let ms = |seconds: f64| (seconds * 1e6).round() / 1e3;
        // Collect the live animations first: creating DOM objects must not hold the lock.
        let mut live: Vec<(DomRoot<Node>, CssAnimationBinding, OptionalEffectTiming)> = vec![];
        {
            let sets = self.sets.sets.read();
            self.prune_dom_animations(&sets);
            let rooted = self.rooted_animation_nodes.borrow();
            for (key, set) in sets.iter() {
                let Some(node) = rooted.get(&NoTrace(key.node)) else {
                    continue;
                };
                if !filter(node, key.pseudo_element) {
                    continue;
                }
                let alive = |state: &AnimationState| {
                    !matches!(state, AnimationState::Finished | AnimationState::Canceled)
                };
                for t in set.transitions.iter().filter(|t| alive(&t.state)) {
                    live.push((
                        DomRoot::from_ref(&**node),
                        CssAnimationBinding {
                            key: key.clone(),
                            name: t.property_animation.property_id().name().to_string(),
                            is_transition: true,
                        },
                        OptionalEffectTiming {
                            delay: Finite::new(ms(t.delay)),
                            duration: Some(UnrestrictedDoubleOrString::UnrestrictedDouble(
                                ms(t.property_animation.duration),
                            )),
                            iterations: Some(1.),
                            fill: Some(FillMode::Backwards),
                            ..OptionalEffectTiming::empty()
                        },
                    ));
                }
                // A finished CSS animation that fills forwards is still in effect, so it stays
                // relevant: <https://drafts.csswg.org/web-animations-1/#relevant-animation>.
                // Note: stylo drops finished animations at the element's next restyle (the end
                // value is baked into the style), after which they leave getAnimations().
                let in_effect = |a: &Animation| {
                    alive(&a.state) ||
                        (a.state == AnimationState::Finished &&
                            matches!(
                                a.fill_mode,
                                style::values::specified::animation::AnimationFillMode::Forwards |
                                    style::values::specified::animation::AnimationFillMode::Both
                            ))
                };
                for a in set.animations.iter().filter(|a| in_effect(a)) {
                    let iterations = match a.iteration_state {
                        KeyframesIterationState::Finite(_, max) => max,
                        KeyframesIterationState::Infinite(_) => f64::INFINITY,
                    };
                    use style::values::specified::animation::{
                        AnimationDirection as D, AnimationFillMode as F,
                    };
                    live.push((
                        DomRoot::from_ref(&**node),
                        CssAnimationBinding {
                            key: key.clone(),
                            name: a.name.to_string(),
                            is_transition: false,
                        },
                        OptionalEffectTiming {
                            delay: Finite::new(ms(a.delay)),
                            duration: Some(UnrestrictedDoubleOrString::UnrestrictedDouble(
                                ms(a.duration),
                            )),
                            iterations: Some(iterations),
                            fill: Some(match a.fill_mode {
                                F::None => FillMode::None,
                                F::Forwards => FillMode::Forwards,
                                F::Backwards => FillMode::Backwards,
                                F::Both => FillMode::Both,
                            }),
                            direction: Some(match a.direction {
                                D::Normal => PlaybackDirection::Normal,
                                D::Reverse => PlaybackDirection::Reverse,
                                D::Alternate => PlaybackDirection::Alternate,
                                D::AlternateReverse => PlaybackDirection::Alternate_reverse,
                            }),
                            ..OptionalEffectTiming::empty()
                        },
                    ));
                }
            }
        }

        let mut result = Vec::with_capacity(live.len());
        for (node, binding, timing) in live {
            let existing = self
                .dom_animations
                .borrow()
                .iter()
                .find(|a| a.css_binding().as_ref() == Some(&binding))
                .map(|a| DomRoot::from_ref(&**a));
            let animation = match existing {
                Some(animation) => animation,
                None => {
                    let pseudo = binding
                        .key
                        .pseudo_element
                        .as_ref()
                        .map(|p| DOMString::from(p.to_css_string()));
                    let effect = crate::dom::animations::keyframeeffect::KeyframeEffect::new_for_css(
                        cx,
                        window,
                        node.downcast::<crate::dom::element::Element>(),
                        pseudo,
                        &timing,
                    );
                    let animation = crate::dom::animation::Animation::new_for_css(
                        cx,
                        window,
                        binding,
                        effect.upcast(),
                    );
                    self.dom_animations
                        .borrow_mut()
                        .push(Dom::from_ref(&*animation));
                    animation
                },
            };
            result.push(animation);
        }
        // Tern patch: script animations sort after CSS transitions and animations.
        result.extend(self.relevant_script_animations(filter));
        result
    }

    /// Tern patch: take the `Animation` objects settled by `events`, with whether each finished.
    fn take_settled_dom_animations(
        &self,
        events: &[TransitionOrAnimationEvent],
    ) -> Vec<(DomRoot<crate::dom::animation::Animation>, bool)> {
        let mut out = vec![];
        let list = self.dom_animations.borrow();
        if list.is_empty() {
            return out;
        }
        for event in events {
            let finished = match event.event_type {
                TransitionOrAnimationEventType::AnimationEnd |
                TransitionOrAnimationEventType::TransitionEnd => true,
                TransitionOrAnimationEventType::AnimationCancel |
                TransitionOrAnimationEventType::TransitionCancel => false,
                _ => continue,
            };
            let binding = CssAnimationBinding {
                key: AnimationSetKey {
                    node: event.node,
                    pseudo_element: event.pseudo_element,
                },
                name: event.property_or_animation_name.clone(),
                is_transition: event.event_type.is_transition_event(),
            };
            if let Some(i) = list
                .iter()
                .position(|a| a.css_binding().as_ref() == Some(&binding))
            {
                out.push((DomRoot::from_ref(&*list[i]), finished));
            }
        }
        out
    }

    // Mark all animations dirty, if they haven't been marked dirty since the
    // specified `current_timeline_value`. Returns true if animations were marked
    // dirty or false otherwise.
    pub(crate) fn mark_animating_nodes_as_dirty(
        &self,
        no_gc: &NoGC,
        current_timeline_value: f64,
    ) -> bool {
        if current_timeline_value <= self.timeline_value_at_last_dirty.get() {
            return false;
        }
        self.timeline_value_at_last_dirty
            .set(current_timeline_value);

        let sets = self.sets.sets.read();
        let rooted_nodes = self.rooted_animation_nodes.borrow();
        for node in sets
            .keys()
            .filter_map(|key| rooted_nodes.get(&NoTrace(key.node)))
        {
            node.dirty(no_gc, NodeDamage::Style);
        }

        true
    }

    pub(crate) fn update_for_new_timeline_value(&self, window: &Window, now: f64) {
        let pipeline_id = window.pipeline_id();
        let mut sets = self.sets.sets.write();

        for (key, set) in sets.iter_mut() {
            self.start_pending_animations(key, set, now, pipeline_id);

            // When necessary, iterate our running animations to the next iteration.
            if now > self.timeline_value_at_last_dirty.get() {
                for animation in set.animations.iter_mut() {
                    if animation.iterate_if_necessary(now) {
                        self.add_animation_event(
                            key,
                            animation,
                            TransitionOrAnimationEventType::AnimationIteration,
                            now,
                            pipeline_id,
                        );
                    }
                }
            }

            self.finish_running_animations(key, set, now, pipeline_id);
        }

        self.unroot_unused_nodes(&sets);
    }

    /// Cancel animations for the given node, if any exist.
    pub(crate) fn cancel_animations_for_node(&self, node: &Node) {
        if !node.get_flag(NodeFlags::HAS_EVER_ANIMATED) {
            return;
        }

        let opaque_node = node.to_opaque();
        let animation_keys = [
            AnimationSetKey::new_for_non_pseudo(opaque_node),
            AnimationSetKey::new_for_pseudo(opaque_node, PseudoElement::Before),
            AnimationSetKey::new_for_pseudo(opaque_node, PseudoElement::After),
        ];

        let mut animations = self.sets.sets.write();
        for key in animation_keys {
            if let Some(set) = animations.get_mut(&key) {
                set.cancel_all_animations();
            }
        }

        self.animating_images().write().remove(opaque_node);
        self.rooted_image_nodes
            .borrow_mut()
            .remove(&NoTrace(opaque_node));
    }

    /// This does five things:
    ///  - Cancel animations for any nodes that are no longer being rendered or delegating rendering.
    ///  - Process any new animations that were discovered after reflow.
    ///  - Collect pending events for any animations that changed state.
    ///  - Root any nodes with newly animating images
    ///  - Schedule an image update for newly animating images
    pub(crate) fn do_post_reflow_update(&self, window: &Window, now: f64) {
        let mut sets = self.sets.sets.write();
        {
            let rooted_nodes = self.rooted_animation_nodes.borrow();
            for (key, set) in sets.iter_mut() {
                if rooted_nodes.get(&NoTrace(key.node)).is_some_and(|node| {
                    !node.is_being_rendered_or_delegates_rendering(key.pseudo_element)
                }) {
                    set.cancel_all_animations();
                }
            }
        }

        let pipeline_id = window.pipeline_id();
        self.root_newly_animating_dom_nodes(&sets);

        for (key, set) in sets.iter_mut() {
            self.handle_canceled_animations(key, set, now, pipeline_id);
            self.handle_new_animations(key, set, now, pipeline_id);
        }

        // Remove empty states from our collection of states in order to free
        // up space as soon as we are no longer tracking any animations for
        // a node.
        sets.retain(|_, state| !state.is_empty());
        self.prune_dom_animations(&sets);
        let have_running_animations = sets.values().any(|state| state.needs_animation_ticks());
        drop(sets);
        let have_running_animations = have_running_animations || self.script_animations_need_ticks();

        self.update_running_animations_presence(window, have_running_animations);

        // Cancel animations for any images that are no longer rendering.
        self.rooted_image_nodes
            .borrow_mut()
            .retain(|opaque_node, node| {
                if node.is_being_rendered(None) {
                    return true;
                }
                self.animating_images.write().remove(opaque_node.0);
                false
            });

        if self.animating_images().write().clear_dirty() {
            self.root_nodes_with_newly_animating_images();
            self.maybe_schedule_image_animation_update(window, now);
        }
    }

    pub(crate) fn update_active_image_animation_frames(&self, window: &Window, now: f64) {
        if self.animating_images.read().is_empty() {
            return;
        }

        let updates = self
            .animating_images
            .write()
            .node_to_state_map
            .values_mut()
            .filter_map(|state| {
                if !state.update_frame_for_animation_timeline_value(now) {
                    return None;
                }

                let image = &state.image;
                let frame = image
                    .frame_data(state.active_frame)
                    .expect("No frame found")
                    .clone();
                if let Some(mut descriptor) =
                    image.webrender_image_descriptor_and_offset_for_frame()
                {
                    descriptor.offset = frame.byte_range.start as i32;
                    Some(ImageUpdate::UpdateImageForAnimation(
                        image.id.unwrap(),
                        descriptor,
                    ))
                } else {
                    error!("Doing normal image update which will be slow!");
                    None
                }
            })
            .collect();
        window
            .paint_api()
            .update_images(window.webview_id().into(), updates);

        self.maybe_schedule_image_animation_update(window, now);
    }

    fn root_nodes_with_newly_animating_images(&self) {
        let mut rooted_nodes = self.rooted_image_nodes.borrow_mut();
        for opaque_node in self.animating_images.read().node_to_state_map.keys() {
            root_node_and_mark_as_having_animated(&mut rooted_nodes, *opaque_node);
        }
    }

    fn maybe_schedule_image_animation_update(&self, window: &Window, now: f64) {
        with_script_thread(|script_thread| {
            if let Some(current_timer_id) = self.image_callback_timer_id.take() {
                self.image_callback_timer_id.set(None);
                script_thread.cancel_timer(current_timer_id);
            }

            if let Some(duration) = self.duration_to_next_image_animation_frame(now) {
                let trusted_window = Trusted::new(window);
                let timer_id = script_thread.schedule_timer(timers::TimerEventRequest {
                    callback: Box::new(move || {
                        let window = trusted_window.root();
                        window.Document().set_has_pending_animated_image_update();
                    }),
                    duration,
                });
                self.image_callback_timer_id.set(Some(timer_id));
            }
        })
    }

    fn duration_to_next_image_animation_frame(&self, now: f64) -> Option<Duration> {
        self.animating_images
            .read()
            .node_to_state_map
            .values()
            .filter_map(|state| state.duration_to_next_frame(now))
            .min()
    }

    fn update_running_animations_presence(&self, window: &Window, new_value: bool) {
        let had_running_animations = self.has_running_animations.get();
        if new_value == had_running_animations {
            return;
        }

        self.has_running_animations.set(new_value);
        self.handle_animation_presence_or_pending_events_change(window);
    }

    fn handle_animation_presence_or_pending_events_change(&self, window: &Window) {
        let has_running_animations = self.has_running_animations.get();
        let has_pending_events = !self.pending_events.borrow().is_empty() ||
            !self.pending_playback_events.borrow().is_empty();

        // Do not send the AnimationCallbacksAbsent state until all pending
        // animation events are delivered.
        let state = match has_running_animations || has_pending_events {
            true => AnimationsPresentState::AnimationsPresent,
            false => AnimationsPresentState::NoAnimationsPresent,
        };
        window.send_to_constellation(ScriptToConstellationMessage::ChangeRunningAnimationsState(
            state,
        ));
    }

    pub(crate) fn running_animation_count(&self) -> usize {
        self.sets
            .sets
            .read()
            .values()
            .map(|state| state.running_animation_and_transition_count())
            .sum()
    }

    /// Walk through the list of pending animations and start all of the ones that
    /// have left the delay phase.
    fn start_pending_animations(
        &self,
        key: &AnimationSetKey,
        set: &mut ElementAnimationSet,
        now: f64,
        pipeline_id: PipelineId,
    ) {
        for animation in set.animations.iter_mut() {
            if animation.state == AnimationState::Pending && animation.started_at <= now {
                animation.state = AnimationState::Running;
                self.add_animation_event(
                    key,
                    animation,
                    TransitionOrAnimationEventType::AnimationStart,
                    now,
                    pipeline_id,
                );
            }
        }

        for transition in set.transitions.iter_mut() {
            if transition.state == AnimationState::Pending && transition.start_time <= now {
                transition.state = AnimationState::Running;
                self.add_transition_event(
                    key,
                    transition,
                    TransitionOrAnimationEventType::TransitionStart,
                    now,
                    pipeline_id,
                );
            }
        }
    }

    /// Walk through the list of running animations and remove all of the ones that
    /// have ended.
    fn finish_running_animations(
        &self,
        key: &AnimationSetKey,
        set: &mut ElementAnimationSet,
        now: f64,
        pipeline_id: PipelineId,
    ) {
        for animation in set.animations.iter_mut() {
            if animation.state == AnimationState::Running && animation.has_ended(now) {
                animation.state = AnimationState::Finished;
                self.add_animation_event(
                    key,
                    animation,
                    TransitionOrAnimationEventType::AnimationEnd,
                    now,
                    pipeline_id,
                );
            }
        }

        for transition in set.transitions.iter_mut() {
            if transition.state == AnimationState::Running && transition.has_ended(now) {
                transition.state = AnimationState::Finished;
                self.add_transition_event(
                    key,
                    transition,
                    TransitionOrAnimationEventType::TransitionEnd,
                    now,
                    pipeline_id,
                );
            }
        }
    }

    /// Send events for canceled animations. Currently this only handles canceled
    /// transitions, but eventually this should handle canceled CSS animations as
    /// well.
    fn handle_canceled_animations(
        &self,
        key: &AnimationSetKey,
        set: &mut ElementAnimationSet,
        now: f64,
        pipeline_id: PipelineId,
    ) {
        for transition in &set.transitions {
            if transition.state == AnimationState::Canceled {
                self.add_transition_event(
                    key,
                    transition,
                    TransitionOrAnimationEventType::TransitionCancel,
                    now,
                    pipeline_id,
                );
            }
        }

        for animation in &set.animations {
            if animation.state == AnimationState::Canceled {
                self.add_animation_event(
                    key,
                    animation,
                    TransitionOrAnimationEventType::AnimationCancel,
                    now,
                    pipeline_id,
                );
            }
        }

        set.clear_canceled_animations();
    }

    fn handle_new_animations(
        &self,
        key: &AnimationSetKey,
        set: &mut ElementAnimationSet,
        now: f64,
        pipeline_id: PipelineId,
    ) {
        for animation in set.animations.iter_mut() {
            animation.is_new = false;
        }

        for transition in set.transitions.iter_mut() {
            if transition.is_new {
                self.add_transition_event(
                    key,
                    transition,
                    TransitionOrAnimationEventType::TransitionRun,
                    now,
                    pipeline_id,
                );
                transition.is_new = false;
            }
        }
    }

    /// Ensure that all nodes with new animations are rooted. This should be called
    /// immediately after a restyle, to ensure that these addresses are still valid.
    fn root_newly_animating_dom_nodes(
        &self,
        sets: &style::FxHashMap<AnimationSetKey, ElementAnimationSet>,
    ) {
        let mut rooted_nodes = self.rooted_animation_nodes.borrow_mut();
        for (key, set) in sets.iter() {
            let opaque_node = key.node;
            if rooted_nodes.contains_key(&NoTrace(opaque_node)) {
                continue;
            }

            if set.animations.iter().any(|animation| animation.is_new) ||
                set.transitions.iter().any(|transition| transition.is_new)
            {
                root_node_and_mark_as_having_animated(&mut rooted_nodes, opaque_node);
            }
        }
    }

    // Unroot any nodes that we have rooted but are no longer tracking animations for.
    fn unroot_unused_nodes(&self, sets: &style::FxHashMap<AnimationSetKey, ElementAnimationSet>) {
        let pending_events = self.pending_events.borrow();
        let nodes: style::FxHashSet<OpaqueNode> = sets.keys().map(|key| key.node).collect();
        self.rooted_animation_nodes.borrow_mut().retain(|node, _| {
            nodes.contains(&node.0) || pending_events.iter().any(|event| event.node == node.0)
        });
    }

    fn add_transition_event(
        &self,
        key: &AnimationSetKey,
        transition: &Transition,
        event_type: TransitionOrAnimationEventType,
        now: f64,
        pipeline_id: PipelineId,
    ) {
        // Calculate the `elapsed-time` property of the event and take the absolute
        // value to prevent -0 values.
        let elapsed_time = match event_type {
            TransitionOrAnimationEventType::TransitionRun |
            TransitionOrAnimationEventType::TransitionStart => transition
                .property_animation
                .duration
                .min((-transition.delay).max(0.)),
            TransitionOrAnimationEventType::TransitionEnd => transition.property_animation.duration,
            TransitionOrAnimationEventType::TransitionCancel => {
                (now - transition.start_time).max(0.)
            },
            _ => unreachable!(),
        }
        .abs();

        self.pending_events
            .borrow_mut()
            .push(TransitionOrAnimationEvent {
                pipeline_id,
                event_type,
                node: key.node,
                pseudo_element: key.pseudo_element,
                property_or_animation_name: transition
                    .property_animation
                    .property_id()
                    .name()
                    .into(),
                elapsed_time,
            });
    }

    fn add_animation_event(
        &self,
        key: &AnimationSetKey,
        animation: &Animation,
        event_type: TransitionOrAnimationEventType,
        now: f64,
        pipeline_id: PipelineId,
    ) {
        let iteration_index = match animation.iteration_state {
            KeyframesIterationState::Finite(current, _) |
            KeyframesIterationState::Infinite(current) => current,
        };

        let active_duration = match animation.iteration_state {
            KeyframesIterationState::Finite(_, max) => max * animation.duration,
            KeyframesIterationState::Infinite(_) => f64::MAX,
        };

        // Calculate the `elapsed-time` property of the event and take the absolute
        // value to prevent -0 values.
        let elapsed_time = match event_type {
            TransitionOrAnimationEventType::AnimationStart => {
                (-animation.delay).max(0.).min(active_duration)
            },
            TransitionOrAnimationEventType::AnimationIteration => {
                iteration_index * animation.duration
            },
            TransitionOrAnimationEventType::AnimationEnd => {
                (iteration_index * animation.duration) + animation.current_iteration_duration()
            },
            TransitionOrAnimationEventType::AnimationCancel => {
                (iteration_index * animation.duration) + (now - animation.started_at).max(0.)
            },
            _ => unreachable!(),
        }
        .abs();

        self.pending_events
            .borrow_mut()
            .push(TransitionOrAnimationEvent {
                pipeline_id,
                event_type,
                node: key.node,
                pseudo_element: key.pseudo_element,
                property_or_animation_name: animation.name.to_string(),
                elapsed_time,
            });
    }

    /// An implementation of the final steps of
    /// <https://drafts.csswg.org/web-animations-1/#update-animations-and-send-events>.
    pub(crate) fn send_pending_events(&self, window: &Window, cx: &mut js::context::JSContext) {
        // > 4. Let events to dispatch be a copy of doc’s pending animation event queue.
        // > 5. Clear doc’s pending animation event queue.
        //
        // Take all of the events here, in case sending one of these events
        // triggers adding new events by forcing a layout.
        let events = std::mem::take(&mut *self.pending_events.safe_borrow_mut(cx.no_gc()));
        let playback_events =
            std::mem::take(&mut *self.pending_playback_events.safe_borrow_mut(cx.no_gc()));
        if events.is_empty() && playback_events.is_empty() {
            return;
        }
        let settled = self.take_settled_dom_animations(&events);

        // > 6. Perform a stable sort of the animation events in events to dispatch as follows:
        // >    1. Sort the events by their scheduled event time such that events that were
        // >       scheduled to occur earlier sort before events scheduled to occur later, and
        // >       events whose scheduled event time is unresolved sort before events with a
        // >       resolved scheduled event time.
        // >    2. Within events with equal scheduled event times, sort by their composite
        // >       order.
        //
        // TODO: Sorting of animation events isn't done yet.

        // 7. Dispatch each of the events in events to dispatch at their corresponding
        // target using the order established in the previous step.
        for event in events.into_iter() {
            // We root the node here to ensure that sending this event doesn't
            // unroot it as a side-effect.
            let node = match self
                .rooted_animation_nodes
                .borrow()
                .get(&NoTrace(event.node))
            {
                Some(node) => DomRoot::from_ref(&**node),
                None => {
                    warn!("Tried to send an event for an unrooted node");
                    continue;
                },
            };

            let event_atom = match event.event_type {
                TransitionOrAnimationEventType::AnimationEnd => atom!("animationend"),
                TransitionOrAnimationEventType::AnimationStart => atom!("animationstart"),
                TransitionOrAnimationEventType::AnimationCancel => atom!("animationcancel"),
                TransitionOrAnimationEventType::AnimationIteration => atom!("animationiteration"),
                TransitionOrAnimationEventType::TransitionCancel => atom!("transitioncancel"),
                TransitionOrAnimationEventType::TransitionEnd => atom!("transitionend"),
                TransitionOrAnimationEventType::TransitionRun => atom!("transitionrun"),
                TransitionOrAnimationEventType::TransitionStart => atom!("transitionstart"),
            };
            let parent = EventInit {
                bubbles: true,
                cancelable: false,
                composed: false,
            };

            let property_or_animation_name =
                DOMString::from(event.property_or_animation_name.clone());
            let pseudo_element = event
                .pseudo_element
                .map_or_else(DOMString::new, |pseudo_element| {
                    DOMString::from(pseudo_element.to_css_string())
                });
            let elapsed_time = Finite::new(event.elapsed_time as f32).unwrap();
            let window = node.owner_window();

            if event.event_type.is_transition_event() {
                let event_init = TransitionEventInit {
                    parent,
                    propertyName: property_or_animation_name,
                    elapsedTime: elapsed_time,
                    pseudoElement: pseudo_element,
                };
                TransitionEvent::new(cx, &window, event_atom, &event_init)
                    .upcast::<Event>()
                    .fire(cx, node.upcast());
            } else {
                let event_init = AnimationEventInit {
                    parent,
                    animationName: property_or_animation_name,
                    elapsedTime: elapsed_time,
                    pseudoElement: pseudo_element,
                };
                AnimationEvent::new(cx, &window, event_atom, &event_init)
                    .upcast::<Event>()
                    .fire(cx, node.upcast());
            }
        }

        // Tern patch: settle the finished promises / fire finish and cancel on Animation objects.
        for (animation, finished) in settled {
            animation.settle(cx, finished);
        }

        // Tern patch: `finish` / `cancel` events of script animations.
        for event in playback_events {
            let animation = DomRoot::from_ref(&*event.animation);
            let playback_event = crate::dom::animationplaybackevent::AnimationPlaybackEvent::new(
                cx,
                window,
                event.type_,
                event.current_time,
                event.timeline_time,
            );
            playback_event
                .upcast::<Event>()
                .fire(cx, animation.upcast());
        }

        if self.pending_events.borrow().is_empty() &&
            self.pending_playback_events.borrow().is_empty()
        {
            self.handle_animation_presence_or_pending_events_change(window);
        }
    }
}

/// Tern patch: look up the state of a CSS animation or transition in an animation set map.
fn css_state_in(
    sets: &style::FxHashMap<AnimationSetKey, ElementAnimationSet>,
    binding: &CssAnimationBinding,
) -> Option<AnimationState> {
    let set = sets.get(&binding.key)?;
    if binding.is_transition {
        set.transitions
            .iter()
            .find(|t| t.property_animation.property_id().name() == binding.name)
            .map(|t| t.state.clone())
    } else {
        set.animations
            .iter()
            .find(|a| *a.name == *binding.name)
            .map(|a| a.state.clone())
    }
}

/// The type of transition event to trigger. These are defined by
/// CSS Transitions § 6.1 and CSS Animations § 4.2
#[derive(Clone, Debug, Deserialize, JSTraceable, MallocSizeOf, Serialize)]
pub(crate) enum TransitionOrAnimationEventType {
    /// "The transitionrun event occurs when a transition is created (i.e., when it
    /// is added to the set of running transitions)."
    TransitionRun,
    /// "The transitionstart event occurs when a transition’s delay phase ends."
    TransitionStart,
    /// "The transitionend event occurs at the completion of the transition. In the
    /// case where a transition is removed before completion, such as if the
    /// transition-property is removed, then the event will not fire."
    TransitionEnd,
    /// "The transitioncancel event occurs when a transition is canceled."
    TransitionCancel,
    /// "The animationstart event occurs at the start of the animation. If there is
    /// an animation-delay then this event will fire once the delay period has expired."
    AnimationStart,
    /// "The animationiteration event occurs at the end of each iteration of an
    /// animation, except when an animationend event would fire at the same time."
    AnimationIteration,
    /// "The animationend event occurs when the animation finishes"
    AnimationEnd,
    /// "The animationcancel event occurs when the animation stops running in a way
    /// that does not fire an animationend event..."
    AnimationCancel,
}

impl TransitionOrAnimationEventType {
    /// Whether or not this event is a transition-related event.
    pub(crate) fn is_transition_event(&self) -> bool {
        match *self {
            Self::TransitionRun |
            Self::TransitionEnd |
            Self::TransitionCancel |
            Self::TransitionStart => true,
            Self::AnimationEnd |
            Self::AnimationIteration |
            Self::AnimationStart |
            Self::AnimationCancel => false,
        }
    }
}

/// Tern patch: a queued `finish` / `cancel` event of an `Animation` object.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct PendingPlaybackEvent {
    animation: Dom<crate::dom::animation::Animation>,
    #[no_trace]
    type_: Atom,
    current_time: Option<f64>,
    timeline_time: Option<f64>,
}

#[derive(Deserialize, JSTraceable, MallocSizeOf, Serialize)]
/// A transition or animation event.
pub(crate) struct TransitionOrAnimationEvent {
    /// The pipeline id of the layout task that sent this message.
    #[no_trace]
    pub(crate) pipeline_id: PipelineId,
    /// The type of transition event this should trigger.
    pub(crate) event_type: TransitionOrAnimationEventType,
    /// The address of the node which owns this transition.
    #[no_trace]
    pub(crate) node: OpaqueNode,
    /// The pseudo element for this transition or animation, if applicable.
    #[no_trace]
    pub(crate) pseudo_element: Option<PseudoElement>,
    /// The name of the property that is transitioning (in the case of a transition)
    /// or the name of the animation (in the case of an animation).
    pub(crate) property_or_animation_name: String,
    /// The elapsed time property to send with this transition event.
    pub(crate) elapsed_time: f64,
}

/// Inserts [opaque_node] into [rooted_nodes], if it isn't already present. This should be
/// called immediately after a restyle, to ensure that these addresses are still valid.
fn root_node_and_mark_as_having_animated(
    rooted_nodes: &mut FxHashMap<NoTrace<OpaqueNode>, Dom<Node>>,
    opaque_node: OpaqueNode,
) {
    #[expect(unsafe_code)]
    rooted_nodes.entry(NoTrace(opaque_node)).or_insert_with(|| {
        // SAFETY: This should be safe as this method is run directly after layout,
        // which should not remove any nodes.
        let address = UntrustedNodeAddress(opaque_node.0 as *const c_void);
        let node = unsafe { DomRoot::from_ref(&*from_untrusted_node_address(address)) };
        node.set_flag(NodeFlags::HAS_EVER_ANIMATED, true);
        node.as_traced()
    });
}
