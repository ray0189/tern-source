/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use app_units::Au;
use euclid::{Size2D, Vector2D};
use style::computed_values::background_attachment::SingleComputedValue as BackgroundAttachment;
use style::computed_values::background_blend_mode::SingleComputedValue as BackgroundBlendMode;
use style::computed_values::background_clip::single_value::T as Clip;
use style::computed_values::background_origin::single_value::T as Origin;
use style::properties::ComputedValues;
use style::values::computed::LengthPercentage;
use style::values::computed::background::BackgroundSize as Size;
use style::values::specified::background::{
    BackgroundRepeat as RepeatXY, BackgroundRepeatKeyword as Repeat,
};
use webrender_api::{self as wr, units};
use wr::ClipChainId;

use crate::display_list::{DisplayListBuilder, TraversalState};
use crate::replaced::NaturalSizes;

pub(super) struct BackgroundLayer {
    pub common: wr::CommonItemProperties,
    pub bounds: units::LayoutRect,
    pub tile_size: units::LayoutSize,
    pub tile_spacing: units::LayoutSize,
    pub repeat: bool,
    pub blend_mode: BackgroundBlendMode,
}

#[derive(Debug)]
struct Layout1DResult {
    repeat: bool,
    bounds_origin: f32,
    bounds_size: f32,
    tile_spacing: f32,
}

pub(crate) fn get_cyclic<T>(values: &[T], layer_index: usize) -> &T {
    &values[layer_index % values.len()]
}

pub(super) struct BackgroundPainter<'a> {
    pub style: &'a ComputedValues,
    pub positioning_area_override: Option<units::LayoutRect>,
    pub painting_area_override: Option<units::LayoutRect>,
}

impl<'a> BackgroundPainter<'a> {
    /// Get the painting area for this background, which is the actual rectangle in the
    /// current coordinate system that the background will be painted.
    pub(super) fn painting_area(
        &self,
        fragment_builder: &'a super::BuilderForBoxFragment,
        builder: &mut super::DisplayListBuilder,
        layer_index: usize,
    ) -> units::LayoutRect {
        let fb = fragment_builder;
        if let Some(painting_area_override) = self.painting_area_override.as_ref() {
            return *painting_area_override;
        }
        if self.positioning_area_override.is_some() {
            return fb.border_rect;
        }

        let background = self.style.get_background();
        if &BackgroundAttachment::Fixed ==
            get_cyclic(&background.background_attachment.0, layer_index)
        {
            return builder.paint_info.viewport_details.layout_size().into();
        }

        match get_cyclic(&background.background_clip.0, layer_index) {
            Clip::ContentBox => *fragment_builder.content_rect(),
            Clip::PaddingBox => *fragment_builder.padding_rect(),
            Clip::BorderBox | Clip::BorderArea | Clip::Text => fragment_builder.border_rect,
        }
    }

    fn clip(
        &self,
        fragment_builder: &'a super::BuilderForBoxFragment,
        builder: &mut DisplayListBuilder,
        state: &TraversalState,
        layer_index: usize,
    ) -> Option<ClipChainId> {
        if self.painting_area_override.is_some() {
            return None;
        }

        if self.positioning_area_override.is_some() {
            return fragment_builder.border_edge_clip(builder, state, false);
        }

        // The 'backgound-clip' property maps directly to `clip_rect` in `CommonItemProperties`:
        let background = self.style.get_background();
        let force_clip_creation = get_cyclic(&background.background_attachment.0, layer_index) ==
            &BackgroundAttachment::Fixed;
        match get_cyclic(&background.background_clip.0, layer_index) {
            Clip::ContentBox => {
                fragment_builder.content_edge_clip(builder, state, force_clip_creation)
            },
            Clip::PaddingBox => {
                fragment_builder.padding_edge_clip(builder, state, force_clip_creation)
            },
            Clip::BorderBox => {
                fragment_builder.border_edge_clip(builder, state, force_clip_creation)
            },
            Clip::BorderArea | Clip::Text => unreachable!("Should be disabled behind a pref"),
        }
    }

