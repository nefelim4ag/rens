//! Asks for the numbers of a cluster and shows them over time. Only what is on the screen asks.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariant};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::prelude::*;
use gpui_kit::*;
use rens_core::actions::run;
use rens_core::chart::{RANGES, field_time, range_title, read_range};
use rens_core::details::Metrics;
use rens_core::prometheus::{Answer, Prometheus, Range, Scope, Window as Times};

use crate::chart::{Chart, Line, color};
use crate::list::now;
use crate::store::store;
use crate::theme::pal;
use crate::ui::{self, px};

/// The numbers of one scope.
pub struct Feed {
    source: Arc<Prometheus>,
    scope: Scope,
    names: Vec<&'static str>,
    range: Range,
    asked: Option<Instant>,
    pub answer: Option<(Times, Answer)>,
    /// The first answer for this range is not here yet.
    pub waiting: bool,
    asking: bool,
    _work: Task<()>,
}

impl Feed {
    pub fn new(source: Arc<Prometheus>, scope: Scope, names: Vec<&'static str>) -> Self {
        Self { source, scope, names, range: Range::default(), asked: None, answer: None, waiting: true, asking: false, _work: Task::ready(()) }
    }

    pub fn is_for(&self, scope: &Scope, names: &[&'static str]) -> bool {
        self.scope == *scope && self.names == names
    }

    /// Runs each second while the numbers are on the screen, and asks for new ones each minute.
    pub fn tick(&mut self, range: Range, cx: &mut Context<Self>) {
        let same = self.range == range;
        if same && self.asked.is_some_and(|t| t.elapsed() < Duration::from_secs(60)) {
            return;
        }
        if !same {
            self.answer = None;
            cx.notify();
        } else if self.asking {
            // A slow Prometheus gets one question at a time.
            return;
        }
        (self.range, self.asked) = (range, Some(Instant::now()));
        (self.waiting, self.asking) = (self.answer.is_none(), true);
        let (source, scope, names, times) = (self.source.clone(), self.scope.clone(), self.names.clone(), range.window(now()));
        let work = run(async move { source.ask(&scope, &names, times).await });
        // This stops waiting for the answer to the question before.
        self._work = cx.spawn(async move |this, cx| {
            let answer = work.await;
            // The page can be closed before the answer comes.
            _ = this.update(cx, |this, cx| {
                // The page says that there are no numbers. A cluster without Prometheus is not a fault.
                this.answer = answer.ok().map(|a| (times, a));
                (this.waiting, this.asking) = (false, false);
                cx.notify();
            });
        });
    }
}

/// The range that the user chose for a cluster.
pub fn range(cluster: &str, cx: &App) -> Range {
    store(cx).read(cx).view(cluster).metrics_range
}

fn set_range(cluster: &str, range: Range, cx: &mut App) {
    store(cx).update(cx, |store, cx| store.change_view(cluster, cx, |view| view.metrics_range = range));
}

/// The menu of the ranges.
pub fn range_menu(cluster: &str, cx: &App) -> Div {
    let current = range(cluster, cx);
    let own = matches!(current, Range::Between(..));
    let cluster = cluster.to_owned();
    let button = Button::new("metrics-range").outline().compact().label(if own { "Custom".into() } else { range_title(current) }).dropdown_caret(true);
    let menu = button.dropdown_menu(move |mut menu, _, _| {
        for (seconds, title) in RANGES {
            let cluster = cluster.clone();
            menu = menu.item(PopupMenuItem::new(title).checked(current == Range::Last(seconds)).on_click(move |_, _, cx| set_range(&cluster, Range::Last(seconds), cx)));
        }
        let cluster = cluster.clone();
        menu.item(PopupMenuItem::new("Custom").checked(own).on_click(move |_, window, cx| ask_range(cluster.clone(), current, window, cx)))
    });
    let times = own.then(|| div().text_size(px(12.)).text_color(pal(cx).text_color_secondary).child(range_title(current)));
    div().flex().items_center().gap(px(8.)).child(menu).children(times)
}

fn ask_range(cluster: String, current: Range, window: &mut Window, cx: &mut App) {
    let (start, end) = match current {
        Range::Between(start, end) => (start, end),
        Range::Last(_) => (now() - 3600, now()),
    };
    let field = |time, window: &mut Window, cx: &mut App| cx.new(|cx| InputState::new(window, cx).placeholder("YYYY-MM-DDTHH:MM").default_value(field_time(time)));
    let fields = [field(start, window, cx), field(end, window, cx)];
    let error = cx.new(|_| SharedString::default());
    window.open_alert_dialog(cx, move |dialog, _, cx| {
        let (cluster, own, note) = (cluster.clone(), fields.clone(), error.clone());
        let row = |title: &'static str, input: &Entity<InputState>| div().flex().flex_col().gap(px(4.)).child(title).child(Input::new(input).aria_label(title));
        let [start, end] = &fields;
        dialog
            .title("Custom Time Range")
            .width(px(340.))
            .child(
                div().flex().flex_col().gap(px(12.)).child(row("Start", start)).child(row("End", end)).child(div().text_color(pal(cx).color_error).child(error.read(cx).clone())),
            )
            .button_props(DialogButtonProps::default().ok_text("Apply").show_cancel(true).ok_variant(ButtonVariant::Primary))
            .on_ok(move |_, _, cx| {
                let [start, end] = &own;
                let read = read_range(&start.read(cx).value(), &end.read(cx).value(), now());
                match read {
                    Ok(range) => {
                        set_range(&cluster, range, cx);
                        true
                    }
                    Err(text) => {
                        note.update(cx, |note, cx| {
                            *note = text.into();
                            cx.notify();
                        });
                        false
                    }
                }
            })
    });
}

/// Buttons of which one is active. `stretch` makes them fill the line.
pub fn switches<T: PartialEq + Copy + 'static>(
    items: impl IntoIterator<Item = (T, &'static str, bool)>,
    active: T,
    stretch: bool,
    cx: &App,
    set: impl Fn(T, &mut Window, &mut App) + 'static,
) -> Div {
    let p = pal(cx);
    let (bright, line, background) = (p.text_color_accent, p.border_faint_color, p.radio_active_background);
    let set = std::rc::Rc::new(set);
    div().flex().gap(px(8.)).children(items.into_iter().map(|(value, title, enabled)| {
        let set = set.clone();
        div()
            .id(title)
            .when(stretch, |el| el.flex_1())
            .px(px(8.))
            .py(px(5.))
            .text_center()
            .whitespace_nowrap()
            .border_1()
            .border_color(line)
            .rounded(px(3.))
            .role(Role::RadioButton)
            .aria_label(title)
            .when(value == active, |el| el.bg(background).text_color(bright))
            .when(!enabled, |el| el.opacity(0.6))
            .when(enabled, |el| el.cursor_pointer().hover(move |s| s.text_color(bright)).on_click(move |_, window, cx| set(value, window, cx)))
            .child(title)
            .test_support()
    }))
}

pub fn no_metrics() -> Div {
    div().size_full().flex().items_center().justify_center().gap(px(8.)).child(ui::material("info", ui::ICON)).child("Metrics not available at the moment")
}

/// The charts of an object or of a container in the details panel.
pub struct Charts {
    cluster: String,
    pub metrics: Metrics,
    pub feed: Entity<Feed>,
    tab: usize,
    chart: Entity<Chart>,
    _answers: Subscription,
}

impl Charts {
    pub fn new(cluster: String, metrics: Metrics, feed: Entity<Feed>, cx: &mut Context<Self>) -> Self {
        let _answers = cx.observe(&feed, |this, _, cx| this.show(cx));
        let mut this = Self { cluster, metrics, feed, tab: 0, chart: cx.new(|_| Chart::new(true)), _answers };
        this.show(cx);
        this
    }

