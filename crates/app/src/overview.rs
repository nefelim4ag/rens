//! The two overview pages: the cluster and its workloads.

use std::sync::Arc;

use futures::StreamExt;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::*;
use gpui_kit::*;
use rens_core::cluster::{Cluster, distribution};
use rens_core::details::metrics::{CPU, MEMORY, Unit};
use rens_core::format::bytes;
use rens_core::kinds::Kind;
use rens_core::kubeconfig::Entry;
use rens_core::model::{Cell, ObjectRef, Row};
use rens_core::overview::{self as core, ISSUES, Node, Pod, StatusCount, Summary, Warning, Workload};
use rens_core::prometheus::{Answer, Prometheus, Scope, last};
use rens_core::watch::{self, Item, Items, Query, Update};
use serde_json::Value;

use crate::cards::{self, Capacity};
use crate::chart::{Chart, Line, color, legend, rings};
use crate::cluster::NamespaceFilter;
use crate::list::{Layout, ListEvent, ListView, ROW_HEIGHT};
use crate::metrics::{Feed, range, range_menu, switches};
use crate::store::store;
use crate::theme::{pal, tone};
use crate::ui::{self, px};

/// The user wants to change how the cluster finds its metrics.
pub struct OpenSettings;

/// Objects that a page counts.
struct List<T> {
    items: Items<T>,
    loaded: bool,
    error: Option<SharedString>,
}

impl<T> Default for List<T> {
    fn default() -> Self {
        Self { items: Items::default(), loaded: false, error: None }
    }
}

/// Keeps a list of a page up to date. A kind that the user may not list stays empty.
fn follow<V: 'static, T: Item>(
    cluster: &Cluster,
    (group, kind): (&str, &str),
    query: Query,
    project: fn(&Value) -> T,
    place: impl Fn(&mut V) -> Option<&mut List<T>> + 'static,
    changed: fn(&mut V, &mut Context<V>),
    cx: &mut Context<V>,
) -> Task<()> {
    let kind = cluster.kind(group, kind).cloned();
    let client = cluster.client.clone();
    cx.spawn(async move |this, cx| {
        let Some(kind) = kind else {
            // The page can be closed at once.
            _ = this.update(cx, |this, cx| {
                if let Some(list) = place(this) {
                    list.loaded = true;
                }
                changed(this, cx);
            });
            return;
        };
        let mut updates = watch::follow(client, kind, query, project);
        while let Some(update) = updates.updates.next().await {
            let shown = this.update(cx, |this, cx| {
                if let Some(list) = place(this) {
                    list.loaded = true;
                    // `error` has the text of a failure too.
                    _ = list.items.apply(update);
                    list.error = list.items.error().map(Into::into);
                }
                changed(this, cx);
            });
            if shown.is_err() {
                return;
            }
        }
    })
}

fn has_cards(cx: &App) -> bool {
    store(cx).read(cx).state.preferences.overview_style == "cards"
}

fn newest_first() -> Layout {
    Layout { sort: Some(("last-seen".into(), true)), ..Default::default() }
}

/// What each part of the page asks for. A slow part does not hold the others.
const PARTS: [&[&str]; 3] = [
    &["cpuUsage", "cpuRequests", "cpuLimits", "cpuCapacity", "cpuAllocatableCapacity"],
    &["memoryUsage", "memoryRequests", "memoryLimits", "memoryCapacity", "memoryAllocatableCapacity"],
    &["podUsage", "podCapacity", "podAllocatableCapacity"],
];

