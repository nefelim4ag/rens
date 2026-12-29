//! The virtual list all resource pages use.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::prelude::*;
use gpui_kit::*;
use rens_core::kinds::Column;
use rens_core::model::{Brick, Cell, Issue, Meter, ObjectRef, Row};
use rens_core::watch::{Errors, Update};

use crate::icons::Icons;
use crate::theme::{pal, tone};
use crate::ui::{self, px};

pub const ROW_HEIGHT: f32 = 33.;
const MIN_WIDTH: f32 = 40.;

/// How the user arranged a list. The page stores it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub sort: Option<(String, bool)>,
    pub widths: BTreeMap<String, f32>,
    /// The columns whose visibility is not the default.
    pub toggled: Vec<String>,
}

pub enum ListEvent {
    Open(Arc<Row>),
    Close,
    Follow(ObjectRef),
    Namespace(Arc<str>),
    Layout,
    /// The user asks for the menu of a row, at this place of the window.
    Menu(Arc<Row>, Point<Pixels>),
    /// Make a new object of this kind.
    Add,
    /// Change the subjects of this role binding.
    EditBinding(Rc<serde_json::Value>),
    /// Delete the marked rows.
    Remove(Vec<Arc<Row>>),
}

type Fill = Box<dyn Fn(&mut Row)>;

/// The column whose edge is dragged.
struct Resize(usize);

pub struct ListView {
    title: SharedString,
    columns: Arc<[Column]>,
    rows: HashMap<Arc<str>, Arc<Row>>,
    visible: Vec<Arc<Row>>,
    filter: String,
    search: Entity<InputState>,
    /// Sits between the count and the search field.
    pub filters: Option<AnyView>,
    pub layout: Layout,
    /// Only the head and at most this many rows: no title, no search, no marks and no menus.
    pub compact: Option<usize>,
    /// For the lists that have a column with pictures.
    pub icons: Option<Entity<Icons>>,
    /// The rows have marks and a menu.
    pub acts: bool,
    /// The user can make a new object here. The text is the tip of the button.
    pub add: Option<SharedString>,
    selected: HashSet<Arc<str>>,
    open: Option<Arc<str>>,
    /// All namespaces have sent their rows.
    loaded: bool,
    /// See `set_fill`.
    fill: Option<Fill>,
    errors: Errors,
    error: Option<SharedString>,
    /// Left edges and widths of the head cells in the last frame.
    edges: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    pub scroll: UniformListScrollHandle,
    _search: Subscription,
}

impl EventEmitter<ListEvent> for ListView {}

