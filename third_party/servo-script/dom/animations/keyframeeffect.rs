/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::ffi::CString;
use std::ops::ControlFlow;
use std::ptr::NonNull;
use std::sync::LazyLock;

use cssparser::Parser;
use dom_struct::dom_struct;
use js::context::JSContext;
use js::conversions::{
    ConversionResult, FromJSValConvertible, ToJSValConvertible, jsstr_to_string,
};
use js::gc::{HandleValue, RootedVec};
use js::jsapi::{Heap, JS_GetPropertyById, JSITER_OWNONLY, JSObject};
use js::jsval::{ObjectValue, UndefinedValue};
use js::rust::{
    ForOfIterationFailure, HandleObject, IdVector, IntoHandle, IntoMutableHandle, for_of,
};
use rustc_hash::FxHashMap;
use script_bindings::cell::DomRefCell;
use script_bindings::codegen::GenericBindings::KeyframeEffectBinding::{
    BaseKeyframe, CompositeOperation, CompositeOperationOrAuto,
};
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::codegen::GenericUnionTypes::UnrestrictedDoubleOrKeyframeEffectOptions;
use script_bindings::conversions::StringificationBehavior;
use script_bindings::error::{Error, Fallible};
use script_bindings::inheritance::Castable;
use script_bindings::js::{
    GetPropertyKeys, JS_DefineProperty, JS_IdToValue, JS_NewObject, PropertyFlags,
};
use script_bindings::num::Finite;
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::DomRoot;
use script_bindings::str::DOMString;
use style::parser::ParserContext;
use style::properties::generated::PropertyDeclaration;
use style::properties::{
    Importance, LonghandId, NonCustomPropertyId, PropertyDeclarationBlock, PropertyId,
    SourcePropertyDeclaration,
};
use style::properties::longhands::animation_composition::computed_value::single_value::T as StyloComposition;
use style::servo_arc::Arc;
use style::stylesheets::CssRuleType;
use style::stylesheets::keyframes_rule::{
    Keyframe as StyloKeyframe, KeyframePercentage, KeyframeSelectors, KeyframesAnimation,
};
use style_traits::{CssWriter, ParsingMode, ToCss};

use crate::css::css::parser_context_for_document;
use crate::dom::Document;
use crate::dom::animationeffect::AnimationEffect;
use crate::dom::bindings::codegen::Bindings::AnimationEffectBinding::OptionalEffectTiming;
use crate::dom::bindings::codegen::Bindings::KeyframeEffectBinding::{
    BaseComputedKeyframe, KeyframeEffectMethods,
};
use crate::dom::bindings::codegen::UnionTypes::UnrestrictedDoubleOrString;
use crate::dom::bindings::root::MutNullableDom;
use crate::dom::element::Element;
use crate::dom::window::Window;

/// <https://drafts.csswg.org/web-animations-1/#keyframeeffect>
#[dom_struct]
pub(crate) struct KeyframeEffect {
    animationeffect: AnimationEffect,

    /// <https://drafts.csswg.org/web-animations-1/#effect-target-target-element>
    // FIXME: Store a target pseudo-selector
    // to fully match the concept of the effect target
    //
    // https://drafts.csswg.org/web-animations-1/#effect-target-target-pseudo-selector
    // https://drafts.csswg.org/web-animations-1/#keyframe-effect-effect-target.
    target_element: MutNullableDom<Element>,

    /// Tern patch: <https://drafts.csswg.org/web-animations-1/#effect-target-target-pseudo-selector>
    /// (set for CSS animations on pseudo-elements).
    pseudo_element: DomRefCell<Option<DOMString>>,

    /// <https://drafts.csswg.org/web-animations-1/#keyframe>
    keyframes: DomRefCell<Vec<Keyframe>>,

    /// Tern patch: <https://drafts.csswg.org/web-animations-1/#effect-composite-operation>
    composite: Cell<CompositeOperation>,

    /// Tern patch: incremented whenever the keyframes or the composite operation change.
    keyframes_generation: Cell<u64>,

    /// Tern patch: the keyframes converted for stylo, built on demand.
    #[no_trace]
    #[ignore_malloc_size_of = "Arc"]
    stylo_keyframes: DomRefCell<Option<Arc<KeyframesAnimation>>>,
}

impl KeyframeEffect {
    pub(crate) fn new_inherited(window: &Window) -> Self {
        Self {
            animationeffect: AnimationEffect::new_inherited(window),
            target_element: Default::default(),
            pseudo_element: Default::default(),
            keyframes: Default::default(),
            composite: Cell::new(CompositeOperation::Replace),
            keyframes_generation: Cell::new(0),
            stylo_keyframes: Default::default(),
        }
    }

    /// Tern patch: a counter that changes whenever the keyframes or composite operation change.
    pub(crate) fn keyframes_generation(&self) -> u64 {
        self.keyframes_generation.get()
    }

    fn keyframes_changed(&self, cx: &mut JSContext) {
        self.keyframes_generation
            .set(self.keyframes_generation.get() + 1);
        *self.stylo_keyframes.borrow_mut() = None;
        if let Some(animation) = self.upcast::<AnimationEffect>().associated_animation() {
            animation.effect_timing_changed(cx);
        }
    }

    /// Tern patch: the effect's composite operation in stylo terms.
    pub(crate) fn stylo_composition(&self) -> StyloComposition {
        match self.composite.get() {
            CompositeOperation::Replace => StyloComposition::Replace,
            CompositeOperation::Add => StyloComposition::Add,
            CompositeOperation::Accumulate => StyloComposition::Accumulate,
        }
    }

