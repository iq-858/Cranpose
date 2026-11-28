use std::{rc::Rc, sync::Arc};

use cranpose_render_common::{
    layer_paint::LayerPaint, text_fonts::TextFonts, text_raster::GlyphInk,
};
use cranpose_ui::{PreparedTextLayout, TextStyle};
use cranpose_ui_graphics::{Color, Rect};

use crate::scene::{RasterScene, TextDraw, TextSpec};

// `text` in `style` laid out with the fonts a renderer without app fonts
// hands its app, up to `width`.
pub(crate) fn laid_out(text: &str, style: &TextStyle, width: f32) -> Rc<PreparedTextLayout> {
    cranpose_ui::AppContext::new().enter(|| {
        cranpose_ui::text::set_text_fonts(TextFonts::from_fonts_or_default(&[]).resolver());
        cranpose_ui::text::prepare_text_layout(
            &cranpose_ui::text::AnnotatedString::from(text),
            style,
            Default::default(),
            Some(width),
        )
    })
}

// A draw of `text` in `style` at `font_size` pixels, laid out in `rect`.
pub(crate) fn text_draw(
    rect: Rect,
    text: &str,
    style: TextStyle,
    font_size: f32,
    color: Color,
) -> (TextDraw, cranpose_text::TextLayout) {
    let mut style = style;
    style.span_style.font_size = cranpose_ui::text::TextUnit::Sp(font_size);
    let prepared = laid_out(text, &style, rect.width);
    (
        TextDraw {
            rect,
            snap_anchor: None,
            text: prepared.render_text(),
            ink: GlyphInk::Painted,
            color,
            layer_paint: LayerPaint::NONE,
            text_style: Arc::new(style),
            scale: 1.0,
            clip: None,
        },
        prepared.layout.clone(),
    )
}

pub(crate) fn push_text_draw(
    scene: &mut RasterScene,
    (draw, layout): (TextDraw, cranpose_text::TextLayout),
) {
    scene.push_text(TextSpec {
        rect: draw.rect,
        snap_anchor: draw.snap_anchor,
        text: &draw.text,
        layout: &layout,
        ink: draw.ink,
        color: draw.color,
        layer_paint: &draw.layer_paint,
        text_style: &draw.text_style,
        scale: draw.scale,
        clip: draw.clip,
    });
}
