//! Small elements that follow the look of Freelens.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use gpui_kit::base::{SelectableText, TestSupportExt as _};
use gpui_kit::component::Icon;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::button::{Button, ButtonVariant};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{EditorState, TabSize};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::prelude::*;
use gpui_kit::*;
use rens_core::state::ClusterPreferences;
use rens_core::theme::Color;

use crate::store::store;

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

/// Shows that something loads. The spinner of gpui-component builds the whole view again in each frame, so a scroll stutters. This one only turns.
pub fn spinner(cx: &App) -> Svg {
    let turn = TimedTransformation::rotation(Duration::from_millis(800), Transformation::default()).with_easing(Easing::EaseInOut).with_max_fps(30.);
    svg().flex_none().size_4().path("icons/loader.svg").text_color(crate::theme::pal(cx).text_color_primary).with_timed_transformation(turn)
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

/// An icon that copies a text and shows for a few seconds that it did.
#[derive(IntoElement)]
pub struct CopyButton(pub SharedString, pub String);

impl RenderOnce for CopyButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let copied = window.use_keyed_state(self.0.clone(), cx, |_, _| None::<Task<()>>);
        let (icon, tip) = if copied.read(cx).is_some() { ("done", "Copied!") } else { ("content_copy", "Copy") };
        let text = self.1;
        icon_button(self.0, icon, tip, ICON_SMALL, cx).test_support().on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            copied.update(cx, |copied, cx| {
                *copied = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(std::time::Duration::from_secs(3)).await;
                    // The button can be gone by now.
                    _ = this.update(cx, |copied, cx| {
                        *copied = None;
                        cx.notify();
                    });
                }));
                cx.notify();
            });
        })
    }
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

/// The colours of cluster icons in Freelens.
pub const ICON_COLORS: [(&str, &str); 10] = [
    ("Red", "hsl(0, 60%, 27%)"),
    ("Orange", "hsl(25, 60%, 27%)"),
    ("Olive", "hsl(55, 60%, 27%)"),
    ("Green", "hsl(125, 60%, 27%)"),
    ("Teal", "hsl(175, 60%, 27%)"),
    ("Blue", "hsl(215, 60%, 27%)"),
    ("Indigo", "hsl(250, 60%, 27%)"),
    ("Purple", "hsl(285, 60%, 27%)"),
    ("Pink", "hsl(325, 60%, 27%)"),
    ("Gray", "hsl(0, 0%, 27%)"),
];

/// `hsl(0, 60%, 27%)` or `#rrggbb`.
pub fn css_color(text: &str) -> Option<Hsla> {
    let Some(parts) = text.strip_prefix("hsl(").and_then(|t| t.strip_suffix(')')) else { return Color::parse(text).map(crate::theme::hsla) };
    let mut parts = parts.split(',').map(|p| p.trim().trim_end_matches('%').parse::<f32>().ok());
    let (h, s, l) = (parts.next()??, parts.next()??, parts.next()??);
    Some(gpui_kit::hsla(h / 360., s / 100., l / 100., 1.))
}

/// The picture of an icon that is kept as a `data:` address.
pub fn data_picture(icon: &str) -> Option<Arc<RenderImage>> {
    thread_local! {
        static PICTURES: RefCell<HashMap<String, Option<Arc<RenderImage>>>> = RefCell::default();
    }
    let (_, data) = icon.strip_prefix("data:")?.split_once(";base64,")?;
    PICTURES.with_borrow_mut(|all| {
        if !all.contains_key(icon) {
            all.insert(icon.to_owned(), rens_core::details::decode_bytes(data).and_then(|bytes| crate::icons::small(&bytes, 128)).map(Arc::new));
        }
        all.get(icon).cloned().flatten()
    })
}