    /// Tern patch: the keyframes as a stylo `KeyframesAnimation` (what a `@keyframes` rule
    /// becomes), resolved and interpolated by stylo at the target's restyle. Keyframe easing
    /// and composite become `animation-timing-function` / `animation-composition`
    /// declarations, exactly like in a CSS keyframe.
    pub(crate) fn stylo_keyframes(&self) -> Arc<KeyframesAnimation> {
        if let Some(cached) = self.stylo_keyframes.borrow().as_ref() {
            return cached.clone();
        }
        let window = self.upcast::<AnimationEffect>().window();
        let document = window.Document();
        let lock = &document.shared_style_locks().author;
        let keyframes = self.keyframes.borrow();
        let offsets = computed_keyframe_offsets(&keyframes);
        let urlextradata = document.url().into_url().into();
        let mut parser_context = parser_context_for_document(
            &document,
            CssRuleType::Style,
            ParsingMode::DEFAULT,
            &urlextradata,
        );
        let mut stylo_keyframes = Vec::with_capacity(keyframes.len());
        for (keyframe, offset) in keyframes.iter().zip(offsets) {
            let mut block = PropertyDeclarationBlock::new();
            for pair in &keyframe.declarations {
                for declaration in pair.block.declarations() {
                    block.push(declaration.clone(), Importance::Normal);
                }
            }
            let easing = keyframe.easing_function.str();
            if &*easing != "linear" {
                if let Some(timing) = parse_single_property_declaration(
                    LonghandId::AnimationTimingFunction.into(),
                    &easing,
                    &mut parser_context,
                ) {
                    for declaration in timing.block.declarations() {
                        block.push(declaration.clone(), Importance::Normal);
                    }
                }
            }
            let composite = match keyframe.composite {
                CompositeOperationOrAuto::Auto => None,
                CompositeOperationOrAuto::Replace => Some("replace"),
                CompositeOperationOrAuto::Add => Some("add"),
                CompositeOperationOrAuto::Accumulate => Some("accumulate"),
            };
            if let Some(composite) = composite {
                if let Some(composition) = parse_single_property_declaration(
                    LonghandId::AnimationComposition.into(),
                    composite,
                    &mut parser_context,
                ) {
                    for declaration in composition.block.declarations() {
                        block.push(declaration.clone(), Importance::Normal);
                    }
                }
            }
            let offset = offset.clamp(0., 1.) as f32;
            stylo_keyframes.push(Arc::new(lock.wrap(StyloKeyframe {
                selector: KeyframeSelectors::new_for_unit_testing(vec![KeyframePercentage::new(
                    offset,
                )]),
                block: Arc::new(lock.wrap(block)),
                source_location: cssparser::SourceLocation { line: 0, column: 0 },
            })));
        }
        let guard = lock.read();
        let animation = Arc::new(KeyframesAnimation::from_keyframes(
            &stylo_keyframes,
            None,
            &guard,
        ));
        *self.stylo_keyframes.borrow_mut() = Some(animation.clone());
        animation
    }

    /// Tern patch: whether this effect animates any property.
    pub(crate) fn has_animated_properties(&self) -> bool {
        self.keyframes
            .borrow()
            .iter()
            .any(|k| !k.declarations.is_empty())
    }

    /// Tern patch: the effect of a CSS animation or transition.
    pub(crate) fn new_for_css(
        cx: &mut JSContext,
        window: &Window,
        target: Option<&Element>,
        pseudo_element: Option<DOMString>,
        timing: &crate::dom::bindings::codegen::Bindings::AnimationEffectBinding::OptionalEffectTiming,
    ) -> DomRoot<Self> {
        let effect = KeyframeEffect::new(cx, window);
        effect.target_element.set(target);
        *effect.pseudo_element.borrow_mut() = pseudo_element;
        let _ = effect.upcast::<AnimationEffect>().update_the_timing_properties(timing);
        effect
    }

    fn new_with_proto(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
    ) -> DomRoot<Self> {
        reflect_dom_object_with_proto(cx, Box::new(Self::new_inherited(window)), window, proto)
    }

    pub(crate) fn new(cx: &mut JSContext, window: &Window) -> DomRoot<Self> {
        Self::new_with_proto(cx, window, None)
    }
}

