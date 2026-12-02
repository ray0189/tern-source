/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::{Arc, Mutex};

use app_units::Au;
use fonts::{
    FallbackFontSelectionOptions, FontContext, FontDescriptor, FontFamilyDescriptor, FontIdentifier,
    FontRef, FontSearchScope, fallback_font_families,
};
use net_traits::image_cache::FontResolver;
use resvg::usvg::{Font, FontFamily, FontStretch, FontStyle, fontdb};
use rustc_hash::FxHashMap;
use style::computed_values::font_optical_sizing::T as FontOpticalSizing;
use style::properties::longhands::font_variant_caps::computed_value::T as FontVariantCaps;
use style::values::computed::font::{
    FamilyName, FontFamilyNameSyntax, GenericFontFamily, SingleFontFamily,
};
use style::values::computed::{
    FontStyle as ServoFontStyle, FontSynthesis, FontWeight, FontWidth as ServoFontWidth,
};
use webrender_api::FontVariation;

type FontData = Arc<dyn AsRef<[u8]> + Sync + Send>;

/// Used to dynamically query fonts used in SVGs and insert them into the fontDB used when rasterizing.
#[derive(MallocSizeOf)]
pub struct SvgFontResolver {
    /// Tern patch: font data by font. usvg hands out a fresh copy of the (empty) database for
    /// every document, so `fontdb::ID`s cannot be kept: text vanished from every SVG parsed
    /// after the first one that used a font.
    #[ignore_malloc_size_of = "shared font data"]
    data_cache: Mutex<FxHashMap<FontIdentifier, FontData>>,
    #[conditional_malloc_size_of]
    context: Arc<FontContext>,
}

impl SvgFontResolver {
    pub(crate) fn new(context: Arc<FontContext>) -> Self {
        Self {
            data_cache: Mutex::new(FxHashMap::default()),
            context,
        }
    }

    /// The face of `font` in `database`, added to it if needed.
    fn face(&self, font: &FontRef, database: &mut Arc<fontdb::Database>) -> Option<fontdb::ID> {
        let data_and_index = font.font_data_and_index().ok()?;
        let index = data_and_index.index as usize;
        if !has_readable_outlines(data_and_index.data.as_ref(), index) {
            return None;
        }
        let data = self
            .data_cache
            .lock()
            .unwrap()
            .entry((*font.identifier()).clone())
            .or_insert_with(|| Arc::new(data_and_index.data.clone()))
            .clone();
        let present = database.faces().find(|face| {
            face.index as usize == index &&
                matches!(&face.source, fontdb::Source::Binary(source) if Arc::ptr_eq(source, &data))
        });
        if let Some(face) = present {
            return Some(face.id);
        }
        Arc::make_mut(database)
            .load_font_source(fontdb::Source::Binary(data))
            .get(index)
            .copied()
    }

    /// Insert the font into the database in [`SvgFontResolver`] and into the cache.
    fn insert_into_database(
        &self,
        font: &Font,
        database: &mut Arc<fontdb::Database>,
    ) -> Option<fontdb::ID> {
        let font_descriptor = font_to_fontdescriptor(font);

        // Tern patch: Arial as the last resort; text in a family that cannot be used here must
        // not disappear.
        let last_resort = FontFamily::Named("Arial".into());
        for family in font.families().iter().chain(std::iter::once(&last_resort)) {
            let family_descriptor = FontFamilyDescriptor::new(
                fontfamily_to_singlefontfamily(family),
                FontSearchScope::Any,
            );

            let Some(font_template) = self
                .context
                .matching_templates(&font_descriptor, &family_descriptor)
                .into_iter()
                .next()
            else {
                log::debug!(
                    "Cannot find matching font_template from font {font:?}, font-descriptor {font_descriptor:?}, family_descriptor: {family_descriptor:?} for this family {family:?}"
                );
                continue;
            };

            let Some(font_ref) = self.context.font(font_template, &font_descriptor) else {
                continue;
            };

            if let Some(id) = self.face(&font_ref, database) {
                return Some(id);
            }
        }

        None
    }
}

/// Tern patch: whether the font has glyph outlines the rasterizer understands. Several macOS
/// system fonts (Helvetica, SF) only have Apple's `hvgl` outlines, and would draw nothing.
fn has_readable_outlines(data: &[u8], index: usize) -> bool {
    let u32_at = |offset: usize| {
        let bytes = data.get(offset..offset.checked_add(4)?)?;
        Some(u32::from_be_bytes(bytes.try_into().ok()?) as usize)
    };
    let check = || {
        let face = if data.get(..4)? == b"ttcf" {
            u32_at(12 + index.checked_mul(4)?)?
        } else {
            0
        };
        let tables = data.get(face.checked_add(4)?..face.checked_add(6)?)?;
        let tables = u16::from_be_bytes(tables.try_into().ok()?) as usize;
        Some((0..tables).any(|i| {
            let record = face + 12 + i * 16;
            matches!(data.get(record..record + 4), Some(b"glyf" | b"CFF " | b"CFF2"))
        }))
    };
    check().unwrap_or(false)
}