pub struct ClusterOverview {
    cluster: Arc<Cluster>,
    entry: Entry,
    source: Arc<Prometheus>,
    nodes: List<Node>,
    pods: List<Pod>,
    warnings: List<Warning>,
    summary: Summary,
    /// In the order of `PARTS`.
    feeds: Vec<Entity<Feed>>,
    chart: Entity<Chart>,
    issues: Entity<ListView>,
    _watches: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ListEvent> for ClusterOverview {}
impl EventEmitter<OpenSettings> for ClusterOverview {}

impl ClusterOverview {
    pub fn new(cluster: Arc<Cluster>, entry: Entry, source: Arc<Prometheus>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let issues = cx.new(|cx| {
            let mut list = ListView::new("Warnings", ISSUES.into(), newest_first(), window, cx);
            list.compact = Some(usize::MAX);
            list
        });
        let _subscriptions = vec![
            cx.subscribe(&issues, |_, _, event, cx| {
                if let ListEvent::Open(row) = event
                    && let Some(Cell::Link(_, target)) = row.cells.last()
                {
                    cx.emit(ListEvent::Follow((**target).clone()));
                }
            }),
            // The user chose another resource or style. The next `tick` sees another range or role.
            cx.observe(&store(cx), |this, _, cx| this.show_chart(cx)),
        ];
        let all = Query { fallback: cluster.namespaces.clone(), ..Query::default() };
        let warnings = Query { fields: "type=Warning".into(), ..all.clone() };
        let _watches = vec![
            follow(&cluster, ("", "Node"), all.clone(), Node::read, |this: &mut Self| Some(&mut this.nodes), Self::count, cx),
            follow(&cluster, ("", "Pod"), all, Pod::read, |this: &mut Self| Some(&mut this.pods), Self::count, cx),
            follow(&cluster, ("", "Event"), warnings, Warning::read, |this: &mut Self| Some(&mut this.warnings), Self::count, cx),
        ];
        let chart = cx.new(|_| Chart::new(false));
        Self {
            cluster,
            entry,
            source,
            nodes: List::default(),
            pods: List::default(),
            warnings: List::default(),
            summary: Summary::default(),
            feeds: Vec::new(),
            chart,
            issues,
            _watches,
            _subscriptions,
        }
    }

    fn count(&mut self, cx: &mut Context<Self>) {
        self.summary = core::summary(&self.nodes.items, &self.cluster.version);
        if self.nodes.loaded && self.pods.loaded && self.warnings.loaded {
            let rows = core::issues(&self.nodes.items, &self.pods.items, &self.warnings.items);
            self.issues.update(cx, |list, cx| list.update_rows(Update::Reset(None, rows), cx));
        }
        cx.notify();
    }

    /// The role that the page counts, and whether the cluster has nodes of both.
    fn role(&self, cx: &App) -> (bool, [bool; 2]) {
        let has = [true, false].map(|role| self.nodes.items.iter().any(|n| n.control_plane == role));
        let wanted = store(cx).read(cx).view(&self.entry.id).overview_control_plane;
        (if wanted { has[0] } else { !has[1] }, has)
    }

    /// Runs each second while the page is on the screen. Only this function asks for metrics, so a hidden page asks nothing.
    pub fn tick(&mut self, cx: &mut Context<Self>) {
        self.issues.update(cx, |_, cx| cx.notify());
        if self.nodes.items.is_empty() || self.is_hidden(cx) {
            return;
        }
        let (control_plane, _) = self.role(cx);
        let scope = Scope::Cluster(core::nodes_of_role(&self.nodes.items, control_plane));
        if !self.feeds.first().is_some_and(|f| f.read(cx).is_for(&scope, PARTS[0])) {
            self.feeds = PARTS.map(|names| cx.new(|_| Feed::new(self.source.clone(), scope.clone(), names.to_vec()))).into();
            let watch: Vec<_> = self.feeds.iter().map(|feed| cx.observe(feed, |this, _, cx| this.show_chart(cx))).collect();
            // The first two are the subscriptions of the page itself.
            self._subscriptions.truncate(2);
            self._subscriptions.extend(watch);
        }
        let range = range(&self.entry.id, cx);
        for feed in &self.feeds {
            feed.update(cx, |feed, cx| feed.tick(range, cx));
        }
    }

    fn is_hidden(&self, cx: &App) -> bool {
        store(cx).read(cx).settings(&self.entry.id).preferences.hidden_metrics.iter().any(|m| m == "Cluster")
    }

