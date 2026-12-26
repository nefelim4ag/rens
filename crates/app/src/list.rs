//! The virtual list all resource pages use.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::prelude::*;
use gpui_kit::*;
use k8r_core::model::{Brick, Cell, Row};

use crate::theme::{pal, tone};
use crate::ui;

pub const ROW_HEIGHT: f32 = 33.;

#[derive(Clone, Debug)]
pub struct Column {
    pub id: &'static str,
    pub title: &'static str,
    /// Share of the width that is left.
    pub grow: f32,
}

pub struct ListView {
    title: SharedString,
    columns: Arc<[Column]>,
    rows: Vec<Arc<Row>>,
    visible: Vec<Arc<Row>>,
    filter: String,
    sort: (usize, bool),
    selected: HashSet<Arc<str>>,
    open: Option<Arc<str>>,
    pub scroll: UniformListScrollHandle,
}

impl ListView {
    pub fn new(title: impl Into<SharedString>, columns: Arc<[Column]>) -> Self {
        Self {
            title: title.into(),
            columns,
            rows: Vec::new(),
            visible: Vec::new(),
            filter: String::new(),
            sort: (0, true),
            selected: HashSet::new(),
            open: None,
            scroll: UniformListScrollHandle::new(),
        }
    }

    pub fn set_rows(&mut self, rows: Vec<Arc<Row>>, cx: &mut Context<Self>) {
        self.rows = rows;
        self.refresh(cx);
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let (column, ascending) = self.sort;
        self.visible = self.rows.iter().filter(|r| self.filter.is_empty() || r.matches(&self.filter)).cloned().collect();
        self.visible.sort_by(|a, b| {
            let order = match (a.cells.get(column), b.cells.get(column)) {
                (Some(a), Some(b)) => a.compare(b),
                _ => std::cmp::Ordering::Equal,
            };
            let order = if ascending { order } else { order.reverse() };
            order.then_with(|| a.uid.cmp(&b.uid))
        });
        cx.notify();
    }

    fn sort_by(&mut self, column: usize, cx: &mut Context<Self>) {
        self.sort = if self.sort.0 == column { (column, !self.sort.1) } else { (column, true) };
        self.refresh(cx);
    }

    fn toggle_all(&mut self, cx: &mut Context<Self>) {
        if self.selected.len() == self.visible.len() {
            self.selected.clear();
        } else {
            self.selected = self.visible.iter().map(|r| r.uid.clone()).collect();
        }
        cx.notify();
    }

    fn render_head(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let color = p.table_header_color;
        let all = !self.visible.is_empty() && self.selected.len() == self.visible.len();
        div()
            .flex()
            .flex_none()
            .h(px(ROW_HEIGHT + 5.))
            .px(px(8.))
            .bg(p.table_header_background)
            .border_t_1()
            .border_b_1()
            .border_color(p.border_faint_color)
            .text_color(color)
            .child(
                div()
                    .id("select-all")
                    .w(px(32.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_all(cx)))
                    .child(ui::checkbox(all, color)),
            )
            .children(self.columns.iter().enumerate().map(|(ix, column)| {
                let sorted = self.sort.0 == ix;
                cell_box(column)
                    .id(("head", ix))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.sort_by(ix, cx)))
                    .child(div().flex_1().truncate().child(column.title))
                    .when(sorted, |el| {
                        el.child(ui::material(
                            if self.sort.1 { "arrow_drop_up" } else { "arrow_drop_down" },
                            ui::ICON_SMALL,
                        ))
                    })
            }))
    }

    fn render_row(&self, ix: usize, now: i64, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let row = self.visible.get(ix)?;
        let p = pal(cx);
        let open = self.open.as_ref() == Some(&row.uid);
        let checked = self.selected.contains(&row.uid);
        let (select_id, open_id) = (row.uid.clone(), row.uid.clone());
        let hover = p.table_bgc_selected;
        Some(
            div()
                .id(ElementId::Name(row.uid.to_string().into()))
                .relative()
                .flex()
                .h(px(ROW_HEIGHT))
                .w_full()
                .px(px(8.))
                .cursor_pointer()
                .text_color(if open { p.table_selected_row_color } else { p.text_color_primary })
                .when(ix % 2 == 0, |el| el.bg(p.table_bgc_stripe))
                .when(open || checked, |el| el.bg(p.table_bgc_selected))
                .hover(move |s| s.bg(hover))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open = if this.open.as_ref() == Some(&open_id) { None } else { Some(open_id.clone()) };
                    cx.notify();
                }))
                .when(open, |el| el.child(div().absolute().left_0().top_0().w(px(4.)).h_full().bg(p.primary)))
                .child(
                    div()
                        .id("select")
                        .w(px(32.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if !this.selected.remove(&select_id) {
                                this.selected.insert(select_id.clone());
                            }
                            cx.notify();
                        }))
                        .child(ui::checkbox(checked, p.text_color_primary)),
                )
                .children(self.columns.iter().zip(row.cells.iter()).map(|(c, cell)| cell_box(c).child(render_cell(cell, now, cx)))),
        )
    }
}

fn cell_box(column: &Column) -> Div {
    div()
        .flex()
        .items_center()
        .flex_basis(px(0.))
        .flex_grow(column.grow)
        .flex_shrink(1.)
        .min_w_0()
        .overflow_hidden()
        .p(px(8.))
}

fn render_cell(cell: &Cell, now: i64, cx: &App) -> AnyElement {
    let p = pal(cx);
    match cell {
        Cell::Empty => Empty.into_any_element(),
        Cell::Text(text) | Cell::Number(_, text) => div().truncate().child(SharedString::from(text.clone())).into_any_element(),
        Cell::Namespace(name) => div().truncate().underline().text_color(p.primary).child(SharedString::from(name.clone())).into_any_element(),
        Cell::Bool(value) => div()
            .text_color(if *value { p.color_success } else { p.color_error })
            .child(if *value { "True" } else { "False" })
            .into_any_element(),
        Cell::Age(created) => div().truncate().child(k8r_core::format::age(now - created)).into_any_element(),
        Cell::Status(text, t) => {
            div().truncate().text_color(tone(*t, cx)).child(SharedString::from(text.clone())).into_any_element()
        }
        Cell::Link(text, _) => div()
            .truncate()
            .underline()
            .text_color(p.primary)
            .child(SharedString::from(text.clone()))
            .into_any_element(),
        Cell::Tags(tags) => div()
            .flex()
            .gap(px(6.))
            .children(tags.iter().map(|(text, t)| div().text_color(tone(*t, cx)).child(SharedString::from(text.clone()))))
            .into_any_element(),
        Cell::Bricks(bricks) => div().flex().gap(px(7.)).children(bricks.iter().map(|b| brick(b, cx))).into_any_element(),
    }
}

fn brick(brick: &Brick, cx: &App) -> Div {
    let color = tone(brick.tone, cx);
    div().size(px(8.)).rounded(px(2.)).map(|el| if brick.filled { el.bg(color) } else { el.border_1().border_color(color) })
}

impl Render for ListView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let p = pal(cx);
        let count = self.visible.len();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(p.content_color)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .p(px(16.))
                    .child(div().text_size(px(16.)).text_color(p.text_color_tertiary).child(self.title.clone()))
                    .child(div().flex_1().text_center().child(format!("{count} items"))),
            )
            .child(self.render_head(cx))
            .child(
                uniform_list(
                    "rows",
                    count,
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        range.filter_map(|ix| this.render_row(ix, now, cx)).collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.scroll)
                .flex_1()
                .min_h_0(),
            )
    }
}