    fn show(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.metrics.tabs.get(self.tab) else { return };
        let (times, lines) = match &self.feed.read(cx).answer {
            None => (Range::default().window(now()), Vec::new()),
            Some((times, answer)) => {
                let points = |query: &str| {
                    let all = answer.get(query)?;
                    let own = match &self.metrics.container {
                        Some(name) => all.iter().find(|s| s.labels.get("container") == Some(name)),
                        None => all.first(),
                    };
                    own.map(|s| s.points.clone()).filter(|p| !p.is_empty())
                };
                let of_node = |query: &str| {
                    let most = self.metrics.pods.filter(|_| query == "podCapacity")?;
                    Some(points("podUsage")?.into_iter().map(|(t, _)| (t, most)).collect())
                };
                let line = |l: &rens_core::details::metrics::Line| {
                    let points = points(l.query).or_else(|| of_node(l.query)).unwrap_or_default();
                    Line { label: l.label, color: color(l.color, cx), points, dashed: false }
                };
                (*times, tab.lines.iter().map(line).collect())
            }
        };
        self.chart.update(cx, |chart, cx| chart.set(lines, times, tab.unit, 0., false, cx));
        cx.notify();
    }
}

impl Render for Charts {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let set = move |tab, _: &mut Window, cx: &mut App| {
            // The panel can be closed at the same time.
            _ = this.update(cx, |this, cx| {
                this.tab = tab;
                this.show(cx);
            });
        };
        let graph = if self.feed.read(cx).waiting {
            div().size_full().flex().items_center().justify_center().child(Spinner::new()).into_any_element()
        } else if self.chart.read(cx).is_empty() {
            no_metrics().into_any_element()
        } else {
            self.chart.clone().into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .py(px(16.))
            .child(range_menu(&self.cluster, cx))
            .child(switches(self.metrics.tabs.iter().enumerate().map(|(n, t)| (n, t.title, true)), self.tab, true, cx, set))
            .child(div().h(px(240.)).child(graph))
    }
}