    fn answer<'a>(&self, part: usize, cx: &'a App) -> Option<&'a Answer> {
        self.feeds.get(part)?.read(cx).answer.as_ref().map(|(_, answer)| answer)
    }

    fn is_waiting(&self, part: usize, cx: &App) -> bool {
        self.feeds.get(part).is_none_or(|f| f.read(cx).waiting)
    }

    fn show_chart(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let p = pal(cx);
        let memory = store(cx).read(cx).view(&self.entry.id).overview_memory;
        let (part, line, unit, own) = if memory { (1, MEMORY, Unit::Bytes, p.magenta) } else { (0, CPU, Unit::Cores, p.primary) };
        let Some((times, answer)) = self.feeds.get(part).and_then(|f| f.read(cx).answer.as_ref()) else { return };
        let (times, plain) = (*times, has_cards(cx));
        let points = answer.get(line.query).and_then(|s| s.first()).map(|s| s.points.clone()).unwrap_or_default();
        let [_, requests, _, capacity, allocatable] = PARTS[part] else { return };
        let level = |label, query: &str, color| {
            let points = last(answer, query).map(|v| (times.start..=times.end).step_by(times.step.max(1) as usize).map(|t| (t, v)).collect());
            Line { label, color, points: points.unwrap_or_default(), dashed: true }
        };
        let mut lines = vec![Line { label: if memory { "MEMORY usage" } else { "CPU usage" }, color: if plain { own } else { color(line.color, cx) }, points, dashed: false }];
        if plain {
            lines.extend([level("Requests", requests, own), level("Allocatable", allocatable, p.text_color_accent)]);
        }
        let top = last(answer, capacity).unwrap_or_default();
        self.chart.update(cx, |chart, cx| {
            chart.legend = plain;
            chart.set(lines, times, unit, top, plain, cx);
        });
    }

    fn render_facts(&self, cx: &App) -> impl IntoElement {
        let p = pal(cx);
        let warn = cards::mix(p.color_warning, p.text_color_accent, 0.3);
        let fact = |label: &'static str, value: String, warnings: &[String]| {
            let (bad, tip, whole) = (!warnings.is_empty(), SharedString::from(warnings.join("\n")), SharedString::from(value.clone()));
            let icon = bad.then(|| {
                div().id("skew").text_color(p.color_warning).child(ui::material("warning", ui::ICON_SMALLEST)).tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            });
            div()
                .id(label)
                .min_w_0()
                .max_w(px(392.))
                .role(Role::Label)
                .aria_label(SharedString::from(format!("{label}: {value}")))
                .child(div().text_size(px(11.)).line_height(px(16.)).child(label))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .text_size(px(13.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(if bad { warn } else { p.text_color_accent })
                        .children(icon)
                        .child(div().truncate().child(value)),
                )
                .tooltip(move |window, cx| Tooltip::new(whole.clone()).build(window, cx))
                .test_support()
        };
        let s = &self.summary;
        let group = |facts: Vec<AnyElement>| div().flex().flex_wrap().gap_x(px(24.)).gap_y(px(8.)).min_w_0().children(facts);
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .gap_x(px(40.))
            .gap_y(px(8.))
            .px(px(16.))
            .py(px(12.))
            .bg(p.content_color)
            .child(group(vec![
                fact("Kubernetes", self.cluster.version.clone(), &[]).into_any_element(),
                fact("Distribution", distribution(&self.cluster.version, &self.entry.server).into(), &[]).into_any_element(),
                fact("API server", self.entry.server.clone(), &[]).into_any_element(),
                fact("Context", self.entry.context.clone(), &[]).into_any_element(),
            ]))
            .child(group(vec![
                fact("Nodes ready", s.ready.clone(), &[]).into_any_element(),
                fact("Roles", s.roles.clone(), &[]).into_any_element(),
                fact("Kubelet", s.kubelet.clone(), &s.skew).into_any_element(),
                fact("OS", s.os.clone(), &[]).into_any_element(),
                fact("Platform", s.platform.clone(), &[]).into_any_element(),
                fact("Runtime", s.runtime.clone(), &[]).into_any_element(),
            ]))
    }

    fn render_no_metrics(&self, id: &'static str, cx: &mut Context<Self>) -> AnyElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .text_center()
            .child(ui::material("info", ui::ICON))
            .child("Metrics are not available due to missing or invalid Prometheus configuration.")
            .child(
                div()
                    .id(id)
                    .text_color(pal(cx).blue)
                    .cursor_pointer()
                    .role(Role::Link)
                    .aria_label("Open cluster settings")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(OpenSettings)))
                    .child("Open cluster settings")
                    .test_support(),
            )
            .into_any_element()
    }

    fn render_metrics(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let id = self.entry.id.clone();
        let memory = store(cx).read(cx).view(&id).overview_memory;
        let (control_plane, [has_control, has_workers]) = self.role(cx);
        let part = usize::from(memory);
        let has = |part: usize, name| self.answer(part, cx).and_then(|a| last(a, name)).is_some();
        let (set_role, set_resource) = (id.clone(), id.clone());
        let roles = switches([(true, "Control plane", has_control), (false, "Worker", has_workers)], control_plane, false, cx, move |value, _, cx| {
            store(cx).update(cx, |store, cx| store.change_view(&set_role, cx, |view| view.overview_control_plane = value));
        });
        let resources = switches([(false, "CPU", has(0, "cpuUsage")), (true, "Memory", has(1, "memoryUsage"))], memory, false, cx, move |value, _, cx| {
            store(cx).update(cx, |store, cx| store.change_view(&set_resource, cx, |view| view.overview_memory = value));
        });
        let body = if self.is_waiting(part, cx) {
            div().size_full().flex().items_center().justify_center().child(Spinner::new()).into_any_element()
        } else if self.answer(part, cx).and_then(|a| last(a, PARTS[part][3])).is_none_or(|v| v == 0.) {
            self.render_no_metrics("chart-settings", cx)
        } else {
            self.chart.clone().into_any_element()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(16.))
            .p(px(16.))
            .bg(pal(cx).content_color)
            .child(div().flex().flex_none().items_center().gap(px(8.)).child(roles).child(div().flex_1().flex().justify_center().child(range_menu(&id, cx))).child(resources))
            .child(div().flex_1().min_h_0().child(body))
    }

    fn render_capacity(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let panel = || div().size_full().bg(p.content_color).p(px(16.));
        let center = |el: AnyElement| panel().flex().items_center().justify_center().child(el).into_any_element();
        let waiting = [0, 1, 2].map(|part| self.is_waiting(part, cx));
        if self.nodes.items.is_empty() {
            return center(div().flex().flex_col().items_center().child(ui::material("info", ui::ICON)).child("No Nodes Available.").into_any_element());
        }
        if waiting == [true; 3] {
            return center(Spinner::new().into_any_element());
        }
        let number = |part: usize, name: &str| self.answer(part, cx).and_then(|a| last(a, name));
        let is_zero = |v: Option<f64>| v.is_none_or(|v| v == 0.);
        if waiting == [false; 3] && is_zero(number(0, "cpuCapacity")) && is_zero(number(1, "memoryCapacity")) {
            return center(self.render_no_metrics("capacity-settings", cx));
        }
        // GKE has no number for the capacity of pods, so the nodes give it.
        let (control_plane, _) = self.role(cx);
        let (all_pods, free_pods) = core::pod_capacity(&self.nodes.items, control_plane);
        let of = |part: usize| {
            let [usage, requests, limits, capacity, allocatable] = PARTS[part] else { return Capacity::default() };
            let number = |name| number(part, name);
            Capacity { usage: number(usage), requests: number(requests), limits: number(limits), capacity: number(capacity), allocatable: number(allocatable) }
        };
        let pods = Capacity {
            usage: number(2, "podUsage"),
            capacity: number(2, "podCapacity").or(Some(all_pods)),
            allocatable: number(2, "podAllocatableCapacity").or(Some(free_pods)),
            ..Capacity::default()
        };
        let as_cards = has_cards(cx);
        let blocks = [("CPU", of(0)), ("Memory", of(1)), ("Pods", pods)].into_iter().zip(waiting).map(|((title, numbers), waiting)| {
            let block = div().min_w_0().min_h_0().bg(p.content_color).flex().flex_col();
            let block = if as_cards { block.flex_grow(1.).flex_basis(px(200.)) } else { block.flex_1().items_center().px(px(8.)).py(px(16.)) };
            if waiting {
                return block.items_center().justify_center().child(Spinner::new()).into_any_element();
            }
            if as_cards { cards::capacity(title, &numbers, cx).map_or_else(|| Empty.into_any_element(), |card| block.child(card).into_any_element()) } else { block.children(pie(title, &numbers, cx)).into_any_element() }
        });
        div().w_full().flex().map(|el| if as_cards { el.flex_wrap().items_start() } else { el.h_full() }).gap(px(if as_cards { 16. } else { 8. })).children(blocks).into_any_element()
    }

    fn render_issues(&self, cx: &App) -> impl IntoElement {
        let p = pal(cx);
        let count = self.issues.read(cx).counts().1;
        let error = [&self.nodes.error, &self.pods.error, &self.warnings.error].into_iter().flatten().next().cloned();
        let body = if !(self.nodes.loaded && self.pods.loaded && self.warnings.loaded) {
            div().size_full().flex().items_center().justify_center().child(Spinner::new()).into_any_element()
        } else if let (0, None) = (count, &error) {
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(8.))
                .child(div().flex().items_center().justify_center().size(px(52.)).rounded_full().bg(p.color_success).text_color(white()).child(ui::material("check", 32.)))
                .child(div().text_size(px(18.)).font_weight(FontWeight::BOLD).text_color(p.text_color_accent).child("No issues found"))
                .child("Everything is fine in the Cluster")
                .into_any_element()
        } else {
            let head = div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .gap(px(4.))
                .pb(px(8.))
                .font_weight(FontWeight::BOLD)
                .text_color(p.text_color_accent)
                .child(div().text_color(p.color_error).child(ui::material("error_outline", ui::ICON_SMALL)))
                .child(format!("Warnings: {count}"));
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(head)
                .children(error.map(|e| div().px(px(16.)).pb(px(8.)).text_color(p.color_error).child(e)))
                .child(div().flex_1().min_h_0().child(self.issues.clone()))
                .into_any_element()
        };
        div().size_full().py(px(16.)).bg(p.content_color).child(body)
    }
}

