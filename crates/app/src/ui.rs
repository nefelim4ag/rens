//! Small elements that follow the look of Freelens.

use gpui_kit::prelude::*;
use gpui_kit::*;

/// Freelens draws icons at these sizes.
pub const ICON: f32 = 21.;
pub const ICON_SMALL: f32 = 18.;
pub const ICON_SMALLEST: f32 = 16.;

/// A glyph of the Material Icons font by its ligature name. It takes the colour of its text.
pub fn material(name: &'static str, size: f32) -> Div {
    div()
        .flex_none()
        .size(px(size))
        .overflow_hidden()
        .font_family("Material Icons")
        .font_weight(FontWeight::NORMAL)
        .text_size(px(size))
        .line_height(px(size))
        .child(name)
}

/// One of the SVG icons of Freelens, from `assets/icons`.
pub fn svg_icon(name: &'static str, size: f32) -> Svg {
    svg().flex_none().size(px(size)).path(SharedString::from(format!("icons/{name}.svg")))
}

/// The square checkbox of the Freelens lists.
pub fn checkbox(checked: bool, color: Hsla) -> Div {
    div().text_color(color).child(material(
        if checked { "check_box" } else { "check_box_outline_blank" },
        ICON_SMALL,
    ))
}
