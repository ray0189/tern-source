/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::{JSContext, NoGC};
use js::rust::HandleObject;
use script_bindings::codegen::GenericBindings::DocumentBinding::DocumentMethods;
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::inheritance::Castable;
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::DomRoot;

use crate::dom::animationeffect::AnimationEffect;
use script_bindings::cell::DomRefCell;
use stylo_atoms::Atom;
use style::animation::{AnimationSetKey, AnimationState};

use crate::dom::bindings::codegen::Bindings::AnimationBinding::{
    AnimationMethods, AnimationPlayState,
};
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::{Dom, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::{Promise, RootedPromise, TracedPromise};
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;
use crate::dom::types::{AnimationTimeline, KeyframeEffect};
use crate::dom::window::Window;
use crate::realms::enter_auto_realm;
use crate::runtime::job_queue::MicrotaskRunnable;

/// <https://drafts.csswg.org/web-animations-1/#animation>
#[dom_struct]
pub(crate) struct Animation {
    event_target: EventTarget,

    /// <https://drafts.csswg.org/web-animations-1/#timeline>
    timeline: MutNullableDom<AnimationTimeline>,

    /// <https://drafts.csswg.org/web-animations-1/#animation-associated-effect>
    associated_effect: MutNullableDom<AnimationEffect>,

    /// Tern patch: <https://drafts.csswg.org/web-animations-1/#dom-animation-id>
    id: DomRefCell<DOMString>,

    /// Tern patch: the CSS animation or transition this object reflects, if any.
    #[no_trace]
    #[ignore_malloc_size_of = "small, stylo key type"]
    css: DomRefCell<Option<CssAnimationBinding>>,

    /// Tern patch: set once the reflected CSS animation finished or was canceled.
    settled: Cell<Option<Settled>>,

    /// <https://drafts.csswg.org/web-animations-1/#current-ready-promise>
    ready_promise: DomRefCell<Option<TracedPromise>>,

    /// <https://drafts.csswg.org/web-animations-1/#current-finished-promise>
    finished_promise: DomRefCell<Option<TracedPromise>>,

    // Tern patch: the timing model of script animations, all times in milliseconds.
    /// <https://drafts.csswg.org/web-animations-1/#animation-start-time>
    start_time: Cell<Option<f64>>,
    /// <https://drafts.csswg.org/web-animations-1/#animation-hold-time>
    hold_time: Cell<Option<f64>>,
    /// <https://drafts.csswg.org/web-animations-1/#playback-rate>
    playback_rate: Cell<f64>,
    /// <https://drafts.csswg.org/web-animations-1/#pending-playback-rate>
    pending_playback_rate: Cell<Option<f64>>,
    /// <https://drafts.csswg.org/web-animations-1/#pending-play-task> and
    /// <https://drafts.csswg.org/web-animations-1/#pending-pause-task>
    pending_task: Cell<PendingTask>,
    /// <https://drafts.csswg.org/web-animations-1/#previous-current-time>
    previous_current_time: Cell<Option<f64>>,
    /// Whether a microtask to run the finish notification steps is queued.
    finish_notification_queued: Cell<bool>,
    /// Whether the current finished promise has been resolved (it is replaced when the
    /// animation leaves the finished state).
    finished_promise_resolved: Cell<bool>,
    /// Identifies this animation's entry in stylo's animation set.
    script_id: Cell<u64>,
    /// Where this animation's values currently are in stylo's animation set, if anywhere.
    #[no_trace]
    #[ignore_malloc_size_of = "small, stylo key type"]
    registered_key: DomRefCell<Option<AnimationSetKey>>,
    /// The progress last sent to stylo, and the keyframes generation it was sent with.
    sent_progress: Cell<Option<f64>>,
    sent_keyframes_generation: Cell<Option<u64>>,
}

/// Tern patch: identifies a running CSS animation (by name) or transition (by property) in the
/// document's animation set.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CssAnimationBinding {
    pub(crate) key: AnimationSetKey,
    pub(crate) name: String,
    pub(crate) is_transition: bool,
}

#[derive(Clone, Copy, Debug, JSTraceable, MallocSizeOf, PartialEq)]
pub(crate) enum Settled {
    Finished,
    Canceled,
}

#[derive(Clone, Copy, Debug, JSTraceable, MallocSizeOf, PartialEq)]
enum PendingTask {
    None,
    Play,
    Pause,
}

impl Animation {
    pub(crate) fn new_inherited() -> Self {
        Self {
            event_target: EventTarget::new_inherited(),
            timeline: Default::default(),
            associated_effect: Default::default(),
            id: Default::default(),
            css: Default::default(),
            settled: Cell::new(None),
            ready_promise: Default::default(),
            finished_promise: Default::default(),
            start_time: Cell::new(None),
            hold_time: Cell::new(None),
            playback_rate: Cell::new(1.),
            pending_playback_rate: Cell::new(None),
            pending_task: Cell::new(PendingTask::None),
            previous_current_time: Cell::new(None),
            finish_notification_queued: Cell::new(false),
            finished_promise_resolved: Cell::new(false),
            script_id: Cell::new(0),
            registered_key: Default::default(),
            sent_progress: Cell::new(None),
            sent_keyframes_generation: Cell::new(None),
        }
    }