/// The version and the kind of the API, the title, how many objects there are, whether they are loaded, and their statuses.
type Count = (&'static str, &'static str, &'static str, usize, bool, Vec<StatusCount>);

/// Three rings against the allocatable capacity, or one ring for the pods.
fn pie(title: &'static str, numbers: &Capacity, cx: &App) -> Option<impl IntoElement + use<>> {
    let allocatable = numbers.allocatable?;
    let rest = pal(cx).pie_chart_default_color;
    let [usage, green, teal, blue] = [0xc93dce, 0x4caf50, 0x00a7a0, 0x032b4d].map(|c| Hsla::from(rgb(c)));
    let print = |value: Option<f64>| match value {
        None => "N/A".into(),
        Some(v) if title == "Memory" => bytes(v),
        Some(v) if title == "Pods" => format!("{v}"),
        Some(v) => format!("{v:.2}"),
    };
    let ring = |value: Option<f64>, color: Hsla| {
        let value = value.unwrap_or_default();
        vec![(value, color), (if value > 0. { (allocatable - value).max(0.) } else { 1. }, rest)]
    };
    let share = |label: &str, value: Option<f64>| Some(format!("{label}: {:.0}%", value? * 100. / allocatable.max(f64::MIN_POSITIVE)));
    let (circles, names, tip) = if title == "Pods" {
        let names = vec![("Usage", numbers.usage.or(Some(0.)), green), ("Capacity", numbers.allocatable, rest)];
        (vec![ring(numbers.usage, green)], names, vec![share("Usage", numbers.usage)])
    } else {
        let names = vec![
            ("Usage", numbers.usage, usage),
            ("Requests", numbers.requests, green),
            ("Limits", numbers.limits, teal),
            ("Allocatable Capacity", numbers.allocatable, blue),
            ("Capacity", numbers.capacity, rest),
        ];
        let tip = vec![share("Usage", numbers.usage), share("Requests", numbers.requests), share("Limits", numbers.limits)];
        (vec![ring(numbers.usage, usage), ring(numbers.requests, green), ring(numbers.limits, teal)], names, tip)
    };
    let tip = SharedString::from(tip.into_iter().flatten().collect::<Vec<_>>().join("\n"));
    let names: Vec<(SharedString, Hsla)> = names.into_iter().map(|(label, value, color)| (format!("{label}: {}", print(value)).into(), color)).collect();
    let spoken = names.iter().map(|(text, _)| text.to_string()).collect::<Vec<_>>().join(", ");
    let warning = numbers.limits.is_some_and(|l| l > allocatable).then(|| {
        div().flex().items_center().gap(px(16.)).p(px(8.)).child(ui::material("info", ui::ICON)).child(div().min_w_0().child("Specified limits are higher than node capacity!"))
    });
    let ring = div()
        // The switch of the chart has the plain title.
        .id(SharedString::from(format!("ring-{title}")))
        .role(Role::Image)
        .aria_label(SharedString::from(format!("{title}. {spoken}")))
        .child(rings(circles, 120.))
        .when(!tip.is_empty(), |el| el.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)))
        .test_support();
    Some(
        div()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(8.))
            .child(div().text_color(pal(cx).text_color_accent).child(title))
            .child(ring)
            .child(div().max_w_full().flex().flex_col().children(legend(names, cx)))
            .children(warning),
    )
}

