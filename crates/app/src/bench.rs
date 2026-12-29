//! `rens --bench`: scrolls 10 000 synthetic rows and prints frame times. It measures the engine, not a cluster.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::*;
use rens_core::kinds::Column;
use rens_core::model::{Brick, Cell, ObjectRef, Row, Tone};
use rens_core::table;
use rens_core::watch::Update;

use crate::list::{Layout, ListView, ROW_HEIGHT, sort};
use crate::theme::pal;

const ROWS: usize = 10_000;
/// The rows for the cost of a sort and of one changed row.
const MANY: usize = 50_000;
const FRAMES: usize = 600;

pub struct Bench {
    list: Entity<ListView>,
    editor: Entity<EditorState>,
    started: Instant,
    last: Instant,
    intervals: Vec<Duration>,
    draws: Vec<Duration>,
    generation: usize,
}

fn rows(count: usize, generation: usize) -> Vec<Arc<Row>> {
    let (v1, node_kind): (Arc<str>, Arc<str>) = ("v1".into(), "Node".into());
    (0..count)
        .map(|i| {
            let name: Arc<str> = format!("deployment-{}-7d9c5b8f6-{i:05x}", i % 400).into();
            let node: Arc<str> = format!("node-{}", i % 120).into();
            let link = |kind: Arc<str>, name: Arc<str>| {
                Cell::Link(name.clone(), Box::new(ObjectRef { api_version: v1.clone(), kind, namespace: None, name }))
            };
            let namespace: Arc<str> = format!("team-{}", i % 40).into();
            let bad = (i + generation).is_multiple_of(17);
            Arc::new(Row {
                uid: format!("uid-{i}").into(),
                name: name.clone(),
                namespace: Some(namespace.clone()),
                cells: Box::new([
                    Cell::Text(name),
                    link("Namespace".into(), namespace),
                    Cell::Bricks(
                        (0..1 + i % 3)
                            .map(|_| Brick { tone: if bad { Tone::Warning } else { Tone::Ok }, filled: !bad, tip: "".into() })
                            .collect(),
                    ),
                    Cell::Number(i as f64, format!("0.{:03}", (i + generation) % 1000).into()),
                    Cell::Number(i as f64, format!("{}.0MiB", i % 900).into()),
                    Cell::int((i % 7) as i64),
                    Cell::Link(
                        "ReplicaSet".into(),
                        Box::new(ObjectRef { api_version: v1.clone(), kind: "ReplicaSet".into(), namespace: None, name: "rs".into() }),
                    ),
                    link(node_kind.clone(), node),
                    Cell::Age(1_700_000_000 + i as i64 * 60),
                    Cell::Status(if bad { "Pending".into() } else { "Running".into() }, if bad { Tone::Warning } else { Tone::Ok }),
                ]),
                labels: (0..4).map(|n| format!("app.kubernetes.io/label-{n}=value-{i}").into()).collect(),
                owners: Box::default(),
                claims: Box::default(),
                search: format!("10.0.{}.{}", i / 256, i % 256).into(),
            })
        })
        .collect()
}

