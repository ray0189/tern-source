/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use atomic_refcell::AtomicRefCell;
use base64::Engine as _;
use cssparser::Parser;
use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name, ns};
use js::context::{JSContext, NoGC};
use js::rust::HandleObject;
use euclid::default::Size2D;
use layout_api::SVGElementData;
use net_traits::image_cache::{
    Image, ImageCacheResult, ImageLoadListener, ImageOrMetadataAvailable, ImageResponse,
};
use net_traits::request::InternalRequest;
use pixels::{
    EncodedImageType, PixelFormat, RasterImage, Snapshot, SnapshotAlphaMode, SnapshotPixelFormat,
};
use servo_url::ServoUrl;
use style::attr::AttrValue;
use style::parser::ParserContext;
use style::stylesheets::Origin;
use style::values::specified::LengthPercentage;
use style_traits::ParsingMode;
use uuid::Uuid;
use xml5ever::serialize::TraversalScope;

use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, LayoutDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::document::Document;
use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::element::{AttributeMutation, Element};
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::node::{
    ChildrenMutation, CloneChildrenFlag, Node, NodeDamage, NodeTraits, UnbindContext,
};
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::svg::svggraphicselement::SVGGraphicsElement;
use crate::dom::svg::svgimageelement::SVGImageElement;
use crate::dom::window::layout_image::fetch_image_for_layout;

#[dom_struct]
pub(crate) struct SVGSVGElement {
    svggraphicselement: SVGGraphicsElement,
    #[no_trace]
    uuid: Uuid,
    // The XML source of subtree rooted at this SVG element, serialized into
    // a base64 encoded `data:` url. This is cached to avoid recomputation
    // on each layout and must be invalidated when the subtree changes.
    #[no_trace]
    cached_serialized_data_url: AtomicRefCell<Option<Result<ServoUrl, ()>>>,
    /// Tern patch: the root's computed paint (see `tern_paint_signature`) when the subtree was
    /// serialized. Layout re-requests serialization when it changes, e.g. when the page's
    /// stylesheets arrive after the first layout.
    #[no_trace]
    #[ignore_malloc_size_of = "small string"]
    tern_paint_signature: AtomicRefCell<String>,
    /// Tern patch: earlier snapshots, newest first, painted until the latest is rasterized.
    #[no_trace]
    #[ignore_malloc_size_of = "urls"]
    tern_previous: AtomicRefCell<Vec<ServoUrl>>,
    /// Tern patch: the subtree changed since the latest snapshot.
    #[ignore_malloc_size_of = "atomic"]
    tern_stale: AtomicBool,
    #[ignore_malloc_size_of = "instant"]
    tern_serialized_at: Cell<Option<Instant>>,
    /// Tern patch: `<image>` resources as PNG `data:` URLs.
    #[no_trace]
    #[ignore_malloc_size_of = "cache"]
    tern_embedded_images: RefCell<HashMap<ServoUrl, String>>,
    #[no_trace]
    #[ignore_malloc_size_of = "cache"]
    tern_awaited_images: RefCell<HashSet<ServoUrl>>,
}

/// Cloned nodes (about 1.5 KB each) after which garbage is collected.
const TERN_GC_AFTER_NODES: usize = 8000;

thread_local!(static TERN_CLONED_NODES: Cell<usize> = const { Cell::new(0) });

/// A snapshot not painted by then is not waited for any longer.
const TERN_SNAPSHOT_TIMEOUT: Duration = Duration::from_millis(500);

