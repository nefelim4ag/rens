//! The second style of the overview pages: cards with bars.

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::prelude::*;
use gpui_kit::*;
use rens_core::format::bytes;
use rens_core::overview::{Health, StatusCount};

use crate::theme::{pal, tone};
use crate::ui::{self, px};

/// The newest numbers of a resource. A missing one was not in the answer.
#[derive(Default)]
#[expect(clippy::struct_field_names, reason = "a node has this name for the number")]
pub struct Capacity {
    pub usage: Option<f64>,
    pub requests: Option<f64>,
    pub limits: Option<f64>,
    pub capacity: Option<f64>,
    pub allocatable: Option<f64>,
}

/// `part` of `a` in `b`.
pub fn mix(a: Hsla, b: Hsla, part: f32) -> Hsla {
    let (a, b) = (Rgba::from(a), Rgba::from(b));
    let one = |a: f32, b: f32| a * part + b * (1. - part);
    Rgba { r: one(a.r, b.r), g: one(a.g, b.g), b: one(a.b, b.b), a: one(a.a, b.a) }.into()
}

pub fn percent(part: usize, all: usize) -> String {
    share(part as f64, all as f64)
}

fn share(part: f64, all: f64) -> String {
    if all > 0. { format!("{:.0}%", part * 100. / all) } else { "—".into() }
}

fn amount(title: &str, value: f64) -> String {
    match title {
        "Memory" => bytes(value),
        "Pods" => format!("{value:.0} pods"),
        _ => format!("{value:.2} cores"),
    }
}

fn card(cx: &App) -> Div {
    let p = pal(cx);
    div().flex().flex_col().min_w_0().p(px(16.)).border_1().border_color(p.border_color).bg(p.content_color)
}

fn pill(text: String, color: Hsla, background: Hsla) -> Div {
    div().px(px(8.)).py(px(1.)).rounded_full().bg(background).text_color(color).text_size(px(11.5)).font_weight(FontWeight::BOLD).whitespace_nowrap().child(text)
}

/// `None` without the numbers that the card is about.
pub fn capacity(title: &'static str, numbers: &Capacity, cx: &App) -> Option<AnyElement> {
    let p = pal(cx);
    let (usage, allocatable) = (numbers.usage?, numbers.allocatable?);
    let text = p.text_color_primary;
    let accent = p.text_color_accent;
    let warn = mix(p.color_warning, accent, 0.3);
    let (track, asked) = (text.opacity(0.22), p.primary.opacity(0.38));
    let over = numbers.limits.filter(|l| *l > allocatable);
    let scale = [allocatable, usage, numbers.requests.unwrap_or_default(), numbers.limits.unwrap_or_default()].into_iter().fold(f64::MIN_POSITIVE, f64::max);
    let wide = |value: f64| relative((value / scale).clamp(0., 1.) as f32);
    let bar = |value: f64| div().absolute().left_0().h(px(8.)).rounded_full().w(wide(value));
    let at_end = allocatable / scale > 0.85;
    let bars = div()
        .relative()
        .h(px(8.))
        .mt(px(14.))
        .mb(px(24.))
        .child(bar(allocatable).bg(track))
        .children(over.map(|limits| {
            div().absolute().left(wide(allocatable)).w(wide(limits - allocatable)).h(px(8.)).rounded_r_full().bg(pattern_slash(p.color_warning.opacity(0.6), 3., 3.))
        }))
        .children(numbers.requests.map(|v| bar(v).bg(asked)))
        .child(bar(usage).bg(p.primary))
        .child(div().absolute().top(px(-4.)).left(wide(allocatable)).ml(px(-1.)).w(px(2.)).h(px(16.)).bg(accent))
        .child(
            div().absolute().top(px(14.)).w(wide(allocatable)).flex().text_size(px(10.5)).line_height(px(14.)).map(|el| if at_end { el.justify_end() } else { el.justify_center().left(wide(allocatable / 2.)) }).child("Allocatable"),
        );
    let row = |swatch: Div, label: &'static str, value: f64, part: Option<String>, bad: bool| {
        let (name, number) = if bad { (warn, warn) } else { (text, accent) };
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .min_h(px(22.))
            .text_size(px(12.))
            .child(div().w(px(10.)).flex().justify_center().child(swatch))
            .child(div().flex_1().min_w_0().truncate().text_color(name).child(label))
            .child(div().font_weight(FontWeight::BOLD).text_color(number).child(amount(title, value)))
            .child(div().min_w(px(30.)).flex().justify_end().text_size(px(11.)).text_color(name).children(part))
    };
    let square = || div().size(px(10.)).rounded(px(3.));
    // Another number for the capacity is only useful when it is not nearly the same.
    let capacity = numbers.capacity.filter(|c| (c - allocatable).abs() > allocatable * 0.005);
    let headline = if title == "Memory" { amount(title, usage) } else { amount(title, usage).split(' ').next().unwrap_or_default().to_owned() };
    Some(
        card(cx)
            .id(SharedString::from(format!("card-{title}")))
            .role(Role::Group)
            .aria_label(SharedString::from(format!("{title}: {} of {}", amount(title, usage), amount(title, allocatable))))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_size(px(13.))
                    .font_weight(FontWeight::BOLD)
                    .child(div().text_color(text).child(title))
                    .child(div().text_color(accent).child(share(usage, allocatable))),
            )
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(px(6.))
                    .mt(px(8.))
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .child(div().text_size(px(26.)).line_height(px(32.)).font_weight(FontWeight::BOLD).text_color(accent).child(headline))
                    .child(div().text_size(px(13.)).child(format!("/ {}", amount(title, allocatable)))),
            )
            .child(bars)
            .children(over.map(|l| div().flex().mb(px(8.)).child(pill(format!("Limits {:.1}× Allocatable", l / allocatable), warn, p.color_warning.opacity(0.1)))))
            .child(row(square().bg(p.primary), if title == "Pods" { "Running" } else { "Usage" }, usage, Some(share(usage, allocatable)), false))
            .children(numbers.requests.map(|v| row(square().bg(asked), "Requests", v, Some(share(v, allocatable)), false)))
            .children(numbers.limits.map(|v| row(square().bg(pattern_slash(p.color_warning.opacity(0.75), 2., 2.)), "Limits", v, Some(share(v, allocatable)), over.is_some())))
            .child(row(div().w(px(2.)).h(px(12.)).bg(accent), "Allocatable", allocatable, None, false))
            .children(capacity.map(|v| row(square().bg(track), "Capacity", v, None, false)))
            .test_support()
            .into_any_element(),
    )
}

