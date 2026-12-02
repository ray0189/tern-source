/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use cssparser::Parser;
use dom_struct::dom_struct;
use script_bindings::cell::DomRefCell;
use script_bindings::codegen::GenericBindings::AnimationEffectBinding::{
    AnimationEffectMethods, ComputedEffectTiming, EffectTiming, FillMode, OptionalEffectTiming,
    PlaybackDirection,
};
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::error::{Error, Fallible};
use script_bindings::num::Finite;
use script_bindings::reflector::Reflector;
use script_bindings::root::{Dom, DomRoot};
use style::values::computed::TimingFunction as ComputedTimingFunction;
use style::values::generics::easing::BeforeFlag;
use script_bindings::str::DOMString;
use style::parser::Parse;
use style::stylesheets::CssRuleType;
use style::values::generics::easing::TimingKeyword;
use style::values::specified::TimingFunction;
use style_traits::{ParsingMode, ToCss};

use crate::css::css::parser_context_for_document;
use crate::dom::Window;
use crate::dom::bindings::codegen::UnionTypes::UnrestrictedDoubleOrString;
use crate::dom::bindings::root::MutNullableDom;
use crate::dom::types::Animation;

/// <https://drafts.csswg.org/web-animations-1/#animationeffect>
#[dom_struct]
pub(crate) struct AnimationEffect {
    reflector: Reflector,

    /// The window that this `AnimationEffect` was constructed in.
    window: Dom<Window>,

    specified_timing_properties: DomRefCell<SpecifiedTimingProperties>,

    /// Tern patch: <https://drafts.csswg.org/web-animations-1/#animation-effect-associated-animation>
    associated_animation: MutNullableDom<Animation>,
}

/// Tern patch: <https://drafts.csswg.org/web-animations-1/#animation-effect-phases-and-states>
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum EffectPhase {
    Before,
    Active,
    After,
    None,
}

/// Tern patch: the calculated timing of an effect at a local time.
#[derive(Clone, Copy, Debug)]
pub(crate) struct EffectProgress {
    pub(crate) phase: EffectPhase,
    pub(crate) active_time: Option<f64>,
    pub(crate) current_iteration: Option<f64>,
    /// <https://drafts.csswg.org/web-animations-1/#transformed-progress>
    pub(crate) transformed_progress: Option<f64>,
}

#[derive(Clone, JSTraceable, MallocSizeOf)]
struct SpecifiedTimingProperties {
    /// <https://drafts.csswg.org/web-animations-1/#start-delay>
    start_delay: Finite<f64>,

    /// <https://drafts.csswg.org/web-animations-1/#end-delay>
    end_delay: Finite<f64>,

    /// <https://drafts.csswg.org/web-animations-1/#fill-mode>
    fill_mode: FillMode,

    /// <https://drafts.csswg.org/web-animations-1/#iteration-count>
    iteration_count: f64,

    /// <https://drafts.csswg.org/web-animations-1/#iteration-start>
    iteration_start: Finite<f64>,

    /// <https://drafts.csswg.org/web-animations-1/#iteration-duration>
    iteration_duration: IterationDurationOrAuto,

    /// <https://drafts.csswg.org/web-animations-1/#playback-direction>
    playback_direction: PlaybackDirection,

    /// <https://drafts.csswg.org/css-easing-2/#easing-function>
    #[no_trace]
    easing_function: TimingFunction,
}

impl AnimationEffect {
    pub(crate) fn new_inherited(window: &Window) -> Self {
        Self {
            reflector: Reflector::new(),
            window: Dom::from_ref(window),

            // Tern patch: the defaults of the EffectTiming dictionary. They matter when the
            // timing input only sets some members (`element.animate(keyframes, 1000)`).
            specified_timing_properties: DomRefCell::new(SpecifiedTimingProperties {
                start_delay: Default::default(),
                end_delay: Default::default(),
                fill_mode: FillMode::Auto,
                iteration_count: 1.,
                iteration_start: Default::default(),
                iteration_duration: IterationDurationOrAuto::Auto,
                playback_direction: PlaybackDirection::Normal,
                easing_function: TimingFunction::Keyword(TimingKeyword::Linear),
            }),
            associated_animation: Default::default(),
        }
    }