impl Render for ClusterOverview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = div().id("cluster-overview").size_full().overflow_y_scroll().p(px(16.)).flex().flex_col().gap(px(16.));
        if !(self.nodes.loaded && self.warnings.loaded) {
            return page.items_center().justify_center().child(Spinner::new());
        }
        let page = page.child(self.render_facts(cx));
        if self.is_hidden(cx) {
            return page.child(div().flex_1().min_h(px(350.)).child(self.render_issues(cx)));
        }
        let narrow = window.viewport_size().width < px(1150.);
        let part = || div().when(!narrow, |el| el.flex_1().min_w_0()).when(narrow, |el| el.w_full().flex_none().min_h(px(320.)));
        let top = div()
            .flex()
            .gap(px(16.))
            .when(narrow, |el| el.flex_col().flex_none())
            // The cards can be higher than the space, so they set the height.
            .when(!narrow, |el| el.min_h(px(370.)).map(|el| if has_cards(cx) { el.flex_none() } else { el.flex_1() }))
            .child(part().when(narrow, |el| el.h(px(320.))).child(self.render_metrics(cx)))
            .child(part().child(self.render_capacity(cx)));
        page.child(top).child(div().flex_1().flex_basis(px(350.)).min_h(px(350.)).child(self.render_issues(cx)))
    }
}