    /// Get the [`wr::CommonItemProperties`] for this background. This includes any clipping
    /// established by border radii as well as special clipping and spatial node assignment
    /// necessary for `background-attachment`.
    pub(super) fn common_properties(
        &self,
        fragment_builder: &'a super::BuilderForBoxFragment,
        builder: &mut super::DisplayListBuilder,
        state: &TraversalState,
        layer_index: usize,
        painting_area: units::LayoutRect,
    ) -> wr::CommonItemProperties {
        let clip = self.clip(fragment_builder, builder, state, layer_index);
        let style = fragment_builder.fragment.style();
        let mut common = builder.common_properties(state, painting_area, style);
        if let Some(clip_chain_id) = clip {
            common.clip_chain_id = clip_chain_id;
        }
        if &BackgroundAttachment::Fixed ==
            get_cyclic(&style.get_background().background_attachment.0, layer_index)
        {
            common.spatial_id = builder.spatial_id(builder.current_reference_frame_scroll_node_id);
        }
        common
    }

    /// Get the positioning area of the background which is the rectangle that defines where
    /// the origin of the background content is, regardless of where the background is actual
    /// painted.
    pub(super) fn positioning_area(
        &self,
        fragment_builder: &'a super::BuilderForBoxFragment,
        builder: &mut super::DisplayListBuilder,
        layer_index: usize,
    ) -> units::LayoutRect {
        if let Some(positioning_area_override) = self.positioning_area_override {
            return positioning_area_override;
        }

        match get_cyclic(
            &self.style.get_background().background_attachment.0,
            layer_index,
        ) {
            BackgroundAttachment::Scroll => match get_cyclic(
                &self.style.get_background().background_origin.0,
                layer_index,
            ) {
                Origin::ContentBox => *fragment_builder.content_rect(),
                Origin::PaddingBox => *fragment_builder.padding_rect(),
                Origin::BorderBox => fragment_builder.border_rect,
            },
            BackgroundAttachment::Fixed => builder.paint_info.viewport_details.layout_size().into(),
        }
    }
}

pub(super) fn layout_layer(
    fragment_builder: &super::BuilderForBoxFragment,
    painter: &BackgroundPainter,
    builder: &mut DisplayListBuilder,
    state: &TraversalState,
    layer_index: usize,
    natural_sizes: NaturalSizes,
) -> Option<BackgroundLayer> {
    let painting_area = painter.painting_area(fragment_builder, builder, layer_index);
    let positioning_area = painter.positioning_area(fragment_builder, builder, layer_index);
    let common =
        painter.common_properties(fragment_builder, builder, state, layer_index, painting_area);

    // https://drafts.csswg.org/css-backgrounds/#background-size
    enum ContainOrCover {
        Contain,
        Cover,
    }
    let size_contain_or_cover = |background_size| {
        let mut tile_size = positioning_area.size();
        if let Some(natural_ratio) = natural_sizes.ratio {
            let positioning_ratio = positioning_area.size().width / positioning_area.size().height;
            // Whether the tile width (as opposed to height)
            // is scaled to that of the positioning area
            let fit_width = match background_size {
                ContainOrCover::Contain => positioning_ratio <= natural_ratio,
                ContainOrCover::Cover => positioning_ratio > natural_ratio,
            };
            // The other dimension needs to be adjusted
            if fit_width {
                tile_size.height = tile_size.width / natural_ratio
            } else {
                tile_size.width = tile_size.height * natural_ratio
            }
        }
        tile_size
    };

    let b = painter.style.get_background();
    let mut tile_size = match get_cyclic(&b.background_size.0, layer_index) {
        Size::Contain => size_contain_or_cover(ContainOrCover::Contain),
        Size::Cover => size_contain_or_cover(ContainOrCover::Cover),
        Size::ExplicitSize { width, height } => {
            let mut width = width.non_auto().map(|lp| {
                lp.0.to_used_value(Au::from_f32_px(positioning_area.size().width))
            });
            let mut height = height.non_auto().map(|lp| {
                lp.0.to_used_value(Au::from_f32_px(positioning_area.size().height))
            });

            if width.is_none() && height.is_none() {
                // Both computed values are 'auto':
                // use natural sizes, treating missing width or height as 'auto'
                width = natural_sizes.width;
                height = natural_sizes.height;
            }

            match (width, height) {
                (Some(w), Some(h)) => units::LayoutSize::new(w.to_f32_px(), h.to_f32_px()),
                (Some(w), None) => {
                    let h = if let Some(natural_ratio) = natural_sizes.ratio {
                        w.scale_by(1.0 / natural_ratio)
                    } else if let Some(natural_height) = natural_sizes.height {
                        natural_height
                    } else {
                        // Treated as 100%
                        Au::from_f32_px(positioning_area.size().height)
                    };
                    units::LayoutSize::new(w.to_f32_px(), h.to_f32_px())
                },
                (None, Some(h)) => {
                    let w = if let Some(natural_ratio) = natural_sizes.ratio {
                        h.scale_by(natural_ratio)
                    } else if let Some(natural_width) = natural_sizes.width {
                        natural_width
                    } else {
                        // Treated as 100%
                        Au::from_f32_px(positioning_area.size().width)
                    };
                    units::LayoutSize::new(w.to_f32_px(), h.to_f32_px())
                },
                // Both comptued values were 'auto', and neither natural size is present
                (None, None) => size_contain_or_cover(ContainOrCover::Contain),
            }
        },
    };

    if tile_size.width == 0.0 || tile_size.height == 0.0 {
        return None;
    }

    let RepeatXY(repeat_x, repeat_y) = *get_cyclic(&b.background_repeat.0, layer_index);
    let result_x = layout_1d(
        &mut tile_size.width,
        repeat_x,
        get_cyclic(&b.background_position_x.0, layer_index),
        painting_area.min.x - positioning_area.min.x,
        painting_area.size().width,
        positioning_area.size().width,
    );
    let result_y = layout_1d(
        &mut tile_size.height,
        repeat_y,
        get_cyclic(&b.background_position_y.0, layer_index),
        painting_area.min.y - positioning_area.min.y,
        painting_area.size().height,
        positioning_area.size().height,
    );
    let bounds = units::LayoutRect::from_origin_and_size(
        positioning_area.min + Vector2D::new(result_x.bounds_origin, result_y.bounds_origin),
        Size2D::new(result_x.bounds_size, result_y.bounds_size),
    );
    let tile_spacing = units::LayoutSize::new(result_x.tile_spacing, result_y.tile_spacing);

    let blend_mode = *get_cyclic(&b.background_blend_mode.0, layer_index);
    Some(BackgroundLayer {
        common,
        bounds,
        tile_size,
        tile_spacing,
        repeat: result_x.repeat || result_y.repeat,
        blend_mode,
    })
}