fn font_to_fontdescriptor(font: &Font) -> FontDescriptor {
    let style = match font.style() {
        FontStyle::Normal => ServoFontStyle::normal(),
        FontStyle::Italic => ServoFontStyle::ITALIC,
        FontStyle::Oblique => ServoFontStyle::OBLIQUE,
    };

    let width = match font.stretch() {
        FontStretch::UltraCondensed => ServoFontWidth::ULTRA_CONDENSED,
        FontStretch::ExtraCondensed => ServoFontWidth::EXTRA_CONDENSED,
        FontStretch::Condensed => ServoFontWidth::CONDENSED,
        FontStretch::SemiCondensed => ServoFontWidth::SEMI_CONDENSED,
        FontStretch::Normal => ServoFontWidth::NORMAL,
        FontStretch::SemiExpanded => ServoFontWidth::SEMI_EXPANDED,
        FontStretch::Expanded => ServoFontWidth::EXPANDED,
        FontStretch::ExtraExpanded => ServoFontWidth::EXTRA_EXPANDED,
        FontStretch::UltraExpanded => ServoFontWidth::ULTRA_EXPANDED,
    };

    let variation_settings = font
        .variations()
        .iter()
        .map(|variation| FontVariation {
            tag: u32::from_be_bytes(variation.tag),
            value: variation.value,
        })
        .collect();

    FontDescriptor {
        weight: FontWeight::from_float(font.weight() as f32),
        width,
        style,
        variant: FontVariantCaps::Normal,
        pt_size: Au::from_px(16),
        variation_settings,
        synthesis_weight: FontSynthesis::Auto,
        optical_sizing: FontOpticalSizing::Auto,
    }
}

fn fallback_descriptor() -> FontDescriptor {
    FontDescriptor {
        weight: FontWeight::normal(),
        width: ServoFontWidth::hundred(),
        style: ServoFontStyle::normal(),
        variant: FontVariantCaps::Normal,
        pt_size: Au::from_px(16),
        variation_settings: vec![],
        synthesis_weight: FontSynthesis::Auto,
        optical_sizing: FontOpticalSizing::Auto,
    }
}

fn fontfamily_to_singlefontfamily(family: &FontFamily) -> SingleFontFamily {
    match family {
        FontFamily::Serif => SingleFontFamily::Generic(GenericFontFamily::Serif),
        FontFamily::SansSerif => SingleFontFamily::Generic(GenericFontFamily::SansSerif),
        FontFamily::Cursive => SingleFontFamily::Generic(GenericFontFamily::Cursive),
        FontFamily::Fantasy => SingleFontFamily::Generic(GenericFontFamily::Fantasy),
        FontFamily::Monospace => SingleFontFamily::Generic(GenericFontFamily::Monospace),
        FontFamily::Named(name) => SingleFontFamily::FamilyName(FamilyName {
            name: name.as_str().into(),
            syntax: FontFamilyNameSyntax::Quoted,
        }),
    }
}

impl FontResolver for SvgFontResolver {
    fn resolve(&self, font: &Font, database: &mut Arc<fontdb::Database>) -> Option<fontdb::ID> {
        self.insert_into_database(font, database)
    }

    fn resolve_fallback(
        &self,
        character: char,
        excluded: &[fontdb::ID],
        database: &mut Arc<fontdb::Database>,
    ) -> Option<fontdb::ID> {
        let fallback_options = FallbackFontSelectionOptions::new(
            character,
            None,
            icu_locale_core::subtags::Language::UNKNOWN,
        );
        for family in fallback_font_families(fallback_options) {
            let family = FontFamilyDescriptor::new(
                SingleFontFamily::FamilyName(FamilyName {
                    name: family.into(),
                    syntax: FontFamilyNameSyntax::Quoted,
                }),
                FontSearchScope::Any,
            );
            let fallback_descriptor = fallback_descriptor();

            let font_templates = self
                .context
                .matching_templates(&fallback_descriptor, &family);

            for font_template in font_templates {
                let Some(font_ref) = self.context.font(font_template, &fallback_descriptor) else {
                    continue;
                };
                if !font_ref.has_glyph_for(character) {
                    continue;
                }

                let Some(id) = self.face(&font_ref, database) else {
                    continue;
                };
                if excluded.contains(&id) {
                    continue;
                }

                return Some(id);
            }
        }
        None
    }
}