/// A round button with a colour.
pub fn swatch(title: impl Into<SharedString>, label: String, color: Hsla, is_chosen: bool, choose: impl Fn(&mut App) + 'static, cx: &App) -> AnyElement {
    let title = title.into();
    div()
        .id(title.clone())
        .size(px(26.))
        .flex_none()
        .rounded_full()
        .bg(color)
        .border_2()
        .border_color(if is_chosen { crate::theme::pal(cx).text_color_accent } else { transparent_black() })
        .cursor_pointer()
        .role(Role::RadioButton)
        .aria_label(SharedString::from(label))
        .tooltip(move |window, cx| Tooltip::new(title.clone()).build(window, cx))
        .on_click(move |_, _, cx| choose(cx))
        .test_support()
        .into_any_element()
}

/// The square with the picture or the initials of a cluster.
pub fn avatar(name: &str, settings: &ClusterPreferences, size: f32) -> Div {
    let icon = settings.icon.as_deref().unwrap_or_default();
    if let Some(picture) = data_picture(icon) {
        return div().flex_none().size(px(size)).child(img(picture).size_full().object_fit(ObjectFit::Contain));
    }
    let initials = settings.icon_short_name.as_deref().filter(|s| !s.is_empty()).map_or_else(|| initials(name), ToOwned::to_owned);
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded(px(if size > 30. { 6. } else { 4. }))
        .bg(css_color(icon).unwrap_or_else(|| seeded_color(name)))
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
pub fn seeded_color(name: &str) -> Hsla {
    // Freelens adds the source of the cluster.
    let hash = format!("{name}-local").encode_utf16().fold(0x811c_9dc5_u32, |hash, unit| (hash ^ u32::from(unit)).wrapping_mul(0x0100_0193));
    gpui_kit::hsla((hash % 360) as f32 / 360., 0.6, 0.27, 1.)
}

/// A button with the chosen item. A click shows all of them.
pub fn choice(title: &'static str, items: Vec<SharedString>, chosen: usize, choose: impl Fn(usize, &mut Window, &mut App) + 'static) -> impl IntoElement {
    let (label, choose) = (items.get(chosen).cloned().unwrap_or_default(), Rc::new(choose));
    Button::new(title).outline().accessibility_label(title).label(label).dropdown_caret(true).dropdown_menu(move |menu, _, _| {
        items.iter().enumerate().fold(menu.scrollable(true).max_h(px(400.)), |menu, (ix, item)| {
            let choose = choose.clone();
            menu.item(PopupMenuItem::new(item.clone()).checked(ix == chosen).on_click(move |_, window, cx| choose(ix, window, cx)))
        })
    })
}

/// Text that the user can select with the mouse and copy.
pub fn selectable(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Stateful<Div> {
    div().id(id).child(SelectableText::new("text", text).in_paint_order())
}

/// A box that scrolls inside a page that scrolls too. Without this the wheel moves both.
#[derive(IntoElement)]
pub struct InnerScroll(pub SharedString, pub Div);

impl RenderOnce for InnerScroll {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let handle = window.use_keyed_state(self.0.clone(), cx, |_, _| ScrollHandle::new()).read(cx).clone();
        let own = handle.clone();
        self.1.id(self.0).overflow_y_scroll().track_scroll(&handle).test_support().on_scroll(move |_, _, cx| {
            // A box that shows everything leaves the wheel to the page.
            if own.max_offset().y > px(0.) {
                cx.stop_propagation();
            }
        })
    }
}

/// Asks before something closes that has text of the user in it.
pub fn ask_discard(text: String, window: &mut Window, cx: &mut App, then: impl Fn(&mut Window, &mut App) + 'static) {
    let (text, then) = (SharedString::from(text), Rc::new(then));
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let then = then.clone();
        let props = DialogButtonProps::default().ok_text("Discard").ok_variant(ButtonVariant::Danger).show_cancel(true);
        dialog.title("Discard your changes?").description(text.clone()).button_props(props).on_ok(move |_, window, cx| {
            then(window, cx);
            true
        })
    });
}

