//! Charts over time and rings, drawn in the look of Freelens.

use std::cell::Cell;
use std::f32::consts::TAU;
use std::rc::Rc;

use gpui_kit::prelude::*;
use gpui_kit::*;
use rens_core::chart::{axis_text, exact_text, has_bars, parts, point_time, ticks, time_ticks};
use rens_core::details::metrics::{Color, Unit};
use rens_core::prometheus::Window as Times;

use crate::theme::pal;
use crate::ui::px;

const TEXT: f32 = 11.;
const LINE: f32 = 14.;

#[derive(Clone)]
pub struct Line {
    pub label: &'static str,
    pub color: Hsla,
    pub points: Vec<(i64, f64)>,
    /// A line to compare with, not a value of its own.
    pub dashed: bool,
}

pub fn color(color: Color, cx: &App) -> Hsla {
    match color {
        Color::Hex(rgb) => rgba(rgb << 8 | 0xff).into(),
        Color::Capacity => pal(cx).chart_capacity_color,
    }
}

pub struct Chart {
    lines: Vec<Line>,
    times: Times,
    unit: Unit,
    /// The axis goes at least to this number.
    top: f64,
    /// A thin line for each series, whatever the range is.
    plain: bool,
    pub legend: bool,
    hover: Option<Point<Pixels>>,
    /// Where the last frame drew the series.
    area: Rc<Cell<Bounds<Pixels>>>,
}

impl Chart {
    pub fn new(legend: bool) -> Self {
        Self { lines: Vec::new(), times: Times { start: 0, end: 1, step: 60 }, unit: Unit::Count, top: 0., plain: false, legend, hover: None, area: Rc::default() }
    }

    pub fn set(&mut self, lines: Vec<Line>, times: Times, unit: Unit, top: f64, plain: bool, cx: &mut Context<Self>) {
        (self.lines, self.times, self.unit, self.top, self.plain) = (lines, times, unit, top, plain);
        self.lines.retain(|l| !l.points.is_empty());
        cx.notify();
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// The time of a number that is the nearest to the pointer.
    fn hovered(&self) -> Option<(Point<Pixels>, i64)> {
        let (at, area) = (self.hover?, self.area.get());
        if !area.contains(&at) || area.size.width <= px(0.) {
            return None;
        }
        let part = f64::from((at.x - area.left()) / area.size.width);
        let time = self.times.start + (part * (self.times.end - self.times.start) as f64).round() as i64;
        let times = self.lines.iter().flat_map(|l| &l.points).map(|(t, _)| *t);
        times.min_by_key(|t| (t - time).abs()).map(|t| (at, t))
    }

    fn values(&self, time: i64) -> impl Iterator<Item = (&Line, f64)> {
        self.lines.iter().filter_map(move |l| Some((l, l.points.iter().find(|(t, _)| *t == time)?.1)))
    }

    fn render_tip(&self, at: Point<Pixels>, time: i64, cx: &App) -> impl IntoElement {
        let p = pal(cx);
        let rows = self.values(time).map(|(line, value)| {
            div().flex().items_center().gap(px(6.)).child(brick(line.color)).child(format!("{}: {}", line.label, exact_text(value, self.unit)))
        });
        let tip = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .p(px(8.))
            .rounded(px(4.))
            .bg(p.main_background)
            .border_1()
            .border_color(p.border_color)
            .text_color(p.text_color_accent)
            .text_size(px(12.))
            .child(div().font_weight(FontWeight::BOLD).child(point_time(time)))
            .children(rows);
        deferred(anchored().position(at + point(px(12.), px(12.))).snap_to_window_with_margin(px(8.)).child(tip))
    }
}

fn brick(color: Hsla) -> Div {
    div().flex_none().size(px(8.)).rounded(px(2.)).bg(color)
}

/// The names of the colours of a chart, in one line or below each other.
pub fn legend(items: impl IntoIterator<Item = (SharedString, Hsla)>, cx: &App) -> Vec<Div> {
    let text = pal(cx).text_color_primary;
    items.into_iter().map(|(label, color)| div().flex().items_center().gap(px(8.)).px(px(6.)).py(px(3.)).text_color(text).child(brick(color)).child(div().min_w_0().child(label))).collect()
}

struct Frame {
    lines: Vec<Line>,
    times: Times,
    unit: Unit,
    ticks: Vec<f64>,
    plain: bool,
    text: Hsla,
    grid: Hsla,
    stripe: Hsla,
}

impl Frame {
    fn shape(&self, text: String, window: &Window) -> ShapedLine {
        let run = TextRun { len: text.len(), font: window.text_style().font(), color: self.text, background_color: None, underline: None, strikethrough: None };
        window.text_system().shape_line(text.into(), px(TEXT), &[run], None)
    }