impl ListView {
    pub fn new(title: impl Into<SharedString>, columns: Arc<[Column]>, layout: Layout, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let title = title.into();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(format!("Search {title}...")).clean_on_escape());
        let _search = cx.subscribe(&search, |this, search, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.filter = search.read(cx).value().trim().to_lowercase();
                this.refresh(cx);
            }
        });
        Self {
            title,
            columns,
            rows: HashMap::new(),
            visible: Vec::new(),
            filter: String::new(),
            search,
            filters: None,
            layout,
            compact: None,
            icons: None,
            add: None,
            acts: true,
            selected: HashSet::new(),
            open: None,
            loaded: false,
            fill: None,
            errors: Errors::default(),
            error: None,
            edges: Rc::default(),
            scroll: UniformListScrollHandle::new(),
            _search,
        }
    }

    pub fn update_rows(&mut self, update: Update, cx: &mut Context<Self>) {
        self.errors.see(&update);
        self.error = self.errors.text().map(Into::into);
        match update {
            Update::Reset(scope, rows) => {
                self.rows.retain(|_, row| scope.is_some() && row.namespace != scope);
                self.loaded |= scope.is_none();
                self.insert(rows);
            }
            // A list has thousands of rows, and most changes are of a few of them.
            Update::Change(rows, deleted) if self.compact.is_none() && rows.len() + deleted.len() <= 1000 => {
                let (by, new) = (self.sorted(), rows.iter().map(|r| r.uid.clone()).collect::<HashSet<_>>());
                let mut is_right = true;
                for uid in deleted.iter().chain(&new) {
                    if let Some(old) = self.rows.remove(uid) {
                        is_right &= take(&mut self.visible, &old, by) || !self.is_found(&old);
                    }
                }
                self.insert(rows);
                let shown: Vec<_> = new.iter().filter_map(|uid| self.rows.get(uid)).filter(|r| self.is_found(r)).cloned().collect();
                shown.into_iter().for_each(|row| put(&mut self.visible, row, by));
                if is_right {
                    self.selected.retain(|uid| self.rows.contains_key(uid));
                    return cx.notify();
                }
            }
            Update::Change(rows, deleted) => {
                for uid in deleted {
                    self.rows.remove(&uid);
                }
                self.insert(rows);
            }
            Update::Complete => self.loaded = true,
            Update::Failed(..) => {}
        }
        self.selected.retain(|uid| self.rows.contains_key(uid));
        self.refresh(cx);
    }

    /// The rows, when all of them came. A later error does not make them wrong.
    pub fn loaded_rows(&self) -> Option<Vec<Arc<Row>>> {
        self.loaded.then(|| self.rows.values().cloned().collect())
    }

    fn insert(&mut self, rows: Vec<Arc<Row>>) {
        self.rows.extend(rows.into_iter().map(|mut row| {
            if let Some(fill) = &self.fill {
                fill(Arc::make_mut(&mut row));
            }
            (row.uid.clone(), row)
        }));
    }

    /// Sets the cells that come from other objects than the one of the row. `fill` runs on each row, now and on each change.
    pub fn set_fill(&mut self, fill: impl Fn(&mut Row) + 'static, cx: &mut Context<Self>) {
        self.fill = Some(Box::new(fill));
        if let Some(fill) = &self.fill {
            fill_all(&mut self.rows, &mut self.visible, fill);
        }
        self.refresh(cx);
    }

    pub fn set_placeholder(&mut self, text: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| search.set_placeholder(text, window, cx));
    }

    pub fn set_error(&mut self, error: Option<SharedString>, cx: &mut Context<Self>) {
        (self.loaded, self.error) = (true, error);
        cx.notify();
    }

    pub fn set_open(&mut self, uid: Option<Arc<str>>, cx: &mut Context<Self>) {
        self.open = uid;
        cx.notify();
    }

    fn sorted(&self) -> (usize, bool) {
        let by = |(id, ascending): &(String, bool)| Some((self.columns.iter().position(|c| c.id == *id)?, *ascending));
        self.layout.sort.as_ref().and_then(by).unwrap_or_else(|| (self.columns.iter().position(|c| c.sortable).unwrap_or_default(), true))
    }

    /// The text in the search field is in the row.
    fn is_found(&self, row: &Row) -> bool {
        self.filter.is_empty() || row.matches(&self.filter)
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let by = self.sorted();
        // The memory of the old list is used again.
        let mut visible = std::mem::take(&mut self.visible);
        visible.clear();
        visible.extend(self.rows.values().filter(|r| self.is_found(r)).cloned());
        visible.sort_unstable_by(|a, b| order(a, b, by));
        visible.truncate(self.compact.unwrap_or(usize::MAX));
        self.visible = visible;
        cx.notify();
    }

    /// How many rows are on the screen, and how many there are.
    pub fn counts(&self) -> (usize, usize) {
        (self.visible.len(), self.rows.len())
    }

    fn sort_by(&mut self, column: usize, cx: &mut Context<Self>) {
        let Some(id) = self.columns.get(column).filter(|c| c.sortable).map(|c| c.id.to_string()) else { return };
        let (current, ascending) = self.sorted();
        self.layout.sort = Some((id, current != column || !ascending));
        cx.emit(ListEvent::Layout);
        self.refresh(cx);
    }

    /// The name of the object cannot be hidden.
    fn is_shown(&self, ix: usize) -> bool {
        self.columns.get(ix).is_some_and(|c| c.id == "name" || c.hidden == self.layout.toggled.iter().any(|id| *id == c.id))
    }

    fn toggle_column(&mut self, id: &str, cx: &mut Context<Self>) {
        let before = self.layout.toggled.len();
        self.layout.toggled.retain(|t| t != id);
        if self.layout.toggled.len() == before {
            self.layout.toggled.push(id.to_owned());
        }
        cx.emit(ListEvent::Layout);
        cx.notify();
    }

    fn resize(&mut self, column: usize, x: Pixels, cx: &mut Context<Self>) {
        let left = self.edges.borrow().get(&column).map(|b| b.left());
        if let (Some(left), Some(column)) = (left, self.columns.get(column)) {
            self.layout.widths.insert(column.id.to_string(), ui::unzoomed(x - left).max(MIN_WIDTH));
            cx.notify();
        }
    }

    fn toggle_all(&mut self, cx: &mut Context<Self>) {
        // Rows that the search hides keep their mark.
        if self.all_selected() {
            for row in &self.visible {
                self.selected.remove(&row.uid);
            }
        } else {
            self.selected.extend(self.visible.iter().map(|r| r.uid.clone()));
        }
        cx.notify();
    }

    fn has_marks(&self) -> bool {
        self.acts && self.compact.is_none()
    }

    /// The marked rows on the screen. The user must not delete a row that the search hides.
    fn marked(&self) -> impl Iterator<Item = &Arc<Row>> {
        self.visible.iter().filter(|r| self.selected.contains(&r.uid))
    }

    fn all_selected(&self) -> bool {
        !self.visible.is_empty() && self.visible.iter().all(|r| self.selected.contains(&r.uid))
    }

    fn cell_box(&self, column: &Column) -> Div {
        let cell = div().flex().items_center().min_w_0().overflow_hidden().p(px(8.)).when(column.right, |el| el.justify_end());
        match self.layout.widths.get(&*column.id) {
            Some(width) => cell.flex_none().w(px(*width)),
            None if column.grow == 0. => cell.flex_none().w(px(34.)),
            None => cell.flex_basis(px(0.)).flex_grow(column.grow).flex_shrink(1.),
        }
    }

    fn render_columns_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        Button::new("columns").ghost().compact().accessibility_label("Columns").child(ui::material("more_vert", ui::ICON_SMALL)).dropdown_menu_with_anchor(
            Anchor::TopRight,
            move |mut menu, _, cx| {
                let Some(list) = this.upgrade() else { return menu };
                let list = list.read(cx);
                for (ix, column) in list.columns.iter().enumerate().filter(|(_, c)| c.id != "name") {
                    let (this, id) = (this.clone(), column.id.to_string());
                    let title = if column.title.is_empty() { column.id.to_string() } else { column.title.to_string() };
                    menu = menu.item(PopupMenuItem::new(title).checked(list.is_shown(ix)).on_click(move |_, _, cx| {
                        // The list can be closed while its menu is open.
                        _ = this.update(cx, |list, cx| list.toggle_column(&id, cx));
                    }));
                }
                menu
            },
        )
    }

    fn render_head(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let color = p.table_header_color;
        let (blue, sorted) = (p.blue, self.sorted());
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
            .when(self.has_marks(), |el| {
                el.child(
                    div()
                        .id("select-all")
                        .w(px(32.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_all(cx)))
                        .child(ui::checkbox(self.all_selected(), color)),
                )
            })
            .children(self.columns.iter().enumerate().filter(|(ix, _)| self.is_shown(*ix)).map(|(ix, column)| {
                let edges = self.edges.clone();
                self.cell_box(column)
                    .id(("head", ix))
                    .relative()
                    .when(column.sortable, |el| el.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| this.sort_by(ix, cx))))
                    .child(div().flex_1().truncate().child(SharedString::from(column.title.to_string())))
                    .when(column.sortable && sorted.0 == ix, |el| {
                        el.child(ui::material(if sorted.1 { "arrow_drop_up" } else { "arrow_drop_down" }, ui::ICON_SMALL))
                    })
                    .child(canvas(move |bounds, _, _| _ = edges.borrow_mut().insert(ix, bounds), |_, _, _, _| ()).absolute().inset_0())
                    .child(
                        div()
                            .id(("resize", ix))
                            .absolute()
                            .right_0()
                            .top_0()
                            .h_full()
                            .w(px(4.))
                            .cursor_col_resize()
                            .hover(move |s| s.bg(blue))
                            // A click on the edge must not sort.
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .on_drag(Resize(ix), |_, _, _, cx| cx.new(|_| Empty)),
                    )
            }))
            .when(self.compact.is_none(), |el| el.child(div().flex_none().w(px(28.)).flex().items_center().justify_center().child(self.render_columns_menu(cx))))
    }

    fn render_row(&self, ix: usize, now: i64, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let row = self.visible.get(ix)?;
        let p = pal(cx);
        let open = self.open.as_ref() == Some(&row.uid);
        let checked = self.selected.contains(&row.uid);
        let (select_id, clicked, pressed, asked) = (row.uid.clone(), row.clone(), row.clone(), row.clone());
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
                .when(ix.is_multiple_of(2), |el| el.bg(p.table_bgc_stripe))
                .when(open || checked, |el| el.bg(p.table_bgc_selected))
                .hover(move |s| s.bg(hover))
                .role(Role::Row)
                .aria_label(SharedString::from(row.name.clone()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let event = if this.open.as_ref() == Some(&clicked.uid) { ListEvent::Close } else { ListEvent::Open(clicked.clone()) };
                    cx.emit(event);
                }))
                .when(self.has_marks(), |el| {
                    el.on_mouse_down(MouseButton::Right, cx.listener(move |_, event: &MouseDownEvent, _, cx| cx.emit(ListEvent::Menu(pressed.clone(), event.position))))
                })
                .when(open, |el| el.child(div().absolute().left_0().top_0().w(px(4.)).h_full().bg(p.primary)))
                .when(self.has_marks(), |el| el.child(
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
                ))
                .children(
                    self.columns
                        .iter()
                        .zip(row.cells.iter())
                        .enumerate()
                        .filter(|(ix, _)| self.is_shown(*ix))
                        .map(|(ix, (column, cell))| {
                            let content = match (&*column.id, cell) {
                                ("icon", _) => self.icons.as_ref().map_or_else(|| Empty.into_any_element(), |icons| crate::charts::picture(&cell.plain(), ui::ICON_SMALL, icons, cx)),
                                ("repository", Cell::Text(name)) if ["stable", "incubator"].contains(&&**name) => {
                                    div().text_color(if &**name == "stable" { p.helm_stable_repo } else { p.helm_incubator_repo }).child(SharedString::from(name.clone())).into_any_element()
                                }
                                (id, Cell::Meter(meter)) => render_meter(id, meter, cx),
                                _ => render_cell(ix, cell, now, cx),
                            };
                            self.cell_box(column).child(content)
                        }),
                )
                .when(self.compact.is_none(), |el| el.child(
                    div().flex_none().w(px(28.)).flex().items_center().justify_center().children(self.acts.then(||
                        // No tooltip here, because it would cover the menu.
                        div()
                            .id("row-menu")
                            .role(Role::Button)
                            .aria_label("Actions")
                            .child(ui::material("more_vert", ui::ICON_SMALL))
                            .on_click(cx.listener(move |_, event: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                cx.emit(ListEvent::Menu(asked.clone(), event.position()));
                            }))
                            .test_support()
                    )),
                ))
                .test_support(),
        )
    }

    /// The round buttons over the list. The one that deletes is there while rows are marked.
    fn render_buttons(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let count = self.marked().count();
        let remove = (count > 0).then(|| {
            let tip = format!("Remove selected items ({count})");
            round_button("remove-selected", "remove", tip, pal(cx).color_error).on_click(cx.listener(|this, _, _, cx| cx.emit(ListEvent::Remove(this.marked().cloned().collect())))).test_support()
        });
        let add = self.add.clone().map(|tip| round_button("add-item", "add", tip, pal(cx).primary).on_click(cx.listener(|_, _, _, cx| cx.emit(ListEvent::Add))).test_support());
        (remove.is_some() || add.is_some()).then(|| div().absolute().right(px(24.)).bottom(px(24.)).flex().gap(px(8.)).children(remove).children(add))
    }

    fn render_info(&self) -> String {
        let (shown, all) = (self.visible.len(), self.rows.len());
        match (self.filter.is_empty(), all) {
            (false, _) => format!("Filtered: {shown} / {all}"),
            (true, 1) => "1 item".into(),
            (true, _) => format!("{all} items"),
        }
    }
}