    fn new_with_proto(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
    ) -> DomRoot<Self> {
        let animation =
            reflect_dom_object_with_proto(cx, Box::new(Self::new_inherited()), global, proto);
        // > The current ready promise is initially a resolved Promise.
        let ready = Promise::new(cx, global);
        ready.resolve_native(cx, &animation);
        *animation.ready_promise.borrow_mut() = Some(ready.to_traced());
        let finished = Promise::new(cx, global);
        *animation.finished_promise.borrow_mut() = Some(finished.to_traced());
        animation
    }

    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<Self> {
        Self::new_with_proto(cx, global, None)
    }

    /// Tern patch: an `Animation` object reflecting a CSS animation or transition.
    pub(crate) fn new_for_css(
        cx: &mut JSContext,
        window: &Window,
        binding: CssAnimationBinding,
        effect: &AnimationEffect,
    ) -> DomRoot<Self> {
        let animation = Animation::new(cx, window.upcast());
        let document = window.document_unrooted(cx.no_gc());
        let timeline = document.Timeline();
        animation.set_the_timeline(Some(timeline.upcast()));
        *animation.css.borrow_mut() = Some(binding);
        animation.set_the_associated_effect(cx.no_gc(), Some(effect));
        animation
    }

    pub(crate) fn css_binding(&self) -> Option<CssAnimationBinding> {
        self.css.borrow().clone()
    }

    fn is_css(&self) -> bool {
        self.css.borrow().is_some()
    }

    fn window(&self) -> DomRoot<Window> {
        DomRoot::from_ref(self.global().as_window())
    }

    fn ready(&self, cx: &JSContext) -> RootedPromise {
        self.ready_promise
            .borrow()
            .as_ref()
            .expect("created with the animation")
            .root(cx)
    }

    fn finished(&self, cx: &JSContext) -> RootedPromise {
        self.finished_promise
            .borrow()
            .as_ref()
            .expect("created with the animation")
            .root(cx)
    }

    /// Tern patch: the reflected CSS animation finished (`finished == true`) or was canceled.
    /// Resolves or rejects the finished promise and fires `finish` / `cancel`.
    pub(crate) fn settle(&self, cx: &mut JSContext, finished: bool) {
        if self.settled.get().is_some() {
            return;
        }
        self.settled
            .set(Some(if finished { Settled::Finished } else { Settled::Canceled }));
        let promise = self.finished(cx);
        if finished {
            promise.resolve_native(cx, &DomRoot::from_ref(self));
        } else {
            promise.reject_error(cx, Error::Abort(None));
            promise.set_promise_is_handled(cx);
        }
        let timeline_time = self.timeline_time();
        let current_time = if finished { self.current_time() } else { None };
        let event = if finished { "finish" } else { "cancel" };
        let window = self.window();
        let event = crate::dom::animationplaybackevent::AnimationPlaybackEvent::new(
            cx,
            &window,
            Atom::from(event),
            current_time,
            timeline_time,
        );
        event
            .upcast::<crate::dom::event::Event>()
            .fire(cx, self.upcast());
    }

    /// The live state of the reflected CSS animation, if it is still in the animation set.
    fn css_state(&self) -> Option<AnimationState> {
        let binding = self.css.borrow().clone()?;
        let global = self.global();
        let document = global.as_window().Document();
        document.animation_manager().css_state(&binding)
    }

    /// <https://drafts.csswg.org/web-animations-1/#animation-set-the-timeline-of-an-animation>
    fn set_the_timeline(&self, timeline: Option<&AnimationTimeline>) {
        // Only document timelines exist in this engine, so the current time of the animation
        // stays continuous when the timeline changes between them.
        self.timeline.set(timeline);
    }

    /// <https://drafts.csswg.org/web-animations-1/#animation-set-the-associated-effect-of-an-animation>
    fn set_the_associated_effect(&self, no_gc: &NoGC, effect: Option<&AnimationEffect>) {
        if let Some(old) = self.associated_effect.get() {
            if effect.is_some_and(|e| std::ptr::eq(e, &*old)) {
                return;
            }
            old.set_associated_animation(None);
        }
        if let Some(effect) = effect {
            // > If new effect is the associated effect of another animation, previous
            // > animation, run the procedure to set the associated effect of an animation
            // > (this procedure) on previous animation passing null as new effect.
            if let Some(previous) = effect.associated_animation() {
                if !std::ptr::eq(&*previous, self) {
                    previous.unregister_from_style(no_gc);
                    previous.set_the_associated_effect(no_gc, None);
                }
            }
            effect.set_associated_animation(Some(self));
        }
        self.associated_effect.set(effect);
    }

    // ---------------------------------------------------------------------------------------
    // Tern patch: the timing model, <https://drafts.csswg.org/web-animations-1/#animations>.

    /// The current time of the timeline in milliseconds, or `None` without a timeline.
    fn timeline_time(&self) -> Option<f64> {
        self.timeline.get().and_then(|t| t.current_time_ms())
    }

    /// <https://drafts.csswg.org/web-animations-1/#playback-rate>
    pub(crate) fn playback_rate(&self) -> f64 {
        if self.is_css() {
            return 1.;
        }
        self.playback_rate.get()
    }

