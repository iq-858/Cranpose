//! The items a raster scene keeps a list of, one list a kind: what pushing
//! one takes, and the item borrowed whatever its kind.

use std::sync::Arc;

use cranpose_render_common::{
    glyph_reach::{InkSpread, glyph_part},
    layer_paint::LayerPaint,
    text_raster::GlyphInk,
};
use cranpose_text::TextLayout;
use cranpose_ui::TextStyle;
use cranpose_ui_graphics::{Color, Point, Rect};

use crate::{
    draw::RenderItem,
    scene::{DrawShape, ImageDraw, ItemCounts, RasterScene, ShadowDraw, TextDraw, TextSpec},
};

// A text draw and its layout, either stored in a scene or borrowed from a push.
#[derive(Clone, Copy)]
pub(crate) enum TextRef<'a> {
    Stored(&'a TextDraw, &'a TextLayout),
    Spec(&'a TextSpec<'a>),
}

impl<'a> TextRef<'a> {
    #[inline]
    pub(crate) fn rect(self) -> Rect {
        match self {
            Self::Stored(draw, _) => draw.rect,
            Self::Spec(spec) => spec.rect,
        }
    }

    #[inline]
    pub(crate) fn snap_anchor(self) -> Option<Point> {
        match self {
            Self::Stored(draw, _) => draw.snap_anchor,
            Self::Spec(spec) => spec.snap_anchor,
        }
    }

    #[inline]
    pub(crate) fn text(self) -> &'a Arc<cranpose_ui::text::RenderString> {
        match self {
            Self::Stored(draw, _) => &draw.text,
            Self::Spec(spec) => spec.text,
        }
    }

    #[inline]
    pub(crate) fn layout(self) -> &'a TextLayout {
        match self {
            Self::Stored(_, layout) => layout,
            Self::Spec(spec) => spec.layout,
        }
    }

    #[inline]
    pub(crate) fn ink(self) -> GlyphInk {
        match self {
            Self::Stored(draw, _) => draw.ink,
            Self::Spec(spec) => spec.ink,
        }
    }

    #[inline]
    pub(crate) fn color(self) -> Color {
        match self {
            Self::Stored(draw, _) => draw.color,
            Self::Spec(spec) => spec.color,
        }
    }

    #[inline]
    pub(crate) fn layer_paint(self) -> &'a LayerPaint {
        match self {
            Self::Stored(draw, _) => &draw.layer_paint,
            Self::Spec(spec) => spec.layer_paint,
        }
    }

    #[inline]
    pub(crate) fn text_style(self) -> &'a Arc<TextStyle> {
        match self {
            Self::Stored(draw, _) => &draw.text_style,
            Self::Spec(spec) => spec.text_style,
        }
    }

    #[inline]
    pub(crate) fn scale(self) -> f32 {
        match self {
            Self::Stored(draw, _) => draw.scale,
            Self::Spec(spec) => spec.scale,
        }
    }

    #[inline]
    pub(crate) fn clip(self) -> Option<Rect> {
        match self {
            Self::Stored(draw, _) => draw.clip,
            Self::Spec(spec) => spec.clip,
        }
    }

    pub(crate) fn glyph_reach(self, rect: Rect) -> Rect {
        let layout = self.layout();
        let spread = InkSpread::of_text(self.text_style(), self.text().span_styles(), layout);
        glyph_part(rect, layout, self.scale(), spread)
    }
}

// An item of a scene, borrowed from its list.
#[derive(Clone, Copy)]
pub(crate) enum ItemRef<'a> {
    Shape(&'a DrawShape),
    Image(&'a ImageDraw),
    Text(TextRef<'a>),
    Shadow(&'a ShadowDraw),
}

pub(crate) trait SceneItem: Sized {
    // The draw order's entry for the item at `index` of this kind's list.
    fn item(index: usize) -> RenderItem;
    // The index into this kind's list that `item` stands for, when it is of
    // this kind.
    fn index_of(item: RenderItem) -> Option<usize>;
    // How many items of this kind `counts` holds.
    fn count(counts: &mut ItemCounts) -> &mut usize;
    // This kind's list in `scene`, and the scene's draw order.
    fn lists(scene: &mut RasterScene) -> (&mut Vec<Self>, &mut Vec<RenderItem>);
    // Snaps the item to the pixel grid as its layer, whose snap anchor is
    // `anchor`, lands on it.
    fn snap_to(&mut self, anchor: Point);
    fn as_ref(&self) -> ItemRef<'_>;
    // Puts the item in place of `old`, which drops.
    fn take_place(self, old: &mut Self);
}

// An assignment would also copy the new item aside while the old one drops;
// a replace moves out of the old item only the fields its drop reads.
fn replace<T>(item: T, old: &mut T) {
    drop(std::mem::replace(old, item));
}

macro_rules! scene_item {
    ($item:ident, $variant:ident, $list:ident) => {
        scene_item!($item, $variant, $list, replace);
    };
    ($item:ident, $variant:ident, $list:ident, $take_place:path) => {
        impl SceneItem for $item {
            fn item(index: usize) -> RenderItem {
                RenderItem::$variant(index)
            }

            fn index_of(item: RenderItem) -> Option<usize> {
                match item {
                    RenderItem::$variant(index) => Some(index),
                    _ => None,
                }
            }

            fn count(counts: &mut ItemCounts) -> &mut usize {
                &mut counts.$list
            }

            fn lists(scene: &mut RasterScene) -> (&mut Vec<Self>, &mut Vec<RenderItem>) {
                (&mut scene.$list, &mut scene.order)
            }

            fn snap_to(&mut self, anchor: Point) {
                self.snap_anchor = Some(anchor);
            }

            fn as_ref(&self) -> ItemRef<'_> {
                ItemRef::$variant(self)
            }

            fn take_place(self, old: &mut Self) {
                $take_place(self, old);
            }
        }
    };
}

scene_item!(DrawShape, Shape, shapes, DrawShape::take_place);
scene_item!(ImageDraw, Image, images);
scene_item!(ShadowDraw, Shadow, shadows);