pub fn round_button(id: &'static str, icon: &'static str, tip: impl Into<SharedString>, color: Hsla) -> Stateful<Div> {
    let tip = tip.into();
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(40.))
        .rounded_full()
        .bg(color)
        .text_color(white())
        .shadow_lg()
        .cursor_pointer()
        // The row under the button gets no click.
        .occlude()
        .role(Role::Button)
        .aria_label(tip.clone())
        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
        .child(ui::material(icon, ui::ICON))
}

/// Seconds since the epoch.
pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).ok().and_then(|d| i64::try_from(d.as_secs()).ok()).unwrap_or_default()
}

pub fn render_cell<V: EventEmitter<ListEvent>>(ix: usize, cell: &Cell, now: i64, cx: &mut Context<V>) -> AnyElement {
    let p = pal(cx);
    match cell {
        Cell::Empty => Empty.into_any_element(),
        Cell::Meter(meter) => div().truncate().child(SharedString::from(meter.text.to_string())).into_any_element(),
        Cell::Text(text) | Cell::Number(_, text) => div().truncate().child(SharedString::from(text.clone())).into_any_element(),
        Cell::Namespace(name) => {
            let target = name.clone();
            link(ix, name, p.primary)
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(ListEvent::Namespace(target.clone()));
                }))
                .into_any_element()
        }
        Cell::Bool(value) => div()
            .text_color(if *value { p.color_success } else { p.color_error })
            .child(if *value { "True" } else { "False" })
            .into_any_element(),
        Cell::Age(created) => div().truncate().child(rens_core::format::age(now - created)).into_any_element(),
        Cell::Status(text, t) => {
            div().truncate().text_color(tone(*t, cx)).child(SharedString::from(text.clone())).into_any_element()
        }
        Cell::Link(text, target) => {
            let target = (**target).clone();
            link(ix, text, p.primary)
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(ListEvent::Follow(target.clone()));
                }))
                .into_any_element()
        }
        Cell::Tags(tags) => div()
            .flex()
            .gap(px(6.))
            .children(tags.iter().map(|(text, t)| div().text_color(tone(*t, cx)).child(SharedString::from(text.clone()))))
            .into_any_element(),
        Cell::Issue(issue) => render_issue(issue, now, cx),
        Cell::Bricks(bricks) => div().flex().gap(px(7.)).children(bricks.iter().map(|b| brick(b, cx))).into_any_element(),
    }
}