/// The kinds of the page after the pods: group, kind, title, and the status of an object without a pod.
const WORKLOADS: [(&str, &str, &str, &str); 6] = [
    ("apps", "Deployment", "Deployments", "Running"),
    ("apps", "DaemonSet", "Daemon Sets", "Running"),
    ("apps", "StatefulSet", "Stateful Sets", "Running"),
    ("apps", "ReplicaSet", "Replica Sets", "Running"),
    ("batch", "Job", "Jobs", "Succeeded"),
    ("batch", "CronJob", "Cron Jobs", ""),
];

const EVENT_ROWS: usize = 10;

pub struct WorkloadsOverview {
    cluster: Arc<Cluster>,
    filter: Entity<NamespaceFilter>,
    /// How many namespaces the user chose.
    chosen: usize,
    pods: List<Pod>,
    /// In the order of `WORKLOADS`.
    lists: [List<Workload>; 6],
    counts: Vec<Count>,
    events: Entity<ListView>,
    _watches: Vec<Task<()>>,
    _events: Subscription,
}

impl EventEmitter<ListEvent> for WorkloadsOverview {}

impl WorkloadsOverview {
    pub fn new(cluster: Arc<Cluster>, filter: Entity<NamespaceFilter>, query: Query, chosen: usize, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let kind = cluster.kind("", "Event").cloned();
        let events = cx.new(|cx| {
            let columns = kind.as_ref().map(|k: &Arc<Kind>| k.columns.to_vec()).unwrap_or_default();
            let mut list = ListView::new("Events", columns.into(), newest_first(), window, cx);
            list.compact = Some(EVENT_ROWS);
            list
        });
        let _events = cx.subscribe(&events, |_, _, event, cx| match event {
            ListEvent::Open(row) => cx.emit(ListEvent::Follow(event_ref(row))),
            ListEvent::Follow(target) => cx.emit(ListEvent::Follow(target.clone())),
            ListEvent::Namespace(name) => cx.emit(ListEvent::Namespace(name.clone())),
            _ => {}
        });
        let mut _watches = vec![follow(&cluster, ("", "Pod"), query.clone(), Pod::read, |this: &mut Self| Some(&mut this.pods), Self::changed, cx)];
        for (n, (group, kind, ..)) in WORKLOADS.into_iter().enumerate() {
            let read = if kind == "Deployment" { Workload::read_deployment } else { Workload::read };
            _watches.push(follow(&cluster, (group, kind), query.clone(), read, move |this: &mut Self| this.lists.get_mut(n), Self::changed, cx));
        }
        if let Some(kind) = kind {
            let mut rows = watch::list(cluster.client.clone(), kind, query);
            let list = events.downgrade();
            _watches.push(cx.spawn(async move |this, cx| {
                while let Some(update) = rows.updates.next().await {
                    // The page shows how many events there are.
                    if list.update(cx, |list, cx| list.update_rows(update, cx)).is_err() || this.update(cx, |_, cx| cx.notify()).is_err() {
                        return;
                    }
                }
            }));
        }
        Self { cluster, filter, chosen, pods: List::default(), lists: Default::default(), counts: Vec::new(), events, _watches, _events }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.counts = self.count();
        cx.notify();
    }