/// Abstract over the horizontal or vertical dimension
/// Coordinates (0, 0) for the purpose of this function are the positioning area’s origin.
fn layout_1d(
    tile_size: &mut f32,
    mut repeat: Repeat,
    position: &LengthPercentage,
    painting_area_origin: f32,
    painting_area_size: f32,
    positioning_area_size: f32,
) -> Layout1DResult {
    // https://drafts.csswg.org/css-backgrounds/#background-repeat
    // > If background-repeat is round for one (or both) dimensions, there is a second step.
    // > The UA must scale the image in that dimension (or both dimensions) so that it fits
    // > a whole number of times in the background positioning area. In the case of the
    // > width (height is analogous):
    // >
    // > | If X ≠ 0 is the width of the image after step one and W is the width of the
    // > | background positioning area, then the rounded width X' = W / round(W / X) where
    // > | round() is a function that returns the nearest natural number (integer greater than
    // > | zero).
    if let Repeat::Round = repeat {
        let round = |number: f32| number.round().max(1.0);
        if positioning_area_size != 0.0 {
            *tile_size = positioning_area_size / round(positioning_area_size / *tile_size);
        }
    }
    // https://drafts.csswg.org/css-backgrounds/#background-position
    let mut position = position
        .to_used_value(Au::from_f32_px(positioning_area_size - *tile_size))
        .to_f32_px();
    let mut tile_spacing = 0.0;
    // https://drafts.csswg.org/css-backgrounds/#background-repeat
    if let Repeat::Space = repeat {
        // The most entire tiles we can fit
        let tile_count = (positioning_area_size / *tile_size).floor();
        if tile_count >= 2.0 {
            position = 0.0;
            // Make the outsides of the first and last of that many tiles
            // touch the edges of the positioning area:
            let total_space = positioning_area_size - *tile_size * tile_count;
            let spaces_count = tile_count - 1.0;
            tile_spacing = total_space / spaces_count;
        } else {
            repeat = Repeat::NoRepeat
        }
    }
    match repeat {
        Repeat::Repeat | Repeat::Round | Repeat::Space => {
            // WebRender’s `RepeatingImageDisplayItem` contains a `bounds` rectangle and:
            //
            // * The tiling is clipped to the intersection of `clip_rect` and `bounds`
            // * The origin (top-left corner) of `bounds` is the position
            //   of the “first” (top-left-most) tile.
            //
            // In the general case that first tile is not the one that is positioned by
            // `background-position`.
            // We want it to be the top-left-most tile that intersects with `clip_rect`.
            // We find it by offsetting by a whole number of strides,
            // then compute `bounds` such that:
            //
            // * Its bottom-right is the bottom-right of `clip_rect`
            // * Its top-left is the top-left of first tile.
            let tile_stride = *tile_size + tile_spacing;
            let offset = position - painting_area_origin;
            let bounds_origin = position - tile_stride * (offset / tile_stride).ceil();
            let bounds_end = painting_area_origin + painting_area_size;
            let bounds_size = bounds_end - bounds_origin;
            Layout1DResult {
                repeat: true,
                bounds_origin,
                bounds_size,
                tile_spacing,
            }
        },
        Repeat::NoRepeat => {
            // `RepeatingImageDisplayItem` always repeats in both dimension.
            // When we want only one of the dimensions to repeat,
            // we use the `bounds` rectangle to clip the tiling to one tile
            // in that dimension.
            Layout1DResult {
                repeat: false,
                bounds_origin: position,
                bounds_size: *tile_size,
                tile_spacing: 0.0,
            }
        },
    }
}