    /// <https://drafts.csswg.org/web-animations-1/#effective-playback-rate>
    fn effective_playback_rate(&self) -> f64 {
        self.pending_playback_rate
            .get()
            .unwrap_or(self.playback_rate.get())
    }

    /// <https://drafts.csswg.org/web-animations-1/#apply-any-pending-playback-rate>
    fn apply_pending_playback_rate(&self) {
        if let Some(rate) = self.pending_playback_rate.take() {
            self.playback_rate.set(rate);
        }
    }

    /// <https://drafts.csswg.org/web-animations-1/#animation-current-time>
    pub(crate) fn current_time(&self) -> Option<f64> {
        if let Some(binding) = self.css.borrow().as_ref() {
            if self.settled.get() == Some(Settled::Canceled) {
                return None;
            }
            let global = self.global();
            let document = global.as_window().Document();
            return document
                .animation_manager()
                .css_current_time_ms(binding, document.current_animation_timeline_value());
        }
        self.current_time_with_hold(self.hold_time.get())
    }

    fn current_time_with_hold(&self, hold_time: Option<f64>) -> Option<f64> {
        if let Some(hold) = hold_time {
            return Some(hold);
        }
        let timeline_time = self.timeline_time()?;
        let start = self.start_time.get()?;
        Some((timeline_time - start) * self.playback_rate.get())
    }

    /// <https://drafts.csswg.org/web-animations-1/#associated-effect-end>
    fn effect_end(&self) -> f64 {
        self.associated_effect
            .get()
            .map_or(0., |effect| effect.end_time())
    }

    fn has_pending_task(&self) -> bool {
        self.pending_task.get() != PendingTask::None
    }

    /// <https://drafts.csswg.org/web-animations-1/#play-states>
    fn play_state(&self) -> AnimationPlayState {
        let current_time = self.current_time();
        let task = self.pending_task.get();
        if current_time.is_none() && self.start_time.get().is_none() && task == PendingTask::None
        {
            return AnimationPlayState::Idle;
        }
        if task == PendingTask::Pause ||
            (self.start_time.get().is_none() && task != PendingTask::Play)
        {
            return AnimationPlayState::Paused;
        }
        let rate = self.effective_playback_rate();
        if let Some(current_time) = current_time {
            if (rate > 0. && current_time >= self.effect_end()) ||
                (rate < 0. && current_time <= 0.)
            {
                return AnimationPlayState::Finished;
            }
        }
        AnimationPlayState::Running
    }