impl Bench {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let titles = ["Name", "Namespace", "Containers", "CPU", "Memory", "Restarts", "Controlled By", "Node", "Age", "Status"];
        let columns = titles.map(|t| Column {
            id: t.into(),
            title: t.into(),
            grow: if t == "Name" { 2. } else { 1. },
            sortable: true,
            hidden: false,
            right: false,
        });
        let list = cx.new(|cx| {
            let mut list = ListView::new("Pods", columns.into(), Layout::default(), window, cx);
            for count in [MANY, ROWS] {
                let (all, new) = (rows(count, 0), rows(100, 1));
                let started = Instant::now();
                let sorted = sort(all.clone(), None, "", (0, true));
                println!("sort in the background, {count} rows: {:?}", started.elapsed());
                let changes: Vec<_> = new.iter().zip(&all).map(|(new, old)| (Some(old.clone()), Some(new.clone()))).collect();
                let (times, mut visible) = (changes.len() as u32, sorted.visible.clone());
                let started = Instant::now();
                table::change(&mut visible, changes, "", (0, true));
                println!("one changed row of {count}: {:?}", started.elapsed() / times);
                let started = Instant::now();
                list.update_rows(Update::Reset(None, all.clone()), cx);
                let begun = started.elapsed();
                let started = Instant::now();
                list.end_sort(sorted, cx);
                println!("the UI thread, {count} new rows: {begun:?} before the sort and {:?} after it", started.elapsed());
                let fill = |row: &mut Row| row.cells[3] = Cell::Number(1., format!("{:.3}", row.name.len() as f64).into());
                let started = Instant::now();
                let sorted = sort(all, Some(&fill), "", (0, true));
                println!("one new cell in each of {count} rows in the background: {:?}", started.elapsed());
                let started = Instant::now();
                list.set_fill(fill, cx);
                let begun = started.elapsed();
                let started = Instant::now();
                list.end_sort(sorted, cx);
                println!("the UI thread, one new cell in each of {count} rows: {begun:?} before the sort and {:?} after it", started.elapsed());
            }
            list
        });
        let yaml = include_str!("../../../assets/templates/Deployment.yaml").repeat(20);
        let editor = cx.new(|cx| EditorState::new(window, cx).language("yaml").line_number(true).default_value(yaml));
        window.on_next_frame(cx.listener_frame());
        Self { list, editor, started: Instant::now(), last: Instant::now(), intervals: vec![], draws: vec![], generation: 0 }
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = Instant::now();
        // The first second has start-up work in it.
        if self.started.elapsed() > Duration::from_secs(1) {
            self.intervals.push(now - self.last);
        }
        self.last = now;
        if self.intervals.len() >= FRAMES {
            report("interval", &mut self.intervals);
            report("draw", &mut self.draws);
            println!("pid {}", std::process::id());
            return;
        }
        let frame = self.intervals.len();
        self.list.update(cx, |list, cx| {
            let handle = list.scroll.0.borrow().base_handle.clone();
            handle.set_offset(point(px(0.), px(-(ROW_HEIGHT * 1.7) * frame as f32)));
            cx.notify();
        });
        // Four updates of the data in a second, as a busy cluster sends.
        if frame % 30 == 29 {
            self.generation += 1;
            let rows = rows(ROWS, self.generation);
            let started = Instant::now();
            self.list.update(cx, |list, cx| list.update_rows(Update::Reset(None, rows), cx));
            if frame == 29 {
                println!("new rows on the UI thread {:?}", started.elapsed());
            }
        }
        window.on_next_frame(cx.listener_frame());
        cx.notify();
    }
}

type OnFrame = Box<dyn FnOnce(&mut Window, &mut App)>;

trait FrameListener {
    fn listener_frame(&self) -> OnFrame;
}

impl FrameListener for Context<'_, Bench> {
    fn listener_frame(&self) -> OnFrame {
        let this = self.entity();
        Box::new(move |window, cx| this.update(cx, |this, cx| this.tick(window, cx)))
    }
}

fn report(name: &str, samples: &mut [Duration]) {
    samples.sort();
    let at = |q: f64| samples.get((samples.len() as f64 * q) as usize).copied().unwrap_or_default();
    println!("{name}: n={} p50={:?} p95={:?} p99={:?} max={:?}", samples.len(), at(0.5), at(0.95), at(0.99), at(0.9999));
}

impl Render for Bench {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let started = Instant::now();
        let this = cx.entity();
        let p = pal(cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(p.main_background)
            .text_color(p.text_color_primary)
            .child(div().flex_1().min_h_0().p(px(16.)).child(self.list.clone()))
            .child(div().h(px(260.)).child(Editor::new(&self.editor).h(relative(1.))))
            .child(
                // Painted last, so the time covers build, layout and paint of the window.
                canvas(|_, _, _| (), move |_, _, _, cx| this.update(cx, |this, _| this.draws.push(started.elapsed()))).size_0(),
            )
    }
}