    /// Tern patch: the animation this effect belongs to.
    pub(crate) fn associated_animation(&self) -> Option<DomRoot<Animation>> {
        self.associated_animation.get()
    }

    pub(crate) fn set_associated_animation(&self, animation: Option<&Animation>) {
        self.associated_animation.set(animation);
    }

    /// <https://drafts.csswg.org/web-animations-1/#active-duration>
    pub(crate) fn active_duration(&self) -> f64 {
        let t = self.specified_timing_properties.borrow();
        let duration = t.iteration_duration.computed_value();
        if duration == 0. || t.iteration_count == 0. {
            0.
        } else {
            duration * t.iteration_count
        }
    }

    /// <https://drafts.csswg.org/web-animations-1/#end-time>
    pub(crate) fn end_time(&self) -> f64 {
        let active = self.active_duration();
        let t = self.specified_timing_properties.borrow();
        (*t.start_delay + active + *t.end_delay).max(0.)
    }

    /// Tern patch: the timing calculations of
    /// <https://drafts.csswg.org/web-animations-1/#core-animation-effect-model>, for
    /// `local_time` (the associated animation's current time, in ms). `backwards` is the
    /// animation direction (playback rate < 0).
    pub(crate) fn progress_at(&self, local_time: Option<f64>, backwards: bool) -> EffectProgress {
        let active_duration = self.active_duration();
        let end_time = self.end_time();
        let t = self.specified_timing_properties.borrow();
        let delay = *t.start_delay;
        let duration = t.iteration_duration.computed_value();
        let iterations = t.iteration_count;
        let iteration_start = *t.iteration_start;
        let fill = t.fill_mode;
        let none = EffectProgress {
            phase: EffectPhase::None,
            active_time: None,
            current_iteration: None,
            transformed_progress: None,
        };
        let Some(local_time) = local_time else {
            return none;
        };

        // <https://drafts.csswg.org/web-animations-1/#animation-effect-phases-and-states>
        let before_active_boundary = delay.min(end_time).max(0.);
        let active_after_boundary = (delay + active_duration).min(end_time).max(0.);
        let phase = if local_time < before_active_boundary ||
            (backwards && local_time == before_active_boundary)
        {
            EffectPhase::Before
        } else if local_time > active_after_boundary ||
            (!backwards && local_time == active_after_boundary)
        {
            EffectPhase::After
        } else {
            EffectPhase::Active
        };

        // <https://drafts.csswg.org/web-animations-1/#calculating-the-active-time>
        let fills_backwards = matches!(fill, FillMode::Backwards | FillMode::Both);
        let fills_forwards = matches!(fill, FillMode::Forwards | FillMode::Both);
        let active_time = match phase {
            EffectPhase::Before if fills_backwards => Some((local_time - delay).max(0.)),
            EffectPhase::Active => Some(local_time - delay),
            EffectPhase::After if fills_forwards => {
                Some((local_time - delay).min(active_duration).max(0.))
            },
            _ => None,
        };
        let Some(active_time) = active_time else {
            return EffectProgress { phase, ..none };
        };

        // <https://drafts.csswg.org/web-animations-1/#calculating-the-overall-progress>
        let overall_progress = if duration == 0. {
            if phase == EffectPhase::Before {
                iteration_start
            } else {
                iteration_start + iterations
            }
        } else {
            iteration_start + active_time / duration
        };

        // <https://drafts.csswg.org/web-animations-1/#calculating-the-simple-iteration-progress>
        let mut simple_iteration_progress = if overall_progress.is_infinite() {
            iteration_start % 1.
        } else {
            overall_progress % 1.
        };
        if simple_iteration_progress == 0. &&
            matches!(phase, EffectPhase::Active | EffectPhase::After) &&
            active_time == active_duration &&
            iterations != 0.
        {
            simple_iteration_progress = 1.;
        }

        // <https://drafts.csswg.org/web-animations-1/#calculating-the-current-iteration>
        let current_iteration = if phase == EffectPhase::After && iterations.is_infinite() {
            f64::INFINITY
        } else if simple_iteration_progress == 1. {
            overall_progress.floor() - 1.
        } else {
            overall_progress.floor()
        };

        // <https://drafts.csswg.org/web-animations-1/#calculating-the-directed-progress>
        let forwards = match t.playback_direction {
            PlaybackDirection::Normal => true,
            PlaybackDirection::Reverse => false,
            PlaybackDirection::Alternate | PlaybackDirection::Alternate_reverse => {
                let mut d = current_iteration;
                if t.playback_direction == PlaybackDirection::Alternate_reverse {
                    d += 1.;
                }
                d.is_infinite() || d % 2. == 0.
            },
        };
        let directed_progress = if forwards {
            simple_iteration_progress
        } else {
            1. - simple_iteration_progress
        };

        // <https://drafts.csswg.org/web-animations-1/#calculating-the-transformed-progress>
        let before_flag = if (phase == EffectPhase::Before && forwards) ||
            (phase == EffectPhase::After && !forwards)
        {
            BeforeFlag::Set
        } else {
            BeforeFlag::Unset
        };
        let easing: ComputedTimingFunction = t.easing_function.to_computed_value_without_context();
        let epsilon = if duration > 0. && duration.is_finite() {
            1. / (200. * duration)
        } else {
            1e-7
        };
        let transformed_progress = easing.calculate_output(directed_progress, before_flag, epsilon);

        EffectProgress {
            phase,
            active_time: Some(active_time),
            current_iteration: Some(current_iteration),
            transformed_progress: Some(transformed_progress),
        }
    }