    /// <https://drafts.csswg.org/web-animations-1/#silently-set-the-current-time>
    fn silently_set_current_time(&self, seek_time: Option<f64>) -> ErrorResult {
        let Some(seek_time) = seek_time else {
            if self.current_time().is_some() {
                return Err(Error::Type(
                    c"The current time of a running animation cannot be set to null".to_owned(),
                ));
            }
            return Ok(());
        };
        let timeline_time = self.timeline_time();
        if self.hold_time.get().is_some() ||
            self.start_time.get().is_none() ||
            timeline_time.is_none() ||
            self.playback_rate.get() == 0.
        {
            self.hold_time.set(Some(seek_time));
        } else {
            self.start_time.set(Some(
                timeline_time.unwrap() - seek_time / self.playback_rate.get(),
            ));
        }
        if timeline_time.is_none() {
            self.start_time.set(None);
        }
        self.previous_current_time.set(None);
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-1/#set-the-current-time>
    fn set_the_current_time(&self, cx: &mut JSContext, seek_time: Option<f64>) -> ErrorResult {
        self.silently_set_current_time(seek_time)?;
        if self.pending_task.get() == PendingTask::Pause {
            self.hold_time.set(seek_time);
            self.apply_pending_playback_rate();
            self.start_time.set(None);
            self.pending_task.set(PendingTask::None);
            let ready = self.ready(cx);
            ready.resolve_native(cx, &DomRoot::from_ref(self));
        }
        self.update_finished_state(cx, true, false);
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-1/#set-the-start-time>
    fn set_the_start_time(&self, cx: &mut JSContext, new_start_time: Option<f64>) {
        let timeline_time = self.timeline_time();
        if timeline_time.is_none() && new_start_time.is_some() {
            self.hold_time.set(None);
        }
        let previous_current_time = self.current_time();
        self.apply_pending_playback_rate();
        self.start_time.set(new_start_time);
        if new_start_time.is_some() {
            if self.playback_rate.get() != 0. {
                self.hold_time.set(None);
            }
        } else {
            self.hold_time.set(previous_current_time);
        }
        if self.has_pending_task() {
            self.pending_task.set(PendingTask::None);
            let ready = self.ready(cx);
            ready.resolve_native(cx, &DomRoot::from_ref(self));
        }
        self.update_finished_state(cx, true, false);
    }

    /// <https://drafts.csswg.org/web-animations-1/#play-an-animation>
    fn play_an_animation(&self, cx: &mut JSContext, auto_rewind: bool) -> ErrorResult {
        let aborted_pause = self.pending_task.get() == PendingTask::Pause;
        let mut has_pending_ready_promise = false;
        let mut seek_time = None;
        let rate = self.effective_playback_rate();
        let current_time = self.current_time();
        let end = self.effect_end();
        if auto_rewind && rate >= 0. && current_time.is_none_or(|t| t < 0. || t >= end) {
            seek_time = Some(0.);
        } else if auto_rewind && rate < 0. && current_time.is_none_or(|t| t <= 0. || t > end) {
            if end == f64::INFINITY {
                return Err(Error::InvalidState(Some(
                    "Cannot play an infinite animation in reverse".to_owned(),
                )));
            }
            seek_time = Some(end);
        }
        if seek_time.is_none() && self.start_time.get().is_none() && current_time.is_none() {
            seek_time = Some(0.);
        }
        if let Some(seek_time) = seek_time {
            // A document timeline is monotonic (not a finite timeline): set the hold time.
            self.hold_time.set(Some(seek_time));
        }
        if self.hold_time.get().is_some() {
            self.start_time.set(None);
        }
        if self.has_pending_task() {
            self.pending_task.set(PendingTask::None);
            has_pending_ready_promise = true;
        }
        if self.hold_time.get().is_none() &&
            seek_time.is_none() &&
            !aborted_pause &&
            self.pending_playback_rate.get().is_none()
        {
            return Ok(());
        }
        if !has_pending_ready_promise {
            let promise = Promise::new(cx, &self.global());
            *self.ready_promise.borrow_mut() = Some(promise.to_traced());
        }
        self.pending_task.set(PendingTask::Play);
        self.update_finished_state(cx, false, false);
        self.register_with_document();
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-1/#pause-an-animation>
    fn pause_an_animation(&self, cx: &mut JSContext) -> ErrorResult {
        if self.pending_task.get() == PendingTask::Pause {
            return Ok(());
        }
        if self.play_state() == AnimationPlayState::Paused {
            return Ok(());
        }
        let mut seek_time = None;
        if self.current_time().is_none() {
            if self.playback_rate.get() >= 0. {
                seek_time = Some(0.);
            } else {
                let end = self.effect_end();
                if end == f64::INFINITY {
                    return Err(Error::InvalidState(Some(
                        "Cannot pause an infinite animation playing in reverse".to_owned(),
                    )));
                }
                seek_time = Some(end);
            }
        }
        if seek_time.is_some() {
            self.hold_time.set(seek_time);
        }
        let mut has_pending_ready_promise = false;
        if self.pending_task.get() == PendingTask::Play {
            self.pending_task.set(PendingTask::None);
            has_pending_ready_promise = true;
        }
        if !has_pending_ready_promise {
            let promise = Promise::new(cx, &self.global());
            *self.ready_promise.borrow_mut() = Some(promise.to_traced());
        }
        self.pending_task.set(PendingTask::Pause);
        self.update_finished_state(cx, false, false);
        self.register_with_document();
        Ok(())
    }

    /// Runs a pending play or pause task once the animation is ready, at `ready_time`
    /// (the timeline time of the animation frame that runs it).
    fn run_pending_task(&self, cx: &mut JSContext, ready_time: f64) {
        match self.pending_task.get() {
            PendingTask::None => return,
            // <https://drafts.csswg.org/web-animations-1/#playing-an-animation-section>
            PendingTask::Play => {
                if let Some(hold) = self.hold_time.get() {
                    self.apply_pending_playback_rate();
                    let rate = self.playback_rate.get();
                    let new_start = if rate == 0. {
                        ready_time
                    } else {
                        ready_time - hold / rate
                    };
                    self.start_time.set(Some(new_start));
                    if rate != 0. {
                        self.hold_time.set(None);
                    }
                } else if let (Some(start), Some(_)) =
                    (self.start_time.get(), self.pending_playback_rate.get())
                {
                    let current_time_to_match = (ready_time - start) * self.playback_rate.get();
                    self.apply_pending_playback_rate();
                    let rate = self.playback_rate.get();
                    if rate == 0. {
                        self.hold_time.set(Some(current_time_to_match));
                        self.start_time.set(Some(ready_time));
                    } else {
                        self.start_time
                            .set(Some(ready_time - current_time_to_match / rate));
                    }
                }
            },
            // <https://drafts.csswg.org/web-animations-1/#pausing-an-animation-section>
            PendingTask::Pause => {
                if let (Some(start), None) = (self.start_time.get(), self.hold_time.get()) {
                    self.hold_time
                        .set(Some((ready_time - start) * self.playback_rate.get()));
                }
                self.apply_pending_playback_rate();
                self.start_time.set(None);
            },
        }
        self.pending_task.set(PendingTask::None);
        let ready = self.ready(cx);
        ready.resolve_native(cx, &DomRoot::from_ref(self));
        self.update_finished_state(cx, false, false);
    }

    /// <https://drafts.csswg.org/web-animations-1/#update-an-animations-finished-state>
    fn update_finished_state(&self, cx: &mut JSContext, did_seek: bool, synchronously_notify: bool) {
        let unconstrained_current_time = if did_seek {
            self.current_time()
        } else {
            self.current_time_with_hold(None)
        };
        if let (Some(unconstrained), Some(_), false) = (
            unconstrained_current_time,
            self.start_time.get(),
            self.has_pending_task(),
        ) {
            let rate = self.effective_playback_rate();
            let end = self.effect_end();
            if rate > 0. && unconstrained >= end {
                if did_seek {
                    self.hold_time.set(Some(unconstrained));
                } else {
                    let previous = self.previous_current_time.get();
                    self.hold_time
                        .set(Some(previous.map_or(end, |p| p.max(end))));
                }
            } else if rate < 0. && unconstrained <= 0. {
                if did_seek {
                    self.hold_time.set(Some(unconstrained));
                } else {
                    let previous = self.previous_current_time.get();
                    self.hold_time.set(Some(previous.map_or(0., |p| p.min(0.))));
                }
            } else if rate != 0. {
                if let Some(timeline_time) = self.timeline_time() {
                    if did_seek {
                        if let Some(hold) = self.hold_time.get() {
                            self.start_time
                                .set(Some(timeline_time - hold / self.playback_rate.get()));
                        }
                    }
                    self.hold_time.set(None);
                }
            }
        }
        self.previous_current_time.set(self.current_time());

        let current_finished_state = self.play_state() == AnimationPlayState::Finished;
        if current_finished_state && !self.finished_promise_resolved.get() {
            if synchronously_notify {
                self.finish_notification_queued.set(false);
                self.finish_notification_steps(cx);
            } else if !self.finish_notification_queued.get() {
                self.finish_notification_queued.set(true);
                let global = self.global();
                global.enqueue_microtask(
                    cx,
                    Box::new(FinishNotificationMicrotask {
                        animation: Dom::from_ref(self),
                    }),
                );
            }
        }
        if !current_finished_state && self.finished_promise_resolved.get() {
            let promise = Promise::new(cx, &self.global());
            *self.finished_promise.borrow_mut() = Some(promise.to_traced());
            self.finished_promise_resolved.set(false);
        }
        self.sync_with_style(cx.no_gc());
    }

    /// <https://drafts.csswg.org/web-animations-1/#finish-notification-steps>
    fn finish_notification_steps(&self, cx: &mut JSContext) {
        self.finish_notification_queued.set(false);
        if self.play_state() != AnimationPlayState::Finished {
            return;
        }
        let finished = self.finished(cx);
        finished.resolve_native(cx, &DomRoot::from_ref(self));
        self.finished_promise_resolved.set(true);
        let window = self.window();
        window.Document().animation_manager().queue_playback_event(
            &window,
            self,
            Atom::from("finish"),
            self.current_time(),
            self.timeline_time(),
        );
    }

    /// <https://drafts.csswg.org/web-animations-1/#reset-an-animations-pending-tasks>
    fn reset_pending_tasks(&self, cx: &mut JSContext) {
        if !self.has_pending_task() {
            return;
        }
        self.pending_task.set(PendingTask::None);
        self.apply_pending_playback_rate();
        let ready = self.ready(cx);
        ready.reject_error(cx, Error::Abort(None));
        ready.set_promise_is_handled(cx);
        let promise = Promise::new(cx, &self.global());
        promise.resolve_native(cx, &DomRoot::from_ref(self));
        *self.ready_promise.borrow_mut() = Some(promise.to_traced());
    }

    /// <https://drafts.csswg.org/web-animations-1/#cancel-an-animation>
    fn cancel_an_animation(&self, cx: &mut JSContext) {
        if self.play_state() != AnimationPlayState::Idle {
            self.reset_pending_tasks(cx);
            if !self.finished_promise_resolved.get() {
                let finished = self.finished(cx);
                finished.reject_error(cx, Error::Abort(None));
                finished.set_promise_is_handled(cx);
            }
            let promise = Promise::new(cx, &self.global());
            *self.finished_promise.borrow_mut() = Some(promise.to_traced());
            self.finished_promise_resolved.set(false);
            let window = self.window();
            window.Document().animation_manager().queue_playback_event(
                &window,
                self,
                Atom::from("cancel"),
                None,
                self.timeline_time(),
            );
        }
        self.hold_time.set(None);
        self.start_time.set(None);
        self.sync_with_style(cx.no_gc());
    }

    /// <https://drafts.csswg.org/web-animations-1/#finish-an-animation>
    fn finish_an_animation(&self, cx: &mut JSContext) -> ErrorResult {
        let rate = self.effective_playback_rate();
        let end = self.effect_end();
        if rate == 0. || (rate > 0. && end == f64::INFINITY) {
            return Err(Error::InvalidState(Some(
                "Cannot finish an animation with a zero playback rate or infinite end".to_owned(),
            )));
        }
        self.apply_pending_playback_rate();
        let rate = self.playback_rate.get();
        let limit = if rate > 0. { end } else { 0. };
        self.silently_set_current_time(Some(limit))?;
        if self.start_time.get().is_none() {
            if let Some(timeline_time) = self.timeline_time() {
                self.start_time.set(Some(timeline_time - limit / rate));
            }
        }
        let task = self.pending_task.get();
        if task != PendingTask::None && self.start_time.get().is_some() {
            if task == PendingTask::Pause {
                self.hold_time.set(None);
            }
            self.pending_task.set(PendingTask::None);
            let ready = self.ready(cx);
            ready.resolve_native(cx, &DomRoot::from_ref(self));
        }
        self.update_finished_state(cx, true, true);
        self.register_with_document();
        Ok(())
    }

    /// Called every animation frame by the document's `AnimationManager` for script
    /// animations: runs pending tasks and updates the finished state. Returns whether the
    /// animation still needs the manager (it is not idle).
    pub(crate) fn tick(&self, cx: &mut JSContext) -> bool {
        if let Some(ready_time) = self.timeline_time() {
            self.run_pending_task(cx, ready_time);
        }
        self.update_finished_state(cx, false, false);
        self.play_state() != AnimationPlayState::Idle
    }

    /// Whether this animation needs animation frames (it is pending or running).
    pub(crate) fn needs_ticks(&self) -> bool {
        self.has_pending_task() ||
            (self.play_state() == AnimationPlayState::Running &&
                self.associated_effect.get().is_some())
    }

    /// <https://drafts.csswg.org/web-animations-1/#relevant-animation>
    pub(crate) fn is_relevant(&self) -> bool {
        if self.play_state() == AnimationPlayState::Idle {
            return false;
        }
        self.associated_effect
            .get()
            .is_some_and(|effect| effect.is_current() || effect.is_in_effect())
    }

    /// The target element of the associated keyframe effect, if any.
    pub(crate) fn target(&self) -> Option<DomRoot<crate::dom::element::Element>> {
        use crate::dom::bindings::codegen::Bindings::KeyframeEffectBinding::KeyframeEffectMethods;
        self.associated_effect
            .get()?
            .downcast::<KeyframeEffect>()?
            .GetTarget()
    }

    /// The target pseudo-element of the associated keyframe effect, if any.
    pub(crate) fn target_pseudo_element(&self) -> Option<style::selector_parser::PseudoElement> {
        self.associated_effect
            .get()?
            .downcast::<KeyframeEffect>()?
            .target_pseudo_element()
    }

    fn register_with_document(&self) {
        if self.is_css() {
            return;
        }
        let window = self.window();
        let document = window.Document();
        let manager = document.animation_manager();
        if self.script_id.get() == 0 {
            self.script_id.set(manager.next_script_animation_id());
        }
        manager.register_script_animation(&window, self);
        manager.ensure_animation_frames(&window);
    }

    /// Tern patch: the effect's timing, keyframes or target changed.
    pub(crate) fn effect_timing_changed(&self, cx: &mut JSContext) {
        if self.is_css() {
            return;
        }
        self.update_finished_state(cx, false, false);
    }

    /// Sends this animation's current value (or its absence) to stylo's animation set and
    /// marks the target for restyle when it changed.
    pub(crate) fn sync_with_style(&self, no_gc: &NoGC) {
        if self.is_css() {
            return;
        }
        let effect = self
            .associated_effect
            .get()
            .and_then(|e| DomRoot::downcast::<KeyframeEffect>(e));
        let target = self.target();
        let (Some(effect), Some(target)) = (effect, target) else {
            return self.unregister_from_style(no_gc);
        };
        if self.play_state() == AnimationPlayState::Idle {
            return self.unregister_from_style(no_gc);
        }
        let progress = effect
            .upcast::<AnimationEffect>()
            .progress_at(self.current_time(), self.playback_rate.get() < 0.)
            .transformed_progress;
        if progress.is_none() || !effect.has_animated_properties() {
            return self.unregister_from_style(no_gc);
        }
        let window = self.window();
        let document = window.Document();
        let manager = document.animation_manager();
        if self.script_id.get() == 0 {
            self.script_id.set(manager.next_script_animation_id());
        }
        // Keep this animation alive while its values are in effect.
        manager.register_script_animation(&window, self);
        let generation = effect.keyframes_generation();
        let keyframes_changed = self.sent_keyframes_generation.get() != Some(generation);
        let old_key = self.registered_key.borrow().clone();
        let new_key = manager.set_script_animation_value(
            no_gc,
            self.script_id.get(),
            old_key,
            &target,
            effect.target_pseudo_element(),
            progress,
            &effect,
            keyframes_changed,
            progress != self.sent_progress.get(),
        );
        *self.registered_key.borrow_mut() = Some(new_key);
        self.sent_progress.set(progress);
        self.sent_keyframes_generation.set(Some(generation));
    }

    /// Whether this animation currently has values in stylo's animation set.
    pub(crate) fn has_style_value(&self) -> bool {
        self.registered_key.borrow().is_some()
    }

    /// Removes this animation's values from stylo's animation set.
    pub(crate) fn unregister_from_style(&self, no_gc: &NoGC) {
        let Some(key) = self.registered_key.borrow_mut().take() else {
            return;
        };
        let window = self.window();
        window
            .Document()
            .animation_manager()
            .remove_script_animation_value(no_gc, self.script_id.get(), &key);
        self.sent_progress.set(None);
        self.sent_keyframes_generation.set(None);
    }

    pub(crate) fn finish_notification_pending(&self) -> bool {
        self.finish_notification_queued.get()
    }

    fn css_unsupported(&self, what: &str) -> Error {
        Error::NotSupported(Some(format!(
            "{what} is not supported for CSS animations and transitions in this browser"
        )))
    }
}

/// Tern patch: runs <https://drafts.csswg.org/web-animations-1/#finish-notification-steps>.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct FinishNotificationMicrotask {
    animation: Dom<Animation>,
}

impl MicrotaskRunnable for FinishNotificationMicrotask {
    fn handler(&self, cx: &mut JSContext) {
        let mut realm = enter_auto_realm(cx, &*self.animation);
        let cx = &mut realm;
        if self.animation.finish_notification_queued.get() {
            self.animation.finish_notification_steps(cx);
        }
    }
}

impl AnimationMethods<crate::DomTypeHolder> for Animation {
    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-animation>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        effect: Option<&AnimationEffect>,
        timeline: Option<Option<&AnimationTimeline>>,
    ) -> DomRoot<Self> {
        // Step 1. Let animation be a new Animation object.
        let animation = Animation::new_with_proto(cx, window.upcast(), proto);

        // Step 2. Run the procedure to set the timeline of an animation on animation passing timeline
        // as the new timeline; or, if the timeline argument is missing, passing the default document
        // timeline of the Document associated with the Window that is the current global object.
        match timeline {
            Some(timeline) => animation.set_the_timeline(timeline),
            None => {
                let document = window.document_unrooted(cx.no_gc());
                let timeline = document.Timeline();
                animation.set_the_timeline(Some(timeline.upcast()));
            },
        }

        // Step 3. Run the procedure to set the associated effect of an animation on animation passing
        // source as the new effect.
        animation.set_the_associated_effect(cx.no_gc(), effect);

        animation
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-id>
    fn Id(&self) -> DOMString {
        self.id.borrow().clone()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-id>
    fn SetId(&self, _cx: &mut JSContext, id: DOMString) {
        *self.id.borrow_mut() = id;
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-starttime>
    fn GetStartTime(&self) -> Option<Finite<f64>> {
        if let Some(binding) = self.css.borrow().as_ref() {
            if self.settled.get() == Some(Settled::Canceled) {
                return None;
            }
            let global = self.global();
            let document = global.as_window().Document();
            return document
                .animation_manager()
                .css_start_time_ms(binding)
                .and_then(Finite::new);
        }
        self.start_time.get().and_then(Finite::new)
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-starttime>
    fn SetStartTime(&self, cx: &mut JSContext, start_time: Option<Finite<f64>>) {
        if self.is_css() {
            // The setter does not throw; CSS animation start times cannot be changed here.
            return;
        }
        self.set_the_start_time(cx, start_time.map(|t| *t));
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-currenttime>
    fn GetCurrentTime(&self) -> Option<Finite<f64>> {
        self.current_time().and_then(Finite::new)
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-currenttime>
    fn SetCurrentTime(&self, cx: &mut JSContext, current_time: Option<Finite<f64>>) -> ErrorResult {
        if self.is_css() {
            return Err(self.css_unsupported("Seeking"));
        }
        self.set_the_current_time(cx, current_time.map(|t| *t))
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-playbackrate>
    fn PlaybackRate(&self) -> Finite<f64> {
        Finite::wrap(self.playback_rate())
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-playbackrate>
    fn SetPlaybackRate(&self, cx: &mut JSContext, rate: Finite<f64>) {
        if self.is_css() {
            return;
        }
        // > 1. Clear any pending playback rate on animation.
        self.pending_playback_rate.set(None);
        // > 2. Let previous time be the value of the current time of animation before
        // > changing the playback rate.
        let previous_time = self.current_time();
        // > 3. Let previous playback rate be the current effective playback rate.
        let previous_rate = self.effective_playback_rate();
        // > 4. Set the playback rate to new playback rate.
        self.playback_rate.set(*rate);
        // > 5. If previous time is resolved, set the current time of animation to previous time.
        if previous_time.is_some() {
            let _ = self.set_the_current_time(cx, previous_time);
        } else if previous_rate != *rate {
            self.update_finished_state(cx, false, false);
        }
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-playstate>
    fn PlayState(&self) -> AnimationPlayState {
        if !self.is_css() {
            return self.play_state();
        }
        match self.settled.get() {
            Some(Settled::Finished) => return AnimationPlayState::Finished,
            Some(Settled::Canceled) => return AnimationPlayState::Idle,
            None => {},
        }
        match self.css_state() {
            Some(AnimationState::Pending | AnimationState::Running) => AnimationPlayState::Running,
            Some(AnimationState::Paused(_)) => AnimationPlayState::Paused,
            Some(AnimationState::Finished) => AnimationPlayState::Finished,
            Some(AnimationState::Canceled) | None => AnimationPlayState::Idle,
        }
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-pending>
    fn Pending(&self) -> bool {
        // <https://drafts.csswg.org/web-animations-1/#pending-play-task>: script animations
        // wait for the next animation frame; CSS animations and transitions have no pending
        // phase in this engine.
        self.has_pending_task()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-ready>
    fn Ready(&self, cx: &mut JSContext) -> RootedPromise {
        self.ready(cx)
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-finished>
    fn Finished(&self, cx: &mut JSContext) -> RootedPromise {
        self.finished(cx)
    }

    // <https://drafts.csswg.org/web-animations-1/#dom-animation-onfinish>
    event_handler!(finish, GetOnfinish, SetOnfinish);

    // <https://drafts.csswg.org/web-animations-1/#dom-animation-oncancel>
    event_handler!(cancel, GetOncancel, SetOncancel);

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-effect>
    fn GetEffect(&self) -> Option<DomRoot<AnimationEffect>> {
        self.associated_effect.get()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-effect>
    fn SetEffect(&self, cx: &mut JSContext, effect: Option<&AnimationEffect>) {
        // > Setting this attribute updates the object’s associated effect using
        // > the procedure to set the associated effect of an animation.
        if self.is_css() {
            return;
        }
        self.unregister_from_style(cx.no_gc());
        self.set_the_associated_effect(cx.no_gc(), effect);
        self.update_finished_state(cx, false, false);
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-animation-effect-timeline-timeline>
    fn GetTimeline(&self) -> Option<DomRoot<AnimationTimeline>> {
        self.timeline.get()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-animation-effect-timeline-timeline>
    fn SetTimeline(&self, cx: &mut JSContext, timeline: Option<&AnimationTimeline>) {
        // > Setting this attribute updates the object’s timeline using the procedure
        // > to set the timeline of an animation.
        if self.is_css() {
            return;
        }
        self.set_the_timeline(timeline);
        self.update_finished_state(cx, false, false);
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-cancel>
    fn Cancel(&self, cx: &mut JSContext) {
        if let Some(binding) = self.css_binding() {
            if self.settled.get().is_some() {
                return;
            }
            let window = self.window();
            let document = window.Document();
            document.animation_manager().cancel_css_animation(cx.no_gc(), &binding);
            self.settle(cx, false);
            return;
        }
        self.cancel_an_animation(cx);
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-finish>
    fn Finish(&self, cx: &mut JSContext) -> ErrorResult {
        if self.is_css() {
            return Err(self.css_unsupported("finish()"));
        }
        self.finish_an_animation(cx)
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-play>
    fn Play(&self, cx: &mut JSContext) -> ErrorResult {
        if let Some(binding) = self.css_binding() {
            return self.css_set_paused(cx, &binding, false);
        }
        self.play_an_animation(cx, true)
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-pause>
    fn Pause(&self, cx: &mut JSContext) -> ErrorResult {
        if let Some(binding) = self.css_binding() {
            return self.css_set_paused(cx, &binding, true);
        }
        self.pause_an_animation(cx)
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-updateplaybackrate>
    fn UpdatePlaybackRate(&self, cx: &mut JSContext, rate: Finite<f64>) -> ErrorResult {
        if self.is_css() {
            return Err(self.css_unsupported("updatePlaybackRate()"));
        }
        let previous_play_state = self.play_state();
        self.pending_playback_rate.set(Some(*rate));
        if self.has_pending_task() {
            return Ok(());
        }
        match previous_play_state {
            AnimationPlayState::Idle | AnimationPlayState::Paused => {
                self.apply_pending_playback_rate();
                self.sync_with_style(cx.no_gc());
            },
            AnimationPlayState::Finished => {
                let timeline_time = self.timeline_time();
                let unconstrained = self.current_time_with_hold(None);
                if let Some(timeline_time) = timeline_time {
                    if *rate == 0. {
                        self.start_time.set(Some(timeline_time));
                    } else if let Some(unconstrained) = unconstrained {
                        self.start_time.set(Some(timeline_time - unconstrained / *rate));
                    }
                } else {
                    self.start_time.set(None);
                }
                self.apply_pending_playback_rate();
                self.update_finished_state(cx, false, false);
            },
            AnimationPlayState::Running => self.play_an_animation(cx, false)?,
        }
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-reverse>
    fn Reverse(&self, cx: &mut JSContext) -> ErrorResult {
        if self.is_css() {
            return Err(self.css_unsupported("reverse()"));
        }
        if self.timeline_time().is_none() {
            return Err(Error::InvalidState(Some(
                "Cannot reverse an animation without an active timeline".to_owned(),
            )));
        }
        let original_pending_playback_rate = self.pending_playback_rate.get();
        self.pending_playback_rate
            .set(Some(-self.effective_playback_rate()));
        if let Err(error) = self.play_an_animation(cx, true) {
            self.pending_playback_rate
                .set(original_pending_playback_rate);
            return Err(error);
        }
        Ok(())
    }
}

impl Animation {
    /// Tern patch: `pause()` / `play()` on a CSS animation (transitions cannot be paused).
    fn css_set_paused(
        &self,
        cx: &mut JSContext,
        binding: &CssAnimationBinding,
        paused: bool,
    ) -> Fallible<()> {
        if binding.is_transition {
            return Err(self.css_unsupported(if paused { "pause()" } else { "play()" }));
        }
        if self.settled.get().is_some() {
            if paused {
                return Ok(());
            }
            return Err(self.css_unsupported("Restarting a finished or canceled animation"));
        }
        let window = self.window();
        let document = window.Document();
        document.animation_manager().set_css_animation_paused(
            cx.no_gc(),
            &window,
            binding,
            paused,
            document.current_animation_timeline_value(),
        );
        Ok(())
    }
}