impl SVGSVGElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGSVGElement {
        SVGSVGElement {
            svggraphicselement: SVGGraphicsElement::new_inherited(local_name, prefix, document),
            uuid: Uuid::new_v4(),
            cached_serialized_data_url: Default::default(),
            tern_paint_signature: Default::default(),
            tern_previous: Default::default(),
            tern_stale: Default::default(),
            tern_serialized_at: Default::default(),
            tern_embedded_images: Default::default(),
            tern_awaited_images: Default::default(),
        }
    }

    #[cfg_attr(crown, allow(crown::unrooted_must_root))]
    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<SVGSVGElement> {
        Node::reflect_node_with_proto(
            cx,
            Box::new(SVGSVGElement::new_inherited(local_name, prefix, document)),
            document,
            proto,
        )
    }

    /// Returns whether a new source was made. While the latest one has not been painted yet
    /// nothing happens: its completion lays the element out again, which asks again.
    pub(crate) fn serialize_and_cache_subtree(&self, cx: &mut js::context::JSContext) -> bool {
        let latest = self.cached_serialized_data_url.borrow().clone();
        if let Some(Ok(latest)) = latest {
            let window = self.owner_window();
            if !window
                .image_cache()
                .tern_vector_image_ready(&latest, window.origin().immutable()) &&
                self.tern_serialized_at.get().is_some_and(|at| at.elapsed() < TERN_SNAPSHOT_TIMEOUT)
            {
                return false;
            }
        }
        // Cleared first: changes made from here on need another snapshot.
        self.tern_stale.store(false, Ordering::Relaxed);
        self.tern_serialized_at.set(Some(Instant::now()));
        let new = self.tern_serialize(cx);
        let old = std::mem::replace(&mut *self.cached_serialized_data_url.borrow_mut(), Some(new));
        let new = self.cached_serialized_data_url.borrow().clone();
        if let Some(Ok(old)) = old {
            if matches!(&new, Some(Ok(url)) if *url == old) {
                return false;
            }
            // Two generations stay alive: the newest rasterized one, and the one a display
            // list already sent may still show.
            let mut evicted = Vec::new();
            {
                let mut previous = self.tern_previous.borrow_mut();
                previous.retain(|url| !matches!(&new, Some(Ok(new)) if new == url) && *url != old);
                previous.insert(0, old);
                while previous.len() > 2 {
                    evicted.extend(previous.pop());
                }
            }
            for url in evicted {
                self.tern_evict(&url);
            }
        }
        true
    }

    pub(crate) fn tern_has_previous(&self) -> bool {
        !self.tern_previous.borrow().is_empty()
    }

    fn tern_evict(&self, url: &ServoUrl) {
        let window = self.owner_window();
        window.layout_mut().remove_cached_image(url);
        window
            .image_cache()
            .tern_evict_vector_image(url, window.origin().immutable());
    }

    /// Tern patch: `node` (in an SVG subtree) changed; the outermost `<svg>` it is in needs a
    /// new snapshot.
    pub(crate) fn tern_subtree_changed(no_gc: &NoGC, node: &Node) {
        let outermost = node
            .inclusive_ancestors_unrooted(no_gc, ShadowIncluding::No)
            .filter(|ancestor| ancestor.is::<SVGSVGElement>())
            .last();
        let Some(outermost) = outermost else { return };
        let svg = outermost.downcast::<SVGSVGElement>().unwrap();
        if svg.cached_serialized_data_url.borrow().is_some() &&
            !svg.tern_stale.swap(true, Ordering::Relaxed)
        {
            svg.upcast::<Node>().dirty(no_gc, NodeDamage::Other);
        }
    }

    fn tern_serialize(&self, cx: &mut js::context::JSContext) -> Result<ServoUrl, ()> {
        let document_fragment = self.owner_document().CreateDocumentFragment(cx);
        let cloned_node = Node::clone(
            cx,
            self.upcast(),
            None,
            CloneChildrenFlag::CloneChildren,
            None,
        );
        self.tern_inline_computed_paint(cx, &cloned_node);
        // The clones are garbage after this, but the JS engine only sees their tiny reflectors
        // and would let them pile up.
        let nodes = cloned_node.traverse_preorder(ShadowIncluding::No).count();
        let pending = TERN_CLONED_NODES.with(|count| {
            count.set(count.get() + nodes);
            count.get()
        });
        if pending > TERN_GC_AFTER_NODES {
            TERN_CLONED_NODES.with(|count| count.set(0));
            #[expect(unsafe_code)]
            unsafe {
                js::rust::wrappers2::JS_GC(cx, js::jsapi::GCReason::API);
            }
        }
        if document_fragment
            .upcast::<Node>()
            .AppendChild(cx, &cloned_node)
            .is_err()
        {
            error!("Unable to clone SVG tree");
            return Err(());
        }

        self.process_use_elements(cx, &cloned_node);

        let xml_source: String = cloned_node
            .xml_serialize(TraversalScope::IncludeNode)
            .map_err(|_| ())?
            .into();
        let base64_encoded_source = base64::engine::general_purpose::STANDARD.encode(xml_source);
        ServoUrl::parse(&format!("data:image/svg+xml;base64,{base64_encoded_source}")).map_err(|error| {
            error!("Unable to parse serialized SVG data url: {error}");
        })
    }

    /// Tern patch: the serialized subtree is rasterized on its own, without the page's
    /// stylesheets, so `fill="currentColor"` became black and classes from external CSS were
    /// ignored (servo#45318: GitHub's header and tab icons were invisible on dark backgrounds).
    /// Copy each element's computed paint (`color`, `fill`, `stroke` and opacities, already
    /// including presentation attributes and inline styles) into the clone's `style`
    /// attribute. Runs right after a reflow, so the computed styles are current.
    fn tern_inline_computed_paint(&self, cx: &mut JSContext, clone_root: &Node) {
        use style_traits::ToCss;
        let originals: Vec<DomRoot<Node>> = self
            .upcast::<Node>()
            .traverse_preorder(ShadowIncluding::No)
            .collect();
        let clones: Vec<DomRoot<Node>> = clone_root.traverse_preorder(ShadowIncluding::No).collect();
        for (original, clone) in originals.iter().zip(clones.iter()) {
            let (Some(original), Some(clone)) = (original.downcast::<Element>(), clone.downcast::<Element>()) else {
                continue;
            };
            let Some(style) = original.style_without_reflow() else {
                continue;
            };
            if std::ptr::eq(original, self.upcast::<Element>()) {
                *self.tern_paint_signature.borrow_mut() = tern_paint_signature(&style);
            }
            // The rasterizer (usvg) knows sRGB colors and same-document `url(#id)` only.
            let svg = style.get_inherited_svg();
            let current = style.get_inherited_text().color;
            let color = |color: &style::color::AbsoluteColor| {
                color.to_color_space(style::color::ColorSpace::Srgb).into_srgb_legacy().to_css_string()
            };
            let paint = |paint: &style::values::computed::SVGPaint| {
                use style::values::generics::svg::{SVGPaintFallback, SVGPaintKind};
                match &paint.kind {
                    SVGPaintKind::Color(value) => color(&value.resolve_to_absolute(&current)),
                    SVGPaintKind::PaintServer(url) => {
                        let url = url.to_css_string();
                        let mut css = match url.split_once('#') {
                            Some((_, id)) => format!("url(#{}", id.replace('"', "")),
                            None => "none".to_owned(),
                        };
                        match &paint.fallback {
                            SVGPaintFallback::Color(value) => {
                                css.push_str(&format!(" {}", color(&value.resolve_to_absolute(&current))))
                            },
                            SVGPaintFallback::None => css.push_str(" none"),
                            SVGPaintFallback::Unset => {},
                        }
                        css
                    },
                    _ => paint.to_css_string(),
                }
            };
            let font = style.get_font();
            let mut css = String::new();
            css.push_str(&format!(
                "color:{};fill:{};stroke:{};fill-opacity:{};stroke-opacity:{};stroke-width:{};\
                 stroke-dasharray:{};stroke-dashoffset:{};stroke-linecap:{};stroke-linejoin:{};\
                 fill-rule:{};opacity:{};",
                color(&current),
                paint(&svg.fill),
                paint(&svg.stroke),
                svg.fill_opacity.to_css_string(),
                svg.stroke_opacity.to_css_string(),
                svg.stroke_width.to_css_string(),
                svg.stroke_dasharray.to_css_string(),
                svg.stroke_dashoffset.to_css_string(),
                svg.stroke_linecap.to_css_string(),
                svg.stroke_linejoin.to_css_string(),
                svg.fill_rule.to_css_string(),
                style.get_effects().opacity,
            ));
            if matches!(&**original.local_name(), "text" | "tspan") {
                css.push_str(&format!(
                    "font-size:{};font-weight:{};font-family:{};",
                    font.font_size.computed_size().to_css_string(),
                    font.font_weight.to_css_string(),
                    font.font_family.to_css_string(),
                ));
            }
            // Inline declarations that are not covered above. The rasterizer's parser gives up at
            // the first value it does not understand, such as `var()`.
            for declaration in String::from(clone.get_string_attribute(&local_name!("style"))).split(';') {
                let Some((name, value)) = declaration.split_once(':') else { continue };
                let name = name.trim();
                let covered = css.starts_with(&format!("{name}:")) || css.contains(&format!(";{name}:"));
                if !covered && !name.starts_with("--") && !value.contains("var(") &&
                    value.matches('(').count() == value.matches(')').count()
                {
                    css.push_str(&format!("{name}:{};", value.trim()));
                }
            }
            clone.set_string_attribute(cx, &local_name!("style"), DOMString::from(css));
            if original.is::<SVGImageElement>() {
                self.tern_inline_image(cx, original, clone);
            }
        }
    }

    /// Tern patch: the snapshot is rasterized without network access, so an `<image>` in it
    /// is fetched here (as a normal image request of the document) and embedded as a PNG.
    fn tern_inline_image(&self, cx: &mut JSContext, original: &Element, clone: &Element) {
        let mut href = original.get_string_attribute(&local_name!("href"));
        if href.is_empty() {
            href = original.get_attribute_string_value_with_namespace(&ns!(xlink), &local_name!("href")).map(DOMString::from).unwrap_or_default();
        }
        let href = String::from(href);
        if href.is_empty() || href.starts_with("data:") {
            return;
        }
        let Ok(url) = self.owner_document().base_url().join(&href) else { return };
        if !matches!(url.scheme(), "http" | "https" | "blob") {
            return;
        }
        let embedded = self.tern_embedded_images.borrow().get(&url).cloned();
        let embedded = embedded.or_else(|| {
            let window = self.owner_window();
            let cache = window.image_cache();
            match cache.get_cached_image_status(url.clone(), window.origin().immutable(), None) {
                ImageCacheResult::Available(ImageOrMetadataAvailable::ImageAvailable {
                    image: Image::Raster(image),
                    ..
                }) => {
                    let data = tern_png_data_url(&image)?;
                    self.tern_embedded_images.borrow_mut().insert(url.clone(), data.clone());
                    Some(data)
                },
                result @ (ImageCacheResult::ReadyForRequest(id) | ImageCacheResult::Pending(id)) => {
                    if matches!(result, ImageCacheResult::ReadyForRequest(_)) {
                        fetch_image_for_layout(
                            url.clone(),
                            original.upcast(),
                            id,
                            InternalRequest::No,
                            cache.clone(),
                        );
                    }
                    if self.tern_awaited_images.borrow_mut().insert(url.clone()) {
                        let trusted = Trusted::new(self);
                        let sender = window.register_image_cache_listener(id, move |response, cx| {
                            if !matches!(response.response, ImageResponse::MetadataLoaded(_)) {
                                SVGSVGElement::tern_subtree_changed(cx.no_gc(), trusted.root().upcast());
                            }
                        });
                        cache.add_listener(ImageLoadListener::new(sender, window.pipeline_id(), id));
                    }
                    None
                },
                _ => None,
            }
        });
        if let Some(data) = embedded {
            clone.set_string_attribute(cx, &local_name!("href"), DOMString::from(data));
        }
    }

    fn process_use_elements(&self, cx: &mut JSContext, root_node: &Node) {
        for node in root_node.traverse_preorder(ShadowIncluding::No) {
            if let Some(element) = node.downcast::<Element>() &&
                element.local_name() == &local_name!("use")
            {
                self.process_single_use_element(cx, element, root_node)
            }
        }
    }

    fn process_single_use_element(
        &self,
        cx: &mut JSContext,
        use_element: &Element,
        root_node: &Node,
    ) {
        let href = use_element.get_string_attribute(&local_name!("href"));
        let Some(id_string) = href.str().strip_prefix("#").map(DOMString::from) else {
            return;
        };

        let document = self.upcast::<Node>().owner_doc();
        let Some(referenced_element) = document.GetElementById(cx, id_string) else {
            return;
        };
        let referenced_node = referenced_element.upcast::<Node>();

        // Don't use this node if it doesn't have an `<svg>` ancestor.
        if !referenced_node
            .inclusive_ancestors_unrooted(cx.no_gc(), ShadowIncluding::No)
            .any(|ancestor| ancestor.is::<SVGSVGElement>())
        {
            return;
        };

        // Don't use this node if it already exists within the same `<svg>` element.
        if referenced_node
            .inclusive_ancestors_unrooted(cx.no_gc(), ShadowIncluding::No)
            .any(|ancestor| *ancestor == self.upcast())
        {
            return;
        };

        let cloned_node = Node::clone(
            cx,
            referenced_node,
            None,
            CloneChildrenFlag::CloneChildren,
            None,
        );
        let _ = root_node.AppendChild(cx, &cloned_node);
    }

    /// Forget every snapshot (the element left the document).
    fn tern_drop_snapshots(&self, no_gc: &NoGC) {
        let latest = self.cached_serialized_data_url.borrow_mut().take();
        let mut urls = std::mem::take(&mut *self.tern_previous.borrow_mut());
        urls.extend(latest.and_then(Result::ok));
        for url in urls {
            self.tern_evict(&url);
        }
        self.tern_stale.store(false, Ordering::Relaxed);
        self.tern_serialized_at.set(None);
        self.upcast::<Node>().dirty(no_gc, NodeDamage::Other);
    }
}