    /// The place of the series: right of the numbers and over the times.
    fn area(&self, bounds: Bounds<Pixels>, window: &Window) -> Bounds<Pixels> {
        let left = self.ticks.iter().map(|t| self.shape(axis_text(*t, self.unit), window).width()).max().unwrap_or_default() + px(8.);
        let origin = bounds.origin + point(left, px(LINE) / 2.);
        Bounds::new(origin, size((bounds.size.width - left).max(px(0.)), (bounds.size.height - px(LINE) * 2.).max(px(0.))))
    }

    fn paint(self, area: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let Times { start, end, step } = self.times;
        let top = self.ticks.last().copied().unwrap_or(1.);
        let x = |time: i64| area.left() + area.size.width * ((time - start) as f64 / (end - start).max(1) as f64) as f32;
        let y = |value: f64| area.bottom() - area.size.height * (value / top).clamp(0., 1.) as f32;
        let block = |x0: Pixels, y0: Pixels, x1: Pixels, y1: Pixels| Bounds::from_corners(point(x0.max(area.left()), y0), point(x1.min(area.right()), y1));

        // Stripes of ten numbers. They move with the time.
        let stripe = step * 10;
        let first = start.div_euclid(stripe);
        for n in (first..=end.div_euclid(stripe)).filter(|n| n % 2 == 0) {
            window.paint_quad(fill(block(x(n * stripe), area.top(), x((n + 1) * stripe), area.bottom()), self.stripe));
        }
        for tick in &self.ticks {
            window.paint_quad(fill(Bounds::new(point(area.left(), y(*tick)), size(area.size.width, px(1.))), self.grid));
            let text = self.shape(axis_text(*tick, self.unit), window);
            // It fails for a glyph that no font has. The chart stays readable.
            _ = text.paint(point(area.left() - px(8.) - text.width(), y(*tick) - px(LINE) / 2.), px(LINE), TextAlign::Left, None, window, cx);
        }
        let mut free = area.left();
        for (time, label) in time_ticks(self.times) {
            let text = self.shape(label, window);
            let left = (x(time) - text.width() / 2.).max(area.left()).min(area.right() - text.width());
            if left >= free {
                free = left + text.width() + px(12.);
                _ = text.paint(point(left, area.bottom() + px(6.)), px(LINE), TextAlign::Left, None, window, cx);
            }
        }
        // The first series is over the others.
        for line in self.lines.iter().rev() {
            let points: Vec<_> = line.points.iter().filter(|(t, _)| (start..=end).contains(t)).copied().collect();
            if !self.plain && has_bars(self.times) {
                for (time, value) in points {
                    let (left, right) = (x(time - step / 2).floor(), x(time + step / 2).floor());
                    let at = y(value);
                    window.paint_quad(fill(block(left, at, right, area.bottom()), line.color.opacity(0.2)));
                    window.paint_quad(fill(block(left, at, right, (at + px(3.)).min(area.bottom())), line.color));
                }
                continue;
            }
            for part in parts(&points, step) {
                self.paint_line(line, part, area, &x, &y, window);
            }
        }
    }