/// A warning icon. Its tip says what is wrong.
fn render_issue(issue: &Issue, now: i64, cx: &App) -> AnyElement {
    let tip = SharedString::from(match &issue.event {
        Some((text, time)) if *time > 0 => format!("{text}\n{} ago", rens_core::format::age(now - time)),
        Some((text, _)) => text.to_string(),
        None => issue.own.to_string(),
    });
    div()
        .id("issue")
        .role(Role::Image)
        .aria_label(tip.clone())
        .text_color(pal(cx).color_warning)
        .child(ui::material("warning_amber", ui::ICON_SMALLEST))
        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).max_w(px(500.)).build(window, cx))
        .test_support()
        .into_any_element()
}

/// A bar of what is in use, with what is asked for behind it, over the text.
pub fn render_meter(id: &str, meter: &Meter, cx: &App) -> AnyElement {
    let p = pal(cx);
    let color = match id {
        "cpu" => p.blue,
        "memory" => p.magenta,
        "disk" => p.golden,
        _ => p.primary,
    };
    let part = |value: f64| relative((value / meter.max).clamp(0., 1.) as f32);
    let bar = (meter.max > 0. && (meter.used.is_some() || meter.asked.is_some_and(|a| a > 0.))).then(|| {
        div()
            .relative()
            .w_full()
            .h(px(5.))
            .rounded(px(2.))
            .bg(p.line_progress_background)
            .children(meter.asked.map(|v| div().absolute().h_full().rounded(px(2.)).bg(color.opacity(0.5)).w(part(v))))
            .child(div().absolute().h_full().rounded(px(2.)).bg(color).w(part(meter.used.unwrap_or_default())))
    });
    let text = if meter.text.is_empty() { "N/A".into() } else { SharedString::from(meter.text.to_string()) };
    let tip = SharedString::from(meter.tip.to_string());
    div()
        .id(SharedString::from(format!("meter-{id}")))
        .w_full()
        .flex()
        .flex_col()
        .items_end()
        .gap(px(4.))
        .children(bar)
        .child(div().text_size(px(12.)).line_height(px(12.)).whitespace_nowrap().child(text))
        .when(!tip.is_empty(), |el| el.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)))
        .into_any_element()
}

