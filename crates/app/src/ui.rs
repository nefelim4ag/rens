//! Small elements that follow the look of Freelens.

use std::sync::atomic::{AtomicU32, Ordering};

use gpui_kit::component::Icon;
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::prelude::*;
use gpui_kit::*;

/// Freelens draws icons at these sizes.
/// The zoom of all windows in percent. GPUI scales only sizes in rem, so `px` of this module scales the others.
static ZOOM: AtomicU32 = AtomicU32::new(100);

pub fn set_zoom(percent: u32) {
    ZOOM.store(percent, Ordering::Relaxed);
}

fn zoom() -> f32 {
    ZOOM.load(Ordering::Relaxed) as f32 / 100.
}

/// A size of the design on the screen.
pub fn px(size: f32) -> Pixels {
    gpui_kit::px(size * zoom())
}

/// A size on the screen as it is stored.
pub fn unzoomed(size: Pixels) -> f32 {
    f32::from(size) / zoom()
}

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

/// A checkbox with a label. The caller adds the click.
pub fn check(id: &'static str, label: &'static str, checked: bool, cx: &App) -> Stateful<Div> {
    let color = crate::theme::pal(cx).text_color_primary;
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .cursor_pointer()
        .role(Role::CheckBox)
        .aria_label(label)
        .child(checkbox(checked, color))
        .child(label)
}

/// An icon that acts on a click.
pub fn icon_button(id: impl Into<ElementId>, name: &'static str, tip: &'static str, size: f32, cx: &App) -> Stateful<Div> {
    let hover = crate::theme::pal(cx).text_color_accent;
    div()
        .id(id)
        .flex_none()
        .cursor_pointer()
        .role(Role::Button)
        .aria_label(tip)
        .hover(move |s| s.text_color(hover))
        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx))
        .child(material(name, size))
}

/// A line of a menu with one of `assets/icons`.
pub fn menu_item(icon: &str, title: impl Into<SharedString>) -> PopupMenuItem {
    PopupMenuItem::new(title).icon(drawing(icon))
}

/// One of the SVG icons of Freelens as an icon of GPUI Kit.
pub fn drawing(name: &str) -> Icon {
    Icon::default().path(format!("icons/{name}.svg"))
}

/// A Material icon, or a drawing that the font does not have.
pub fn glyph(icon: &'static str, size: f32) -> AnyElement {
    if ["ssh", "install"].contains(&icon) { drawing(icon).size(px(size)).into_any_element() } else { material(icon, size).into_any_element() }
}

/// The square with the initials of a cluster.
pub fn avatar(name: &str, short: Option<&str>, size: f32) -> Div {
    let initials = short.filter(|s| !s.is_empty()).map_or_else(|| initials(name), ToOwned::to_owned);
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded(px(if size > 30. { 6. } else { 4. }))
        .bg(seeded_color(&format!("{name}-local")))
        .text_color(white())
        .text_size(px(if size > 30. { 14. } else { 10. }))
        .child(initials.to_uppercase())
}

/// The first letters of up to three words, or the first two letters of one word.
fn initials(name: &str) -> String {
    let split = |separators: &[char]| name.split(separators).filter(|p| !p.is_empty()).collect::<Vec<_>>();
    let parts = [&[' ', '\t'][..], &['-', '_'], &['@']].iter().map(|s| split(s)).find(|p| p.len() > 1);
    match parts {
        Some(parts) => parts.iter().take(3).filter_map(|p| p.chars().next()).collect(),
        None if name.is_empty() => "??".into(),
        None => name.chars().take(2).collect(),
    }
}

/// The same name has the same colour in each run.
fn seeded_color(seed: &str) -> Hsla {
    let hash = seed.encode_utf16().fold(0x811c_9dc5_u32, |hash, unit| (hash ^ u32::from(unit)).wrapping_mul(0x0100_0193));
    gpui_kit::hsla((hash % 360) as f32 / 360., 0.6, 0.27, 1.)
}

#[cfg(test)]
mod tests {
    #[test]
    fn initials() {
        let cases = [("kind-kind", "kk"), ("prod", "pr"), ("a b c d", "abc"), ("me@host", "mh"), ("", "??"), ("-", "-"), ("ё", "ё")];
        for (name, expected) in cases {
            assert_eq!(super::initials(name), expected, "{name}");
        }
    }
}