    /// Tern patch: the local time and playback direction from the associated animation.
    fn local_time_and_direction(&self) -> (Option<f64>, bool) {
        match self.associated_animation.get() {
            Some(animation) => (animation.current_time(), animation.playback_rate() < 0.),
            None => (None, false),
        }
    }

    /// Tern patch: <https://drafts.csswg.org/web-animations-1/#in-play>,
    /// <https://drafts.csswg.org/web-animations-1/#current>.
    pub(crate) fn is_current(&self) -> bool {
        let (local, backwards) = self.local_time_and_direction();
        let progress = self.progress_at(local, backwards);
        match progress.phase {
            EffectPhase::Before => !backwards,
            EffectPhase::Active => true,
            EffectPhase::After => backwards,
            EffectPhase::None => false,
        }
    }

    /// Tern patch: <https://drafts.csswg.org/web-animations-1/#in-effect>
    pub(crate) fn is_in_effect(&self) -> bool {
        let (local, backwards) = self.local_time_and_direction();
        self.progress_at(local, backwards).active_time.is_some()
    }

    pub(crate) fn window(&self) -> &Window {
        &self.window
    }

    /// <https://drafts.csswg.org/web-animations-1/#update-the-timing-properties-of-an-animation-effect>
    pub(crate) fn update_the_timing_properties(
        &self,
        input: &OptionalEffectTiming,
    ) -> Fallible<()> {
        // Step 1. If the iterationStart member of input exists and is less than zero,
        // throw a TypeError and abort this procedure.
        if input
            .iterationStart
            .is_some_and(|iteration_start| *iteration_start < 0.0)
        {
            return Err(Error::Type(
                c"Negative values for iterationStart are not allowed".to_owned(),
            ));
        }

        // Step 2. If the iterations member of input exists, and is less than zero or is the value NaN,
        // throw a TypeError and abort this procedure.
        if input
            .iterations
            .is_some_and(|iterations| iterations < 0.0 || iterations.is_nan())
        {
            return Err(Error::Type(
                c"\"iterations\" must be a positive number".to_owned(),
            ));
        }

        // Step 3. If the duration member of input exists, and is less than zero, is the value NaN,
        // or is a string other than the lowercase auto, throw a TypeError and abort this procedure.
        let Ok(duration) = input
            .duration
            .as_ref()
            .map(|duration| match duration {
                UnrestrictedDoubleOrString::UnrestrictedDouble(double) => {
                    if *double < 0.0 || double.is_nan() {
                        Err(())
                    } else {
                        Ok(IterationDurationOrAuto::Duration(*double))
                    }
                },
                UnrestrictedDoubleOrString::String(string) => {
                    if string == "auto" {
                        Ok(IterationDurationOrAuto::Auto)
                    } else {
                        Err(())
                    }
                },
            })
            .transpose()
        else {
            return Err(Error::Type(
                c"\"duration\" must be a positive number".to_owned(),
            ));
        };

        // Step 4. If the easing member of input exists but cannot be parsed using the <easing-function> production [CSS-EASING-1],
        // throw a TypeError and abort this procedure.
        let Ok(easing) = input
            .easing
            .as_ref()
            .map(|easing| {
                let easing = easing.str();
                let mut parser = Parser::new(&easing);

                // None of these values should matter
                let document = self.window.Document();
                let urlextradata = document.url().into_url().into();
                let parser_context = parser_context_for_document(
                    &document,
                    CssRuleType::Style,
                    ParsingMode::DEFAULT,
                    &urlextradata,
                );
                TimingFunction::parse(&parser_context, &mut parser).map_err(|_| ())
            })
            .transpose()
        else {
            return Err(Error::Type(
                c"\"easing\" is not a valid timing function".to_owned(),
            ));
        };

        // Step 5. Assign each member that exists in input to the corresponding timing property of effect as follows:
        // delay → start delay
        let mut specified_timing_properties = self.specified_timing_properties.borrow_mut();
        if let Some(start_delay) = input.delay {
            specified_timing_properties.start_delay = start_delay;
        }

        // endDelay → end delay
        if let Some(end_delay) = input.endDelay {
            specified_timing_properties.end_delay = end_delay;
        }

        // fill → fill mode
        if let Some(fill) = input.fill {
            specified_timing_properties.fill_mode = fill;
        }

        // iterationStart → iteration start
        if let Some(iteration_start) = input.iterationStart {
            specified_timing_properties.iteration_start = iteration_start;
        }

        // iterations → iteration count
        if let Some(iterations) = input.iterations {
            specified_timing_properties.iteration_count = iterations;
        }

        // duration → iteration duration
        if let Some(duration) = duration {
            specified_timing_properties.iteration_duration = duration;
        }

        // direction → playback direction
        if let Some(direction) = input.direction {
            specified_timing_properties.playback_direction = direction;
        }

        // easing → easing function
        if let Some(easing) = easing {
            specified_timing_properties.easing_function = easing;
        }
        Ok(())
    }
}