impl KeyframeEffectMethods<crate::DomTypeHolder> for KeyframeEffect {
    /// <https://drafts.csswg.org/web-animations-1/#dom-keyframeeffect-target>
    fn GetTarget(&self) -> Option<DomRoot<Element>> {
        self.target_element.get()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-keyframeeffect-target>
    fn SetTarget(&self, cx: &mut JSContext, target: Option<&Element>) {
        self.target_element.set(target);
        // Tern patch: move the animation's values to the new target.
        if let Some(animation) = self.upcast::<AnimationEffect>().associated_animation() {
            animation.effect_timing_changed(cx);
        }
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-keyframeeffect-pseudoelement>
    fn GetPseudoElement(&self) -> Option<DOMString> {
        self.pseudo_element.borrow().clone()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-keyframeeffect-pseudoelement>
    fn SetPseudoElement(&self, cx: &mut JSContext, pseudo: Option<DOMString>) -> Fallible<()> {
        let parsed = parse_target_pseudo_element(pseudo.as_ref())?;
        *self.pseudo_element.borrow_mut() = parsed.map(|p| DOMString::from(cssparser::ToCss::to_css_string(&p)));
        if let Some(animation) = self.upcast::<AnimationEffect>().associated_animation() {
            animation.effect_timing_changed(cx);
        }
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-keyframeeffect-keyframeeffect>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        _: Option<HandleObject>,
        target: Option<&Element>,
        keyframes: *mut JSObject,
        options: UnrestrictedDoubleOrKeyframeEffectOptions,
    ) -> Fallible<DomRoot<KeyframeEffect>> {
        // Step 1. Create a new KeyframeEffect object, effect.
        let effect = KeyframeEffect::new(cx, window);

        // Step 2. Set the target element of effect to target.
        effect.target_element.set(target);

        // Step 3. Set the target pseudo-selector to the result corresponding to
        // the first matching condition below:
        // Tern patch: `::before` and `::after` are animated; other valid pseudo-elements
        // throw NotSupportedError rather than silently doing nothing.
        if let UnrestrictedDoubleOrKeyframeEffectOptions::KeyframeEffectOptions(options) = &options {
            let parsed = parse_target_pseudo_element(options.pseudoElement.as_ref())?;
            *effect.pseudo_element.borrow_mut() =
                parsed.map(|p| DOMString::from(cssparser::ToCss::to_css_string(&p)));
        }

        // Step 4. Let timing input be the result corresponding to the first matching
        // condition below:
        let timing = match &options {
            UnrestrictedDoubleOrKeyframeEffectOptions::UnrestrictedDouble(duration) => {
                OptionalEffectTiming {
                    duration: Some(UnrestrictedDoubleOrString::UnrestrictedDouble(*duration)),
                    ..OptionalEffectTiming::empty()
                }
            },
            UnrestrictedDoubleOrKeyframeEffectOptions::KeyframeEffectOptions(options) => {
                let t = &options.parent;
                OptionalEffectTiming {
                    delay: Some(t.delay),
                    endDelay: Some(t.endDelay),
                    fill: Some(t.fill),
                    iterationStart: Some(t.iterationStart),
                    iterations: Some(t.iterations),
                    duration: Some(match &t.duration {
                        UnrestrictedDoubleOrString::UnrestrictedDouble(d) => {
                            UnrestrictedDoubleOrString::UnrestrictedDouble(*d)
                        },
                        UnrestrictedDoubleOrString::String(s) => {
                            UnrestrictedDoubleOrString::String(s.clone())
                        },
                    }),
                    direction: Some(t.direction),
                    easing: Some(t.easing.clone()),
                }
            },
        };

        // Step 5. Call the procedure to update the timing properties of an animation effect of
        // effect from timing input.
        // If that procedure causes an exception to be thrown, propagate the exception and abort this procedure.
        effect
            .upcast::<AnimationEffect>()
            .update_the_timing_properties(&timing)?;

        // Step 6. If options is a KeyframeEffectOptions object, assign the composite property of effect
        // to the corresponding value from options.
        if let UnrestrictedDoubleOrKeyframeEffectOptions::KeyframeEffectOptions(options) = &options {
            effect.composite.set(options.composite);
        }

        // Step 7. Initialize the set of keyframes by performing the procedure defined for setKeyframes()
        // passing keyframes as the input.
        effect.SetKeyframes(cx, keyframes)?;

        Ok(effect)
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-keyframeeffect-composite>
    fn Composite(&self) -> CompositeOperation {
        self.composite.get()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-keyframeeffect-composite>
    fn SetComposite(&self, cx: &mut JSContext, composite: CompositeOperation) {
        self.composite.set(composite);
        self.keyframes_changed(cx);
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-keyframeeffect-getkeyframes>
    fn GetKeyframes(
        &self,
        cx: &mut JSContext,
        result: &mut RootedVec<'_, Box<Heap<*mut JSObject>>>,
    ) -> Fallible<()> {
        let window = self.upcast::<AnimationEffect>().window();

        // Step 1. Let result be an empty sequence of objects.
        debug_assert!(result.is_empty());

        // Step 2. Let keyframes be one of the following:
        // If this keyframe effect is associated with a CSSAnimation, and its keyframes have not been replaced
        // by a successful call to setKeyframes(),
        // the computed keyframes for this keyframe effect.
        // Otherwise,
        // the result of applying the procedure compute missing keyframe offsets to the keyframes for this keyframe effect.
        // TODO: We don't compute missing keyframe offsets yet. But that will likely happen in stylo, not here.
        let keyframes = self.keyframes.borrow();
        let computed_offsets = computed_keyframe_offsets(&keyframes);

        // Step 3. For each keyframe in keyframes perform the following steps:
        for (keyframe, computed_offset) in keyframes.iter().zip(computed_offsets) {
            // Step 3.1 Initialize a dictionary object, output keyframe, using the following definition:
            // TODO Step 3.2 Set the offset, computedOffset, easing, and composite members of output keyframe
            // to the respective keyframe offset, computed keyframe offset, keyframe-specific easing function,
            // and keyframe-specific composite operation values of keyframe.
            let base_keyframe = BaseComputedKeyframe {
                composite: keyframe.composite,
                offset: keyframe.offset,
                // Tern patch: <https://drafts.csswg.org/web-animations-1/#compute-missing-keyframe-offsets>
                computedOffset: Some(Finite::wrap(computed_offset)),
                easing: keyframe.easing_function.clone(),
            };
            rooted!(&in(cx) let mut output_keyframe = JS_NewObject(cx, None));
            base_keyframe.to_jsobject(cx, output_keyframe.handle_mut());

            // Step 3.3 For each animation property-value pair declaration in keyframe, perform the following steps:
            for property_value_pair in &keyframe.declarations {
                debug_assert!(property_value_pair.property_id.is_animatable());

                // Step 3.3.1 Let property name be the result of applying the animation property name to IDL attribute
                // name algorithm to the property name of declaration.
                let mut property_name = String::new();
                let mut writer = CssWriter::new(&mut property_name);
                if property_value_pair.property_id.to_css(&mut writer).is_err() {
                    continue;
                }
                let property_name = animation_property_name_to_idl_attribute_name(&property_name);

                // Step 3.3.2 Let IDL value be the result of serializing the property value of declaration
                // by passing declaration to the algorithm to serialize a CSS value [CSSOM].
                let mut value_string = String::new();
                let is_single_value_value_to_css = {
                    let mut layout = window.layout_mut();
                    property_value_pair.block.single_value_to_css(
                        &property_value_pair.property_id,
                        &mut value_string,
                        None,
                        layout.stylist_mut(),
                    )
                };
                if is_single_value_value_to_css.is_err() {
                    continue;
                }

                // Step 3.3.3 Let value be the result of converting IDL value to an ECMAScript String value.
                rooted!(&in(cx) let mut value = UndefinedValue());
                value_string.to_jsval(cx, value.handle_mut());

                // Step 3.3.4 Call the [[DefineOwnProperty]] internal method on output keyframe with property
                // name property name, Property Descriptor { [[Writable]]: true, [[Enumerable]]: true, [[Configurable]]:
                // true, [[Value]]: value } and Boolean flag false.
                let Ok(property_name) = CString::new(property_name) else {
                    continue;
                };

                let success = JS_DefineProperty(
                    cx,
                    output_keyframe.handle(),
                    &property_name,
                    value.handle(),
                    PropertyFlags::ENUMERABLE |
                        PropertyFlags::WRITABLE |
                        PropertyFlags::CONFIGURABLE,
                );
                if !success {
                    if cfg!(debug_assertions) {
                        unreachable!("Setting a property on output_keyframe should never fail");
                    }
                    return Err(Error::Operation(None));
                }
            }

            // Step 3.4 Append output keyframe to result.
            result.push(Heap::boxed(output_keyframe.get()))
        }

        // Step 4. Return result.
        Ok(())
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-keyframeeffect-setkeyframes>
    fn SetKeyframes(&self, cx: &mut JSContext, keyframes: *mut JSObject) -> Fallible<()> {
        // > This effect’s set of keyframes is replaced with the result of performing the procedure to
        // > process a keyframes argument. If that procedure throws an exception, this effect’s
        // > keyframes are not modified.
        let document = self.upcast::<AnimationEffect>().window().Document();
        let keyframes = process_a_keyframes_argument(cx, &document, keyframes)?;
        *self.keyframes.safe_borrow_mut(cx.no_gc()) = keyframes;
        self.keyframes_changed(cx);
        Ok(())
    }
}

/// <https://drafts.csswg.org/web-animations-1/#process-a-keyframes-argument>
fn process_a_keyframes_argument(
    cx: &mut JSContext,
    document: &Document,
    keyframes: *mut JSObject,
) -> Fallible<Vec<Keyframe>> {
    // Step 1. If object is null, return an empty sequence of keyframes.
    if keyframes.is_null() {
        return Ok(Vec::new());
    }

    // Step 2. Let processed keyframes be an empty sequence of keyframes.

    // Step 3. Let method be the result of GetMethod(object, @@iterator).
    // Step 4. Check the completion record of method.
    // Step 5. Perform the steps corresponding to the first matching condition below:
    rooted!(&in(cx) let iterable = ObjectValue(keyframes));
    rooted!(&in(cx) let keyframes_object = keyframes);
    let mut keyframes = Vec::new();
    let result = for_of(cx, iterable.handle(), |cx, iterator_element| {
        // Step 5.3.4 Let nextItem be IteratorValue(next).
        // Step 5.3.5 Check the completion record of nextItem.
        // Note: This happens inside the "for_of" call.

        // Step 5.3.6 If Type(nextItem) is not Undefined, Null or Object, then throw a TypeError
        // and abort these steps.
        if !iterator_element.is_null_or_undefined() && !iterator_element.is_object() {
            return Err(ForOfIterationFailure::Other(Error::Type(
                c"Keyframe must be an object, null or undefined".to_owned(),
            )));
        }

        // Step 5.3.7 Append to processed keyframes the result of running the procedure to process a
        // keyframe-like object passing nextItem as the keyframe input with the allow lists flag set to false.
        keyframes.push(process_a_keyframe_like_object(
            cx,
            document,
            iterator_element,
        )?);

        Ok(ControlFlow::Continue(()))
    });
    let keyframes = match result {
        Ok(()) => keyframes,
        Err(ForOfIterationFailure::ValueIsNotIterable) => {
            // Tern patch: Step 5, Otherwise (a property-indexed keyframe).
            process_property_indexed_keyframes(cx, document, keyframes_object.handle())?
        },
        Err(ForOfIterationFailure::JSFailed) => return Err(Error::JSFailed),
        Err(ForOfIterationFailure::Other(error)) => return Err(error),
    };

    // Step 6. If processed keyframes is not loosely sorted by offset, throw a TypeError and
    // abort these steps.
    let mut previous = f64::NEG_INFINITY;
    for keyframe in &keyframes {
        if let Some(offset) = keyframe.offset {
            // Step 7. If there exist any keyframe in processed keyframes whose keyframe offset
            // is non-null and less than zero or greater than one, throw a TypeError.
            if *offset < 0. || *offset > 1. {
                return Err(Error::Type(c"Keyframe offsets must be in [0, 1]".to_owned()));
            }
            if *offset < previous {
                return Err(Error::Type(
                    c"Keyframes with specified offsets must be in order".to_owned(),
                ));
            }
            previous = *offset;
        }
    }

    // Step 8. For each frame in processed keyframes, perform the following steps:
    // parse the easing with the CSS <easing-function> syntax; throw a TypeError if invalid.
    let urlextradata = document.url().into_url().into();
    let parser_context = parser_context_for_document(
        document,
        CssRuleType::Style,
        ParsingMode::DEFAULT,
        &urlextradata,
    );
    for keyframe in &keyframes {
        let easing = keyframe.easing_function.str();
        let mut parser = Parser::new(&easing);
        if parser
            .parse_entirely(|p| {
                <style::values::specified::TimingFunction as style::parser::Parse>::parse(
                    &parser_context,
                    p,
                )
            })
            .is_err()
        {
            return Err(Error::Type(
                c"Keyframe easing is not a valid timing function".to_owned(),
            ));
        }
    }

    Ok(keyframes)
}

/// Tern patch: the target pseudo-element of an effect
/// (<https://drafts.csswg.org/web-animations-1/#dom-keyframeeffectoptions-pseudoelement>).
/// `None` for no pseudo-element. Only `::before` and `::after` can be animated by this engine.
pub(crate) fn parse_target_pseudo_element(
    pseudo: Option<&DOMString>,
) -> Fallible<Option<style::selector_parser::PseudoElement>> {
    use style::selector_parser::PseudoElement;
    let Some(pseudo) = pseudo else {
        return Ok(None);
    };
    let lower = pseudo.str().to_ascii_lowercase();
    let (name, double_colon) = match lower.strip_prefix("::") {
        Some(name) => (name.to_owned(), true),
        None => match lower.strip_prefix(':') {
            Some(name) => (name.to_owned(), false),
            None => return Err(Error::Syntax(None)),
        },
    };
    // Legacy single-colon syntax exists only for these four.
    let legacy = matches!(name.as_str(), "before" | "after" | "first-line" | "first-letter");
    if !double_colon && !legacy {
        return Err(Error::Syntax(None));
    }
    match name.as_str() {
        "before" => Ok(Some(PseudoElement::Before)),
        "after" => Ok(Some(PseudoElement::After)),
        "marker" | "placeholder" | "first-line" | "first-letter" | "selection" | "backdrop" |
        "file-selector-button" | "details-content" | "target-text" | "spelling-error" |
        "grammar-error" | "highlight" | "slotted" | "part" | "cue" | "view-transition" => {
            Err(Error::NotSupported(Some(format!(
                "Animating ::{name} from script is not supported"
            ))))
        },
        _ => Err(Error::Syntax(None)),
    }
}

/// Tern patch: the effect's target pseudo-element.
impl KeyframeEffect {
    pub(crate) fn target_pseudo_element(&self) -> Option<style::selector_parser::PseudoElement> {
        parse_target_pseudo_element(self.pseudo_element.borrow().as_ref())
            .ok()
            .flatten()
    }
}

/// Tern patch: <https://drafts.csswg.org/web-animations-1/#compute-missing-keyframe-offsets>
fn computed_keyframe_offsets(keyframes: &[Keyframe]) -> Vec<f64> {
    // Step 1. For each keyframe, let its computed keyframe offset be its keyframe offset.
    // (The spacing of property-indexed values only orders and merges keyframes.)
    let mut offsets: Vec<Option<f64>> = keyframes.iter().map(|k| k.offset.map(|o| *o)).collect();
    let n = offsets.len();
    if n == 0 {
        return vec![];
    }
    // Step 2. If keyframes contains more than one keyframe and the computed keyframe offset of
    // the first keyframe in keyframes is null, set the computed keyframe offset of the first
    // keyframe to 0.
    if n > 1 && offsets[0].is_none() {
        offsets[0] = Some(0.);
    }
    // Step 3. If the computed keyframe offset of the last keyframe in keyframes is null, set
    // its computed keyframe offset to 1.
    if offsets[n - 1].is_none() {
        offsets[n - 1] = Some(1.);
    }
    // Step 4. Space the remaining null offsets evenly between their neighbours.
    let mut previous = 0;
    for i in 1..n {
        if let Some(end) = offsets[i] {
            let start = offsets[previous].unwrap_or(0.);
            let gap = i - previous;
            for (k, offset) in offsets.iter_mut().enumerate().take(i).skip(previous + 1) {
                *offset = Some(start + (end - start) * (k - previous) as f64 / gap as f64);
            }
            previous = i;
        }
    }
    offsets.into_iter().map(|o| o.unwrap_or(0.)).collect()
}

/// Tern patch: the "Otherwise" branch of step 5 of
/// <https://drafts.csswg.org/web-animations-1/#process-a-keyframes-argument>, for
/// property-indexed keyframes such as `{opacity: [0, 1], easing: 'ease-in'}`.
fn process_property_indexed_keyframes(
    cx: &mut JSContext,
    document: &Document,
    object: HandleObject,
) -> Fallible<Vec<Keyframe>> {
    let urlextradata = document.url().into_url().into();
    let mut parser_context = parser_context_for_document(
        document,
        CssRuleType::Style,
        ParsingMode::DEFAULT,
        &urlextradata,
    );

    // Step 5.1. Let property-indexed keyframe be the result of running the procedure to
    // process a keyframe-like object passing object as the keyframe input and with the allow
    // lists flag set to true.
    let offsets = get_list_member(cx, object, c"offset")?;
    let easings = get_list_member(cx, object, c"easing")?;
    let composites = get_list_member(cx, object, c"composite")?;
    let properties = get_property_value_lists(cx, object)?;

    // Step 5.2-5.4. For each property, make one property keyframe per value, spaced evenly
    // (a single value goes at offset 1), and merge keyframes with equal computed offsets.
    let mut frames: Vec<(f64, Vec<KeyframePropertyDeclaration>)> = vec![];
    for (property, values) in properties {
        let count = values.len();
        for (i, value) in values.iter().enumerate() {
            let offset = if count == 1 {
                1.
            } else {
                i as f64 / (count - 1) as f64
            };
            // A value that does not parse still makes a keyframe, without the property.
            let declaration =
                parse_single_property_declaration(property, value, &mut parser_context);
            match frames.iter_mut().find(|(o, _)| *o == offset) {
                Some((_, declarations)) => declarations.extend(declaration),
                None => frames.push((offset, declaration.into_iter().collect())),
            }
        }
    }
    // Step 5.5. Sort processed keyframes by the computed keyframe offset of each keyframe in
    // increasing order.
    frames.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut keyframes: Vec<Keyframe> = frames
        .into_iter()
        .map(|(_, declarations)| Keyframe {
            offset: None,
            easing_function: DOMString::from("linear"),
            composite: CompositeOperationOrAuto::Auto,
            declarations,
        })
        .collect();

    // Step 5.7-5.8. Assign each offset to the keyframe with the corresponding position, until
    // the end of either sequence is reached.
    if let Some(offsets) = offsets {
        for (keyframe, offset) in keyframes.iter_mut().zip(offsets) {
            if offset.is_null() {
                continue;
            }
            let Ok(offset) = offset.parse::<f64>() else {
                return Err(Error::Type(c"Keyframe offset must be a number".to_owned()));
            };
            keyframe.offset = Finite::new(offset);
            if keyframe.offset.is_none() {
                return Err(Error::Type(c"Keyframe offset must be finite".to_owned()));
            }
        }
    }
    // Step 5.9-5.12. Repeat the easings (and composite operations) to cover every keyframe.
    if let Some(easings) = easings.filter(|e| !e.is_empty()) {
        // Every easing must be valid, including ones that no keyframe uses.
        for easing in &easings {
            validate_easing(document, easing)?;
        }
        let count = easings.len();
        for (i, keyframe) in keyframes.iter_mut().enumerate() {
            keyframe.easing_function = DOMString::from(easings[i % count].as_str());
        }
    }
    if let Some(composites) = composites.filter(|c| !c.is_empty()) {
        let count = composites.len();
        for (i, keyframe) in keyframes.iter_mut().enumerate() {
            keyframe.composite = match composites[i % count].as_str() {
                "replace" => CompositeOperationOrAuto::Replace,
                "add" => CompositeOperationOrAuto::Add,
                "accumulate" => CompositeOperationOrAuto::Accumulate,
                "auto" => CompositeOperationOrAuto::Auto,
                _ => {
                    return Err(Error::Type(c"Invalid composite operation".to_owned()));
                },
            };
        }
    }
    Ok(keyframes)
}

/// A member value of a property-indexed keyframe, as a string list (`None` when absent).
/// `null` list items become the string "null".
#[derive(Debug)]
struct ListItem(String);

impl ListItem {
    fn is_null(&self) -> bool {
        self.0 == "null"
    }
    fn parse<T: std::str::FromStr>(&self) -> Result<T, T::Err> {
        self.0.parse()
    }
    fn as_str(&self) -> &str {
        &self.0
    }
}

fn validate_easing(document: &Document, easing: &ListItem) -> Fallible<()> {
    let urlextradata = document.url().into_url().into();
    let parser_context = parser_context_for_document(
        document,
        CssRuleType::Style,
        ParsingMode::DEFAULT,
        &urlextradata,
    );
    let mut parser = Parser::new(easing.as_str());
    parser
        .parse_entirely(|p| {
            <style::values::specified::TimingFunction as style::parser::Parse>::parse(
                &parser_context,
                p,
            )
        })
        .map(|_| ())
        .map_err(|_| Error::Type(c"Keyframe easing is not a valid timing function".to_owned()))
}

/// Converts a JS value to a list of strings: an iterable object gives its items, anything
/// else a single string.
fn value_to_string_list(cx: &mut JSContext, value: HandleValue) -> Fallible<Vec<String>> {
    let to_string = |cx: &mut JSContext, v: HandleValue| -> Fallible<String> {
        if v.is_null() {
            return Ok("null".to_owned());
        }
        match DOMString::from_jsval(cx, v, StringificationBehavior::Default) {
            Ok(ConversionResult::Success(s)) => Ok(s.str().to_string()),
            Ok(ConversionResult::Failure(_)) | Err(_) => Err(Error::JSFailed),
        }
    };
    if value.is_object() {
        let mut items = vec![];
        let result = for_of(cx, value, |cx, item| {
            items.push(to_string(cx, item).map_err(ForOfIterationFailure::Other)?);
            Ok(ControlFlow::Continue(()))
        });
        match result {
            Ok(()) => return Ok(items),
            Err(ForOfIterationFailure::ValueIsNotIterable) => {},
            Err(ForOfIterationFailure::JSFailed) => return Err(Error::JSFailed),
            Err(ForOfIterationFailure::Other(e)) => return Err(e),
        }
    }
    Ok(vec![to_string(cx, value)?])
}

fn get_list_member(
    cx: &mut JSContext,
    object: HandleObject,
    name: &std::ffi::CStr,
) -> Fallible<Option<Vec<ListItem>>> {
    rooted!(&in(cx) let mut value = UndefinedValue());
    script_bindings::conversions::get_property_jsval(cx, object, name, value.handle_mut())?;
    if value.is_undefined() {
        return Ok(None);
    }
    Ok(Some(
        value_to_string_list(cx, value.handle())?
            .into_iter()
            .map(ListItem)
            .collect(),
    ))
}

/// The animatable properties of a property-indexed keyframe with their value lists.
#[expect(unsafe_code)]
fn get_property_value_lists(
    cx: &mut JSContext,
    object: HandleObject,
) -> Fallible<Vec<(NonCustomPropertyId, Vec<String>)>> {
    let mut ids = IdVector::new(cx);
    if !GetPropertyKeys(cx, object, JSITER_OWNONLY, ids.handle_mut()) {
        return Err(Error::JSFailed);
    }
    let mut result = vec![];
    for id in ids.iter() {
        rooted!(&in(cx) let id = *id);
        if !id.is_string() {
            continue;
        }
        rooted!(&in(cx) let mut key_value = UndefinedValue());
        if !JS_IdToValue(cx, id.handle().get(), key_value.handle_mut()) {
            continue;
        }
        rooted!(&in(cx) let js_string = key_value.to_string());
        let Some(js_string) = NonNull::new(js_string.get()) else {
            continue;
        };
        let property_name = unsafe { jsstr_to_string(cx, js_string) };
        let Some(property_id) = lookup_css_property_by_idl_attribute_name(&property_name) else {
            continue;
        };
        rooted!(&in(cx) let mut property_value = UndefinedValue());
        if !unsafe {
            JS_GetPropertyById(
                cx.raw_cx(),
                object.into_handle(),
                id.handle().into_handle(),
                property_value.handle_mut().into_handle_mut(),
            )
        } {
            return Err(Error::JSFailed);
        }
        let values = value_to_string_list(cx, property_value.handle())?;
        result.push((property_id, values));
    }
    Ok(result)
}

/// <https://drafts.csswg.org/web-animations-1/#keyframe>
#[derive(JSTraceable, MallocSizeOf)]
struct Keyframe {
    offset: Option<Finite<f64>>,
    easing_function: DOMString,
    composite: CompositeOperationOrAuto,
    declarations: Vec<KeyframePropertyDeclaration>,
}

#[derive(JSTraceable, MallocSizeOf)]
struct KeyframePropertyDeclaration {
    #[no_trace]
    property_id: PropertyId,
    /// The block is known to only contain declarations for `property_id`. There might
    /// be more than one value if `property_id` is a shorthand.
    #[no_trace]
    block: PropertyDeclarationBlock,
}

/// <https://drafts.csswg.org/web-animations-1/#process-a-keyframe-like-object>
fn process_a_keyframe_like_object(
    cx: &mut JSContext,
    document: &Document,
    keyframe_input: HandleValue,
) -> Fallible<Keyframe> {
    // Step 1. Run the procedure to convert an ECMAScript value to a dictionary type [WEBIDL] with keyframe input
    // as the ECMAScript value, and the dictionary type depending on the value of the allow lists flag as follows:
    // If allow lists is true,
    // Use the following dictionary type:
    //
    // dictionary BasePropertyIndexedKeyframe {
    //   (double? or sequence<double?>)                         offset = [];
    //   (DOMString or sequence<DOMString>)                     easing = [];
    //   (CompositeOperationOrAuto or sequence<CompositeOperationOrAuto>) composite = [];
    // };
    //
    // Otherwise,
    //     Use the following dictionary type:
    //
    //     dictionary BaseKeyframe {
    //       double?                  offset = null;
    //       DOMString                easing = "linear";
    //       CompositeOperationOrAuto composite = "auto";
    //     };
    //
    // Store the result of this procedure as keyframe output.
    //
    // Note: 'allow lists' is currently never true.
    // Use the following dictionary type:
    let Ok(keyframe_output) = BaseKeyframe::from_jsval(cx, keyframe_input, ()) else {
        return Err(Error::JSFailed);
    };
    let ConversionResult::Success(keyframe_output) = keyframe_output else {
        return Err(Error::Operation(None));
    };
    let mut keyframe_output = Keyframe {
        offset: keyframe_output.offset,
        easing_function: keyframe_output.easing,
        composite: keyframe_output.composite,
        declarations: Vec::new(),
    };

    // Step 2. If keyframe input is null or undefined, return keyframe output.
    if keyframe_input.is_null_or_undefined() {
        return Ok(keyframe_output);
    }

    // From Step 3 onwards our implementation diverges from the specification. The spec
    // wants us to build a list of animatable CSS properties and a list of properties on
    // the object, then compute the union between the two.
    //
    // Instead, we iterate over all properties on the object and then check if they correspond
    // to an animatable property.
    let urlextradata = document.url().into_url().into();
    let mut parser_context = parser_context_for_document(
        document,
        CssRuleType::Style,
        ParsingMode::DEFAULT,
        &urlextradata,
    );
    rooted!(&in(cx) let object = keyframe_input.to_object());

    // Steps 2 - 6 are in get_property_declarations
    keyframe_output.declarations =
        get_property_declarations(cx, object.handle(), &mut parser_context)?;

    // Step 7. Return keyframe output.
    Ok(keyframe_output)
}

/// Implements Step 2-6 of  <https://drafts.csswg.org/web-animations-1/#process-a-keyframe-like-object>.
#[expect(unsafe_code)]
fn get_property_declarations(
    cx: &mut JSContext,
    object: HandleObject,
    parser_context: &mut ParserContext<'_>,
) -> Fallible<Vec<KeyframePropertyDeclaration>> {
    // The spec tells us to iterate over all animatable properties and see if they're defined
    // on the object. Instead we can iterate over the own properties of the object and see
    // if they're animated properties, that's easier.
    let mut ids = IdVector::new(cx);
    if !GetPropertyKeys(cx, object, JSITER_OWNONLY, ids.handle_mut()) {
        return Ok(Vec::new());
    }

    let mut declarations = Vec::with_capacity(ids.len());
    for id in ids.iter() {
        rooted!(&in(cx) let id = *id);

        // See if the id for the current property on the object represents a animatable CSS property.
        if !id.is_string() {
            continue;
        }
        rooted!(&in(cx) let mut key_value = UndefinedValue());
        if !JS_IdToValue(cx, id.handle().get(), key_value.handle_mut()) {
            continue;
        }
        rooted!(&in(cx) let js_string = key_value.to_string());
        let Some(js_string) = NonNull::new(js_string.get()) else {
            continue;
        };
        let property_name = unsafe { jsstr_to_string(cx, js_string) };

        let Some(property_id) = lookup_css_property_by_idl_attribute_name(&property_name) else {
            continue;
        };
        debug_assert!(property_id.is_animatable());

        // Step 6.1 Let raw value be the result of calling the [[Get]] internal method on keyframe input,
        // with property name as the property key and keyframe input as the receiver.
        // Step 6.2 Check the completion record of raw value.
        rooted!(&in(cx) let mut property_value = UndefinedValue());
        if !unsafe {
            JS_GetPropertyById(
                cx.raw_cx(),
                object.into_handle(),
                id.handle().into_handle(),
                property_value.handle_mut().into_handle_mut(),
            )
        } {
            continue;
        }

        // Step 6.3 Convert raw value to a DOMString or to a sequence of DOMStrings property values as follows:
        // If allow lists is true, [..] (Note: We don't implement "allow lists")
        // Otherwise,
        // Let property values be the result of converting raw value to a DOMString using the procedure
        // for converting an ECMAScript value to a DOMString [WEBIDL].
        let property_value = match DOMString::from_jsval(
            cx,
            property_value.handle(),
            StringificationBehavior::Default,
        ) {
            Ok(ConversionResult::Success(property_value)) => property_value,
            Ok(ConversionResult::Failure(error_message)) => {
                return Err(Error::Operation(
                    error_message
                        .to_str()
                        .ok()
                        .map(|message| message.to_owned()),
                ));
            },
            Err(_) => return Err(Error::JSFailed),
        };

        // Step 6.4 Calculate the normalized property name as the result of applying the IDL attribute name
        // to animation property name algorithm to property name.
        // Note: Due to the way our implementation differs from the spec (refer to the comment at
        // the top of this function), we already have the normalized property name.

        // Parse the property value as a value for the given animatable CSS property.
        // The specification continues to treat the value as a plain string, but there's not much point.
        let Some(declaration) =
            parse_single_property_declaration(property_id, &property_value.str(), parser_context)
        else {
            continue;
        };

        // Step 6.5 Add a property to keyframe output with normalized property name as the property name,
        // and property values as the property value.
        declarations.push(declaration);
    }

    Ok(declarations)
}

/// Parses `input` as a value for `property`, returning `None` on failure.
fn parse_single_property_declaration(
    property: NonCustomPropertyId,
    input: &str,
    parser_context: &mut ParserContext<'_>,
) -> Option<KeyframePropertyDeclaration> {
    let mut declaration = SourcePropertyDeclaration::default();
    let mut parser = Parser::new(input);

    // TODO: Consider reporting parse errors somewhere useful, like the devtools console.
    parser
        .parse_entirely(|parser| {
            PropertyDeclaration::parse_into(
                &mut declaration,
                PropertyId::NonCustom(property),
                parser_context,
                parser,
            )
        })
        .ok()?;

    let mut block = PropertyDeclarationBlock::new();
    block.extend(declaration.drain(), Importance::Normal);

    Some(KeyframePropertyDeclaration {
        property_id: PropertyId::NonCustom(property),
        block,
    })
}

/// This is the inverse of <https://drafts.csswg.org/web-animations-1/#animation-property-name-to-idl-attribute-name>.
fn lookup_css_property_by_idl_attribute_name(attribute_name: &str) -> Option<NonCustomPropertyId> {
    // TODO: Step 1. If property follows the <custom-property-name> production, return property.

    // Step 2. If property refers to the CSS float property, return the string "cssFloat".
    if attribute_name == "cssFloat" {
        return Some(LonghandId::Float.into());
    }

    // Step 3. If property refers to the CSS offset property, return the string "cssOffset".
    // NOTE: "offset" is not supported yet.

    // Step 4. Otherwise, return the result of applying the CSS property to IDL attribute algorithm
    // [CSSOM] to property.
    static IDL_ATTRIBUTE_TO_ANIMATED_PROPERTY_LOOKUP_TABLE: LazyLock<
        FxHashMap<String, NonCustomPropertyId>,
    > = LazyLock::new(|| {
        log::debug!("Initializing map from IDL attribute names to CSS properties");

        NonCustomPropertyId::iter()
            .filter(|non_custom_property| non_custom_property.is_animatable())
            .filter(|non_custom_property| {
                non_custom_property
                    .to_property_id()
                    .enabled_for_all_content()
            })
            .map(|non_custom_property| {
                let idl_attribute_name =
                    animation_property_name_to_idl_attribute_name(non_custom_property.name());
                (idl_attribute_name, non_custom_property)
            })
            .collect()
    });
    IDL_ATTRIBUTE_TO_ANIMATED_PROPERTY_LOOKUP_TABLE
        .get(attribute_name)
        .copied()
}

/// <https://drafts.csswg.org/web-animations-1/#animation-property-name-to-idl-attribute-name>
///
/// # Panics
/// Panics when the property name is empty or consists only of `-` characters.
/// In general it is assumed that `property_name` is a CSS property.
fn animation_property_name_to_idl_attribute_name(property_name: &str) -> String {
    let mut idl_attribute_name = String::with_capacity(property_name.len());

    let mut chunks = property_name.split('-');
    let Some(first_chunk) = chunks.next() else {
        unreachable!("CSS property name should not consist only of dashes");
    };
    idl_attribute_name.push_str(first_chunk);
    for chunk in chunks {
        let mut characters = chunk.chars();
        let Some(to_capitalize) = characters.next() else {
            continue;
        };
        idl_attribute_name.push(to_capitalize.to_ascii_uppercase());
        idl_attribute_name.push_str(characters.as_str());
    }

    idl_attribute_name
}