    pub fn tick(&self, cx: &mut Context<Self>) {
        self.events.update(cx, |_, cx| cx.notify());
    }

    fn count(&self) -> Vec<Count> {
        let mut out = vec![("v1", "Pod", "Pods", self.pods.items.len(), self.pods.loaded, core::pod_statuses(&self.pods.items))];
        for ((group, kind, title, idle), list) in WORKLOADS.into_iter().zip(&self.lists) {
            let statuses = if kind == "CronJob" { core::cron_job_statuses(&list.items) } else { core::workload_statuses(&list.items, &self.pods.items, idle) };
            out.push((if group == "apps" { "apps/v1" } else { "batch/v1" }, kind, title, list.items.len(), list.loaded, statuses));
        }
        out.retain(|(_, kind, ..)| self.cluster.kinds.iter().any(|k| k.api.kind == *kind));
        out
    }
}

fn event_ref(row: &Row) -> ObjectRef {
    ObjectRef { api_version: "v1".into(), kind: "Event".into(), namespace: row.namespace.clone(), name: row.name.clone() }
}

/// A ring with the statuses of a kind.
fn status_ring(title: &str, total: usize, statuses: &[StatusCount], empty: &'static str, open: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static, cx: &App) -> AnyElement {
    let p = pal(cx);
    let parts = if statuses.is_empty() { vec![(1., p.pie_chart_default_color)] } else { statuses.iter().map(|s| (s.count as f64, tone(s.tone, cx))).collect() };
    let counted: usize = statuses.iter().map(|s| s.count).sum();
    let tip = SharedString::from(statuses.iter().map(|s| format!("{}: {}", s.label, cards::percent(s.count, counted))).collect::<Vec<_>>().join("\n"));
    let names: Vec<_> = statuses.iter().map(|s| (SharedString::from(format!("{}: {}", s.label, s.count)), tone(s.tone, cx))).collect();
    let head = SharedString::from(format!("{title} ({total})"));
    div()
        .w(px(180.))
        .mb(px(16.))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .id(SharedString::from(title.to_owned()))
                .border_b_1()
                .border_dashed()
                .border_color(p.color_info)
                .text_color(p.color_info)
                .cursor_pointer()
                .role(Role::Link)
                .aria_label(head.clone())
                .on_click(open)
                .child(head)
                .test_support(),
        )
        .child(
            div().id(SharedString::from(format!("ring-{title}"))).child(rings(vec![parts], 120.)).when(!tip.is_empty(), |el| el.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))),
        )
        .child(div().flex().flex_col().children(legend(names, cx)).when(statuses.is_empty(), |el| el.text_center().child(if total > 0 { "No status reported" } else { empty })))
        .into_any_element()
}