impl AnimationEffectMethods<crate::DomTypeHolder> for AnimationEffect {
    /// <https://drafts.csswg.org/web-animations-1/#dom-animationeffect-gettiming>
    fn GetTiming(&self) -> EffectTiming {
        // > Returns the specified timing properties for this animation effect.
        let specified_timing_properties = self.specified_timing_properties.borrow();
        EffectTiming {
            delay: specified_timing_properties.start_delay,
            direction: specified_timing_properties.playback_direction,
            duration: specified_timing_properties.iteration_duration.into(),
            easing: specified_timing_properties
                .easing_function
                .to_css_string()
                .into(),
            endDelay: specified_timing_properties.end_delay,
            fill: specified_timing_properties.fill_mode,
            iterationStart: specified_timing_properties.iteration_start,
            iterations: specified_timing_properties.iteration_count,
        }
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animationeffect-getcomputedtiming>
    fn GetComputedTiming(&self) -> ComputedEffectTiming {
        // > Returns the calculated timing properties for this animation effect.
        let computed = {
            let (local, backwards) = self.local_time_and_direction();
            (local, self.progress_at(local, backwards))
        };
        let specified_timing_properties = self.specified_timing_properties.borrow();

        // > while getTiming() can return the string auto, getComputedTiming() must return a number
        // > corresponding to the calculated value of the iteration duration as defined in the description
        // > of the duration member of the EffectTiming interface.
        // > In this level of the specification, that simply means that an auto value is replaced by zero.
        let computed_duration = specified_timing_properties
            .iteration_duration
            .computed_value();

        // > likewise, while getTiming() can return the string auto, getComputedTiming() must return the
        // > specific FillMode used for timing calculations as defined in the description of the fill
        // > member of the EffectTiming interface.
        // > In this level of the specification, that simply means that an auto value is replaced by the none FillMode.
        let computed_fill_mode = if specified_timing_properties.fill_mode == FillMode::Auto {
            FillMode::None
        } else {
            specified_timing_properties.fill_mode
        };

        let iterations = specified_timing_properties.iteration_count;
        let active_duration = if computed_duration == 0. || iterations == 0. {
            0.
        } else {
            computed_duration * iterations
        };
        let end_time = (*specified_timing_properties.start_delay + active_duration +
            *specified_timing_properties.end_delay)
            .max(0.);
        let active_and_end = (active_duration, end_time);

        ComputedEffectTiming {
            parent: EffectTiming {
                delay: specified_timing_properties.start_delay,
                direction: specified_timing_properties.playback_direction,
                duration: UnrestrictedDoubleOrString::UnrestrictedDouble(computed_duration),
                easing: specified_timing_properties
                    .easing_function
                    .to_css_string()
                    .into(),
                endDelay: specified_timing_properties.end_delay,
                fill: computed_fill_mode,
                iterationStart: specified_timing_properties.iteration_start,
                iterations: specified_timing_properties.iteration_count,
            },
            // Tern patch: <https://drafts.csswg.org/web-animations-1/#active-duration>,
            // <https://drafts.csswg.org/web-animations-1/#end-time> and the progress at the
            // associated animation's current time.
            startTime: Some(0.),
            endTime: Some(active_and_end.1),
            activeDuration: Some(active_and_end.0),
            localTime: Some(computed.0.and_then(Finite::new)),
            progress: Some(computed.1.transformed_progress.and_then(Finite::new)),
            currentIteration: Some(computed.1.current_iteration),
        }
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animationeffect-updatetiming>
    fn UpdateTiming(
        &self,
        cx: &mut js::context::JSContext,
        timing: &OptionalEffectTiming,
    ) -> Fallible<()> {
        // > Updates the specified timing properties of this animation effect by performing the procedure
        // > to update the timing properties of an animation effect passing the timing parameter as input.
        self.update_the_timing_properties(timing)?;
        // Tern patch: timing changes can finish or restart the animation and change its value.
        if let Some(animation) = self.associated_animation.get() {
            animation.effect_timing_changed(cx);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, JSTraceable, MallocSizeOf)]
enum IterationDurationOrAuto {
    Duration(f64),
    Auto,
}

impl IterationDurationOrAuto {
    fn computed_value(&self) -> f64 {
        match self {
            IterationDurationOrAuto::Auto => 0.0,
            IterationDurationOrAuto::Duration(double) => *double,
        }
    }
}

impl From<IterationDurationOrAuto> for UnrestrictedDoubleOrString {
    fn from(value: IterationDurationOrAuto) -> Self {
        match value {
            IterationDurationOrAuto::Auto => {
                UnrestrictedDoubleOrString::String(DOMString::from_static("auto"))
            },
            IterationDurationOrAuto::Duration(double) => {
                UnrestrictedDoubleOrString::UnrestrictedDouble(double)
            },
        }
    }
}