fn tern_png_data_url(image: &RasterImage) -> Option<String> {
    let frame = image.first_frame();
    let format = match image.format {
        PixelFormat::RGBA8 => SnapshotPixelFormat::RGBA,
        PixelFormat::BGRA8 => SnapshotPixelFormat::BGRA,
        _ => return None,
    };
    let mut snapshot = Snapshot::from_vec(
        Size2D::new(frame.width, frame.height),
        format,
        SnapshotAlphaMode::Transparent { premultiplied: true },
        frame.bytes.to_vec(),
    );
    let mut png = Vec::new();
    snapshot.encode_for_mime_type(&EncodedImageType::Png, None, &mut png).ok()?;
    Some(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png)
    ))
}

/// Tern patch: the computed paint of an `<svg>` root that its serialization depends on.
fn tern_paint_signature(style: &style::properties::ComputedValues) -> String {
    use style_traits::ToCss;
    let svg = style.get_inherited_svg();
    format!(
        "{}|{}|{}",
        style.get_inherited_text().color.to_css_string(),
        svg.fill.to_css_string(),
        svg.stroke.to_css_string()
    )
}

impl<'dom> LayoutDom<'dom, SVGSVGElement> {
    pub(crate) fn data(self) -> SVGElementData<'dom> {
        let svg_id = self.unsafe_get().uuid;
        // Tern patch: a cached serialization made with other computed paint is stale; report
        // no source so layout asks script to serialize again.
        let stale = self.unsafe_get().cached_serialized_data_url.borrow().is_some() &&
            self.upcast::<Element>().style_data().is_some_and(|data| {
                let current = tern_paint_signature(data.element_data.borrow().styles.primary());
                *self.unsafe_get().tern_paint_signature.borrow() != current
            });
        let stale = stale || self.unsafe_get().tern_stale.load(Ordering::Relaxed);
        let element = self.upcast::<Element>();
        let width = element.get_attr_for_layout(&ns!(), &local_name!("width"));
        let height = element.get_attr_for_layout(&ns!(), &local_name!("height"));
        let view_box = element.get_attr_for_layout(&ns!(), &local_name!("viewBox"));
        SVGElementData {
            source: self.unsafe_get().cached_serialized_data_url.borrow().clone(),
            tern_previous: self.unsafe_get().tern_previous.borrow().clone(),
            tern_stale: stale,
            width,
            height,
            view_box,
            svg_id,
        }
    }
}