/// An editor for YAML that follows the settings of the app.
pub fn yaml_editor(window: &mut Window, cx: &mut Context<EditorState>) -> EditorState {
    let read = |cx: &App| {
        let settings = &store(cx).read(cx).state.preferences.editor_configuration;
        (settings.line_numbers != "off", TabSize { tab_size: settings.tab_size, hard_tabs: false })
    };
    let (numbers, tab) = read(cx);
    let mut last = tab.tab_size;
    cx.observe_in(&store(cx), window, move |editor, _, window, cx| {
        let (numbers, tab) = read(cx);
        editor.set_line_number(numbers, window, cx);
        if std::mem::replace(&mut last, tab.tab_size) != tab.tab_size {
            editor.set_tab_size(tab, cx);
        }
    })
    .detach();
    EditorState::new(window, cx).language("yaml").line_number(numbers).tab_size(tab).searchable(true)
}

#[cfg(test)]
mod tests {
    use gpui_kit::base::TestSupportExt as _;
    use gpui_kit::prelude::*;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{Context, ScrollDelta, ScrollHandle, TestAppContext, Window, div, point, px};

    struct Lines;

    impl Render for Lines {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().children(["team=payments", "tier=backend"].map(|text| super::selectable(text, text).h(px(40.))))
        }
    }

    #[gpui_kit::test]
    fn the_mouse_selects_text_and_the_keys_copy_it(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let (_, window) = crate::store::test_window(profile.path(), cx, |_, _| Lines);
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.drag(point(px(1.), px(8.)), point(px(400.), px(48.)), cx);
            window.render_frame(cx);
            window.press(if cfg!(target_os = "macos") { "cmd-c" } else { "ctrl-c" }, cx);
        }).unwrap();
        cx.run_until_parked();
        let copied = cx.update(|cx| cx.read_from_clipboard()).and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some("team=payments\ntier=backend"));
    }

    struct Loading;

    impl Render for Loading {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            super::spinner(cx)
        }
    }

    #[gpui_kit::test]
    fn a_spinner_does_not_build_its_view_again(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let (_, window) = crate::store::test_window(profile.path(), cx, |_, _| Loading);
        let asked = cx.update_window(window.into(), |_, window, cx| {
            cx.set_reduce_motion(false);
            window.render_frame(cx);
            window.simulate_next_frame(cx)
        });
        assert_eq!(asked.unwrap(), 0);
    }

    #[test]
    fn initials() {
        let cases = [("kind-kind", "kk"), ("prod", "pr"), ("a b c d", "abc"), ("me@host", "mh"), ("", "??"), ("-", "-"), ("ё", "ё")];
        for (name, expected) in cases {
            assert_eq!(super::initials(name), expected, "{name}");
        }
    }

    #[test]
    fn colors_of_icons() {
        assert!(super::ICON_COLORS.iter().all(|(_, color)| super::css_color(color).is_some()));
        assert_eq!(super::css_color("hsl(0, 0%, 100%)"), super::css_color("#ffffff"));
        assert!(["hsl(1, 2%)", "hsl(a, b, c)", "red", ""].iter().all(|text| super::css_color(text).is_none()));
        assert!(["data:image/png;base64,AAAA", "data:,", "#ffffff"].iter().all(|icon| super::data_picture(icon).is_none()));
    }

    struct Boxes(ScrollHandle);

    impl Render for Boxes {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let line = div().id("line").h(px(900.)).test_support();
            div().id("page").size(px(300.)).overflow_y_scroll().track_scroll(&self.0).child(super::InnerScroll("box".into(), div().h(px(200.)).child(line))).child(div().h(px(900.)))
        }
    }

    #[gpui_kit::test]
    fn the_wheel_moves_the_inner_box_and_not_the_page(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let (view, window) = crate::store::test_window(profile.path(), cx, |_, _| Boxes(ScrollHandle::new()));
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            let top = window.find("line").bounds().top();
            window.scroll("box", ScrollDelta::Pixels(point(px(0.), px(-50.))), cx);
            window.render_frame(cx);
            assert_eq!((window.find("line").bounds().top() - top, view.read(cx).0.offset().y), (px(-50.), px(0.)));
        }).unwrap();
    }
}