    /// shortcut: straight lines where Freelens has soft curves, because there is a number for each few pixels.
    fn paint_line(&self, line: &Line, part: &[(i64, f64)], area: Bounds<Pixels>, x: &dyn Fn(i64) -> Pixels, y: &dyn Fn(f64) -> Pixels, window: &mut Window) {
        let (Some(first), Some(last)) = (part.first(), part.last()) else { return };
        let mut corners = vec![point(x(first.0), y(first.1))];
        for pair in part.windows(2) {
            let [a, b] = pair else { continue };
            if !self.plain {
                corners.push(point(x(b.0), y(a.1)));
            }
            corners.push(point(x(b.0), y(b.1)));
        }
        if !self.plain {
            // A number is true until the next one is due.
            corners.push(point(x(last.0 + self.times.step).min(area.right()), y(last.1)));
        }
        let end = corners.last().map_or(area.left(), |c| c.x);
        if !line.dashed {
            let mut under = vec![point(x(first.0), area.bottom())];
            under.extend(&corners);
            under.push(point(end, area.bottom()));
            paint_shape(PathBuilder::fill(), &under, true, line.color.opacity(if self.plain { 0.12 } else { 0.2 }), window);
        }
        let stroke = if line.dashed { PathBuilder::stroke(px(1.5)).dash_array(&[px(5.), px(4.)]) } else { PathBuilder::stroke(px(2.)) };
        paint_shape(stroke, &corners, false, line.color, window);
    }
}

fn paint_shape(mut path: PathBuilder, points: &[Point<Pixels>], closed: bool, color: Hsla, window: &mut Window) {
    path.add_polygon(points, closed);
    // A shape without an area cannot be built and has nothing to show.
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

impl Render for Chart {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let max = self.lines.iter().flat_map(|l| &l.points).map(|(_, v)| *v).fold(self.top, f64::max);
        let frame = Frame {
            lines: self.lines.clone(),
            times: self.times,
            unit: self.unit,
            ticks: ticks(max, self.unit),
            plain: self.plain,
            text: p.text_color_primary,
            grid: p.border_faint_color,
            stripe: p.chart_stripes_color,
        };
        let place = self.area.clone();
        let last = self.lines.iter().filter_map(|l| Some(format!("{} {}", l.label, exact_text(l.points.last()?.1, self.unit)))).collect::<Vec<_>>().join(", ");
        let tip = self.hovered().map(|(at, time)| self.render_tip(at, time, cx).into_any_element());
        let items = self.lines.iter().map(|l| (l.label.into(), l.color)).collect::<Vec<_>>();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("chart")
                    .flex_1()
                    .min_h_0()
                    .role(Role::Image)
                    .aria_label(SharedString::from(format!("Chart. Now: {last}")))
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                        this.hover = Some(event.position);
                        cx.notify();
                    }))
                    .on_hover(cx.listener(|this, over: &bool, _, cx| {
                        if !over {
                            this.hover = None;
                            cx.notify();
                        }
                    }))
                    .child(
                        canvas(
                            move |bounds, window, _| {
                                let area = frame.area(bounds, window);
                                place.set(area);
                                (frame, area)
                            },
                            |_, (frame, area), window, cx| frame.paint(area, window, cx),
                        )
                        .size_full(),
                    ),
            )
            .when(self.legend, |el| el.child(div().flex().flex_wrap().flex_none().justify_center().gap(px(16.)).pt(px(8.)).children(legend(items, cx))))
            .children(tip)
    }
}

/// Rings inside each other, the first one outside. Each has parts with a size and a colour.
pub fn rings(rings: Vec<Vec<(f64, Hsla)>>, diameter: f32) -> impl IntoElement {
    let hole = match rings.len() {
        0 | 1 => 0.88,
        2 => 0.76,
        3 => 0.63,
        _ => 0.5,
    };
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let outer = f32::from(bounds.size.width.min(bounds.size.height)) / 2.;
            let width = outer * (1. - hole) / rings.len().max(1) as f32;
            for (n, ring) in rings.iter().enumerate() {
                let edge = outer - width * n as f32;
                // A thin line of the background is between two rings.
                let inner = edge - width + if rings.len() > 1 { 1. } else { 0. };
                let total: f64 = ring.iter().map(|(size, _)| size.max(0.)).sum();
                let mut from = 0.;
                for (size, color) in ring.iter().filter(|(size, _)| *size > 0. && total > 0.) {
                    let to = from + (size / total) as f32;
                    paint_shape(PathBuilder::fill(), &sector(bounds.center(), inner, edge, from, to), true, *color, window);
                    from = to;
                }
            }
        },
    )
    .flex_none()
    .size(px(diameter))
}

/// A part of a ring. 0 and 1 are at the top, and the direction is that of a clock.
fn sector(center: Point<Pixels>, inner: f32, outer: f32, from: f32, to: f32) -> Vec<Point<Pixels>> {
    let steps = ((to - from) * 120.).ceil().max(1.) as usize;
    let at = |radius: f32, n: usize| {
        let angle = (from + (to - from) * n as f32 / steps as f32) * TAU;
        center + point(gpui_kit::px(radius * angle.sin()), gpui_kit::px(-radius * angle.cos()))
    };
    (0..=steps).map(|n| at(outer, n)).chain((0..=steps).rev().map(|n| at(inner, n))).collect()
}