pub fn brick(brick: &Brick, cx: &App) -> Div {
    let color = tone(brick.tone, cx);
    div().size(px(8.)).rounded(px(2.)).map(|el| if brick.filled { el.bg(color) } else { el.border_1().border_color(color) })
}

/// `by` is a column and whether the smallest value comes first. No two rows are equal.
fn order(a: &Row, b: &Row, (column, ascending): (usize, bool)) -> std::cmp::Ordering {
    let order = match (a.cells.get(column), b.cells.get(column)) {
        (Some(a), Some(b)) => a.compare(b),
        _ => std::cmp::Ordering::Equal,
    };
    let order = if ascending { order } else { order.reverse() };
    order.then_with(|| a.uid.cmp(&b.uid))
}

/// Runs `fill` on all rows. `visible` is empty after that, because a row that it shares would be copied.
fn fill_all(rows: &mut HashMap<Arc<str>, Arc<Row>>, visible: &mut Vec<Arc<Row>>, fill: impl Fn(&mut Row)) {
    visible.clear();
    rows.values_mut().for_each(|row| fill(Arc::make_mut(row)));
}

/// Removes a row from a sorted list. `false` when it is not there.
fn take(rows: &mut Vec<Arc<Row>>, old: &Row, by: (usize, bool)) -> bool {
    let at = rows.partition_point(|row| order(row, old, by).is_lt());
    let is_there = rows.get(at).is_some_and(|row| row.uid == old.uid);
    if is_there {
        rows.remove(at);
    }
    is_there
}