/// How many objects of a kind there are, and how they are.
pub fn status(title: &str, total: usize, statuses: &[StatusCount], empty: &'static str, open: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static, cx: &App) -> AnyElement {
    let p = pal(cx);
    let (text, accent) = (p.text_color_primary, p.text_color_accent);
    let bad = mix(p.color_error, accent, 0.3);
    let sum = |health: Option<Health>| -> usize { statuses.iter().filter(|s| health.is_none_or(|h| h == s.health)).map(|s| s.count).sum() };
    let (counted, good, failing) = (sum(None), sum(Some(Health::Good)), sum(Some(Health::Bad)));
    let hover = mix(p.primary, p.content_color, 0.06);
    let row = |s: &StatusCount| {
        let (name, number) = if s.health == Health::Bad { (bad, bad) } else { (text, accent) };
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .min_h(px(22.))
            .child(div().size(px(8.)).rounded_full().bg(tone(s.tone, cx)))
            .child(div().flex_1().min_w_0().truncate().text_color(name).child(s.label))
            .child(div().font_weight(FontWeight::BOLD).text_color(number).child(s.count.to_string()))
            .child(div().w(px(36.)).flex().justify_end().text_size(px(11.)).text_color(name).child(percent(s.count, counted)))
    };
    let parts = statuses.iter().map(|s| {
        div().h_full().min_w(px(3.)).flex_basis(px(0.)).flex_grow(s.count as f32).bg(tone(s.tone, cx)).when(s.health == Health::Good, |el| el.opacity(0.6))
    });
    card(cx)
        .id(SharedString::from(title.to_owned()))
        .flex_grow(1.)
        .flex_basis(px(200.))
        .gap(px(12.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .role(Role::Button)
        .aria_label(SharedString::from(format!("{title} ({total})")))
        .on_click(open)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(div().text_size(px(13.)).font_weight(FontWeight::BOLD).text_color(text).child(title.to_owned()))
                .child(ui::material("chevron_right", ui::ICON_SMALLEST)),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_baseline()
                .gap_x(px(10.))
                .gap_y(px(4.))
                .child(div().text_size(px(30.)).line_height(px(34.)).font_weight(FontWeight::BOLD).text_color(accent).child(total.to_string()))
                .when(counted > 0, |el| el.child(div().text_size(px(12.5)).child(format!("{} healthy", percent(good, counted)))))
                .when(failing > 0, |el| el.child(pill(format!("{failing} failing"), bad, mix(p.color_error, p.content_color, 0.1)))),
        )
        .child(div().flex().gap(px(2.)).h(px(8.)).rounded_full().overflow_hidden().bg(text.opacity(0.22)).children(parts))
        .child(
            div().flex().flex_col().text_size(px(12.5)).children(statuses.iter().map(row)).when(statuses.is_empty(), |el| el.child(if total > 0 { "No status reported" } else { empty })),
        )
        .test_support()
        .into_any_element()
}