impl VirtualMethods for SVGSVGElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGGraphicsElement>() as &dyn VirtualMethods)
    }

    fn attribute_mutated(
        &self,
        cx: &mut js::context::JSContext,
        attr: AttrRef<'_>,
        mutation: AttributeMutation,
    ) {
        self.super_type()
            .unwrap()
            .attribute_mutated(cx, attr, mutation);

        SVGSVGElement::tern_subtree_changed(cx.no_gc(), self.upcast());
    }

    fn attribute_affects_presentational_hints(&self, attr: AttrRef<'_>) -> bool {
        match attr.local_name() {
            &local_name!("width") | &local_name!("height") => true,
            _ => self
                .super_type()
                .unwrap()
                .attribute_affects_presentational_hints(attr),
        }
    }

    fn parse_plain_attribute(&self, name: &LocalName, value: DOMString) -> AttrValue {
        match *name {
            local_name!("width") | local_name!("height") => {
                let value = &value.str();
                let parser = &mut Parser::new(value);
                let doc = self.owner_document();
                let url = doc.url().into_url().into();
                let context = ParserContext::new(
                    Origin::Author,
                    &url,
                    None,
                    ParsingMode::ALLOW_UNITLESS_LENGTH,
                    doc.quirks_mode(),
                    /* namespaces = */ Default::default(),
                    None,
                    None,
                    /* attr_taint = */ Default::default(),
                );
                let val = LengthPercentage::parse_quirky(
                    &context,
                    parser,
                    style::values::specified::AllowQuirks::Always,
                );
                AttrValue::LengthPercentage(value.to_string(), val.ok())
            },
            _ => self
                .super_type()
                .unwrap()
                .parse_plain_attribute(name, value),
        }
    }

    fn children_changed(&self, cx: &mut JSContext, mutation: &ChildrenMutation) {
        if let Some(super_type) = self.super_type() {
            super_type.children_changed(cx, mutation);
        }

        SVGSVGElement::tern_subtree_changed(cx.no_gc(), self.upcast());
    }

    fn unbind_from_tree(&self, cx: &mut js::context::JSContext, context: &UnbindContext<'_>) {
        if let Some(s) = self.super_type() {
            s.unbind_from_tree(cx, context);
        }

        self.tern_drop_snapshots(cx.no_gc());
    }
}