/// Adds a row to a sorted list.
fn put(rows: &mut Vec<Arc<Row>>, new: Arc<Row>, by: (usize, bool)) {
    let at = rows.partition_point(|row| order(row, &new, by).is_lt());
    rows.insert(at, new);
}

fn link(ix: usize, text: &Arc<str>, color: Hsla) -> Stateful<Div> {
    div().id(("link", ix)).truncate().underline().text_color(color).child(SharedString::from(text.clone()))
}

impl Render for ListView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now();
        let p = pal(cx);
        let count = self.visible.len();
        let note = match &self.error {
            Some(error) => Some((error.clone(), p.color_error)),
            None if !self.loaded && count == 0 => Some(("Loading ...".into(), p.text_color_secondary)),
            None if count == 0 => Some(("Item list is empty".into(), p.text_color_secondary)),
            None => None,
        };
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(p.content_color)
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<Resize>, _, cx| {
                let column = event.drag(cx).0;
                this.resize(column, event.event.position.x, cx);
            }))
            .on_drop(cx.listener(|_, _: &Resize, _, cx| cx.emit(ListEvent::Layout)))
            .when(self.compact.is_none(), |el| el.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(16.))
                    .p(px(16.))
                    .child(div().text_size(px(16.)).text_color(p.text_color_tertiary).child(self.title.clone()))
                    .child(div().flex_1().text_center().child(self.render_info()))
                    .children(self.filters.clone())
                    .child(div().w(px(220.)).child(Input::new(&self.search).cleanable(true).suffix(ui::material("search", ui::ICON_SMALLEST)))),
            ))
            .child(self.render_head(cx))
            // An error does not hide the rows that are already here.
            .children(note.map(|(text, color)| div().flex_none().p(px(16.)).text_center().text_color(color).child(text)))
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
            .children(self.render_buttons(cx))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use rens_core::model::{Cell, Row};

    use super::{fill_all, order, put, take};

    fn row(uid: usize, value: usize) -> Arc<Row> {
        let kind = rens_core::kinds::KINDS.iter().find(|k| k.api.kind == "Namespace").unwrap();
        let mut row = kind.row(&serde_json::json!({"metadata": {"name": "n", "uid": uid.to_string()}}));
        row.cells = [Cell::text(format!("pod-{value}")), Cell::int(value as i64 % 3)].into();
        Arc::new(row)
    }

    #[test]
    fn a_fill_does_not_copy_the_rows() {
        let mut rows: HashMap<_, _> = (0..50).map(|i| row(i, i)).map(|r| (r.uid.clone(), r)).collect();
        let mut visible: Vec<_> = rows.values().cloned().collect();
        let places: HashMap<_, _> = rows.iter().map(|(uid, r)| (uid.clone(), Arc::as_ptr(r))).collect();
        fill_all(&mut rows, &mut visible, |row| row.cells[1] = Cell::int(7));
        assert!(rows.iter().all(|(uid, r)| Arc::as_ptr(r) == places[uid] && r.cells[1] == Cell::int(7)));
    }

    #[test]
    fn changed_rows_go_to_their_place() {
        for by in [(0, true), (0, false), (1, true), (1, false), (9, true)] {
            let mut all: Vec<_> = (0..50).map(|i| row(i, i * 7 % 50)).collect();
            let mut sorted = all.clone();
            sorted.sort_by(|a, b| order(a, b, by));
            for i in 0..200 {
                let at = i * 13 % 50;
                let new = row(at, i * 31 % 70);
                assert!(take(&mut sorted, &all[at], by));
                assert!(!take(&mut sorted, &all[at], by));
                put(&mut sorted, new.clone(), by);
                all[at] = new;
                let mut wanted = all.clone();
                wanted.sort_by(|a, b| order(a, b, by));
                assert!(sorted == wanted);
            }
        }
    }
}