impl Render for WorkloadsOverview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let errors: Vec<_> = self.lists.iter().map(|l| &l.error).chain([&self.pods.error]).flatten().map(ToString::to_string).collect();
        let errors = SharedString::from(errors.join("\n"));
        let warning = (!errors.is_empty()).then(|| {
            let icon = div().id("load-errors").role(Role::Image).aria_label(errors.clone()).text_color(p.color_warning).child(ui::material("warning", ui::ICON));
            icon.tooltip(move |window, cx| Tooltip::new(errors.clone()).build(window, cx))
        });
        let head = div().flex().flex_none().items_center().gap(px(16.)).p(px(16.)).bg(p.content_color);
        let head = head.child(div().flex_1().text_size(px(16.)).text_color(p.text_color_primary).child("Overview")).children(warning).child(self.filter.clone());
        let empty = match self.chosen {
            0 => "None in any namespace",
            1 => "None in this namespace",
            _ => "None in these namespaces",
        };
        let as_cards = has_cards(cx);
        let items: Vec<_> = self
            .counts
            .iter()
            .map(|&(version, kind, title, total, loaded, ref statuses)| {
                let this = cx.entity().downgrade();
                let open = move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    let target = ObjectRef { api_version: version.into(), kind: kind.into(), namespace: None, name: "".into() };
                    // The page can be closed by the same click.
                    _ = this.update(cx, |_, cx| cx.emit(ListEvent::Follow(target)));
                };
                let empty = if loaded { empty } else { "Loading ..." };
                if as_cards { cards::status(title, total, statuses, empty, open, cx) } else { status_ring(title, total, statuses, empty, open, cx) }
            })
            .collect();
        let statuses = div().flex().flex_none().flex_wrap();
        let statuses = if as_cards { statuses.gap(px(16.)) } else { statuses.justify_around().gap(px(8.)).p(px(16.)).bg(p.content_color) };
        // Empty blocks fill the last line, so its items stand under those of the other lines.
        let fill = (0..items.len()).map(|_| if as_cards { div().flex_grow(1.).flex_basis(px(200.)) } else { div().w(px(180.)) });
        let (shown, all) = self.events.read(cx).counts();
        let more = (shown < all).then(|| {
            let link = div().id("all-events").text_color(p.primary).cursor_pointer().role(Role::Link).aria_label("All events");
            let link = link.on_click(cx.listener(|_, _, _, cx| cx.emit(ListEvent::Follow(ObjectRef { api_version: "v1".into(), kind: "Event".into(), namespace: None, name: "".into() }))));
            div().flex().child(format!("({shown} of ")).child(link.child(all.to_string()).test_support()).child(")")
        });
        let title = div().flex().items_center().gap(px(16.)).p(px(16.)).child(div().text_size(px(16.)).text_color(p.text_color_tertiary).child("Events")).children(more);
        let rows = shown.max(1) as f32;
        div()
            .id("workloads-overview")
            .size_full()
            .overflow_y_scroll()
            .p(px(16.))
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(head)
            .child(statuses.children(items).children(fill))
            .child(div().flex_none().bg(p.content_color).child(title).child(div().h(px((rows + 1.) * ROW_HEIGHT + 24.)).child(self.events.clone())))
    }
}