/// Tern patch: geometry of the first `mask-image` layer (CSS Masking 1). The mask positioning
/// area is the border box (the initial `mask-origin`); `mask-size` and `mask-position` follow
/// the same rules as their background counterparts. Returns the rectangle the mask image
/// covers. Only a single tile is produced (WebRender image masks do not tile).
pub(super) fn mask_layer_rect(
    style: &ComputedValues,
    border_rect: units::LayoutRect,
    natural_sizes: NaturalSizes,
) -> Option<units::LayoutRect> {
    let svg = style.get_svg();
    let area = border_rect.size();
    if area.width <= 0.0 || area.height <= 0.0 {
        return None;
    }
    let contain_or_cover = |cover: bool| {
        let mut tile = area;
        if let Some(ratio) = natural_sizes.ratio {
            let area_ratio = area.width / area.height;
            let fit_width = if cover { area_ratio > ratio } else { area_ratio <= ratio };
            if fit_width {
                tile.height = tile.width / ratio;
            } else {
                tile.width = tile.height * ratio;
            }
        }
        tile
    };
    let tile = match get_cyclic(&svg.mask_size.0, 0) {
        Size::Contain => contain_or_cover(false),
        Size::Cover => contain_or_cover(true),
        Size::ExplicitSize { width, height } => {
            let w = width.non_auto().map(|lp| lp.0.to_used_value(Au::from_f32_px(area.width)));
            let h = height.non_auto().map(|lp| lp.0.to_used_value(Au::from_f32_px(area.height)));
            match (w, h) {
                (Some(w), Some(h)) => units::LayoutSize::new(w.to_f32_px(), h.to_f32_px()),
                (Some(w), None) => {
                    let h = natural_sizes
                        .ratio
                        .map(|r| w.scale_by(1.0 / r))
                        .or(natural_sizes.height)
                        .unwrap_or(Au::from_f32_px(area.height));
                    units::LayoutSize::new(w.to_f32_px(), h.to_f32_px())
                },
                (None, Some(h)) => {
                    let w = natural_sizes
                        .ratio
                        .map(|r| h.scale_by(r))
                        .or(natural_sizes.width)
                        .unwrap_or(Au::from_f32_px(area.width));
                    units::LayoutSize::new(w.to_f32_px(), h.to_f32_px())
                },
                (None, None) => match (natural_sizes.width, natural_sizes.height) {
                    (Some(w), Some(h)) => units::LayoutSize::new(w.to_f32_px(), h.to_f32_px()),
                    _ => contain_or_cover(false),
                },
            }
        },
    };
    if tile.width <= 0.0 || tile.height <= 0.0 {
        return None;
    }
    let x = get_cyclic(&svg.mask_position_x.0, 0).to_used_value(Au::from_f32_px(area.width - tile.width));
    let y = get_cyclic(&svg.mask_position_y.0, 0).to_used_value(Au::from_f32_px(area.height - tile.height));
    Some(units::LayoutRect::from_origin_and_size(
        border_rect.min + Vector2D::new(x.to_f32_px(), y.to_f32_px()),
        tile,
    ))
}
