//! The charts of Helm: the rows of their list, the panel with the README and the tabs that install and upgrade.

use std::collections::BTreeMap;
use std::sync::Arc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::input::{Editor, EditorState, Input, InputState};
use gpui_kit::component::searchable_list::{SearchableListItem, SearchableVec};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{Disableable as _, IndexPath, Sizable as _, WindowExt as _};
use gpui_kit::prelude::*;
use gpui_kit::*;
use rens_core::helm::{self, Change, Chart, Helm, Release, Version};
use rens_core::kinds::Column;
use rens_core::model::{Cell, Row};
use serde_json::Value;

use crate::dock::{Dock, ShowRelease};
use crate::drawer::{frame, item, link};
use crate::edit::{TabEvent, Unsaved};
use crate::helm::{column, text, uid};
use crate::icons::Icons;
use crate::list::ListEvent;
use crate::theme::{ActiveTheme, pal};
use crate::ui::{self, px};

pub const TABLE: &str = "helm_charts";

pub fn columns() -> Arc<[Column]> {
    [
        ("icon", "", 0., false),
        ("name", "Name", 1.3, true),
        ("description", "Description", 2.5, false),
        ("version", "Version", 1., false),
        ("app-version", "App Version", 1., false),
        ("repository", "Repository", 1., true),
    ]
    .map(column)
    .into()
}

pub fn row(chart: &Chart) -> Arc<Row> {
    let version = &chart.newest;
    let own = |text: &Option<String>| text.clone().unwrap_or_default();
    let keywords: Vec<_> = version.keywords.iter().flatten().flatten().map(String::as_str).collect();
    Arc::new(Row {
        uid: format!("{}/{}", chart.repository, version.name).into(),
        name: version.name.as_str().into(),
        namespace: None,
        search: format!("{} {} {}", version.version, own(&version.app_version), keywords.join(" ")).to_lowercase().into(),
        cells: [
            Cell::text(own(&version.icon)),
            Cell::text(version.name.as_str()),
            // A line of the list has no place for more.
            Cell::text(own(&version.description).lines().next().unwrap_or_default()),
            Cell::text(version.version.as_str()),
            Cell::text(own(&version.app_version)),
            Cell::Text(chart.repository.clone()),
        ]
        .into(),
        labels: Box::default(),
        owners: Box::default(),
        claims: Box::default(),
    })
}

/// One line of a list to choose from.
#[derive(Clone, Default)]
pub struct Choice {
    pub title: SharedString,
    /// It is only shown, such as a deprecated version.
    pub off: bool,
    pub checked: bool,
}

impl SearchableListItem for Choice {
    type Value = SharedString;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let check = self.checked.then(|| div().ml_auto().child(ui::material("check", ui::ICON_SMALLEST)));
        div().w_full().flex().items_center().gap(px(8.)).when(self.off, |el| el.line_through()).child(self.title.clone()).children(check)
    }

    fn value(&self) -> &SharedString {
        &self.title
    }

    fn disabled(&self) -> bool {
        self.off
    }
}

pub type Choices = SelectState<SearchableVec<Choice>>;

pub fn choices<V: 'static>(window: &mut Window, cx: &mut Context<V>) -> Entity<Choices> {
    cx.new(|cx| SelectState::new(SearchableVec::new(Vec::new()), None, window, cx).searchable(true))
}

pub fn fill(state: &Entity<Choices>, items: Vec<Choice>, chosen: Option<usize>, window: &mut Window, cx: &mut App) {
    state.update(cx, |state, cx| {
        state.set_items(SearchableVec::new(items), window, cx);
        state.set_selected_index(chosen.map(|row| IndexPath::default().row(row)), window, cx);
    });
}

/// The panel with the details of a chart.
pub struct ChartDrawer {
    dock: Entity<Dock>,
    repository: Arc<str>,
    name: String,
    /// The chosen version.
    shown: Version,
    versions: Vec<Version>,
    choices: Entity<Choices>,
    readme: Option<Result<SharedString, SharedString>>,
    icons: Entity<Icons>,
    note: Option<SharedString>,
    scroll: ScrollHandle,
    _versions: Task<()>,
    _readme: Task<()>,
    _choice: Subscription,
}

impl EventEmitter<ListEvent> for ChartDrawer {}

impl ChartDrawer {
    pub fn new(dock: Entity<Dock>, chart: &Chart, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let choices = choices(window, cx);
        let _choice = cx.subscribe_in(&choices, window, |this, _, SelectEvent::Confirm(title), _, cx| {
            if let Some(version) = title.as_ref().and_then(|t| this.versions.iter().find(|v| v.version == **t)) {
                this.shown = version.clone();
                this.load_readme(cx);
            }
        });
        let (repository, name) = (chart.repository.clone(), chart.newest.name.clone());
        let asked = (repository.clone(), name.clone());
        let work = dock.update(cx, |dock, cx| dock.with_helm(move |helm| async move { helm.versions(Some(&asked.0), &asked.1).await }, cx));
        let _versions = cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            // The panel can be closed before the answer comes.
            _ = this.update_in(cx, |this: &mut Self, window, cx| {
                match result {
                    Ok(versions) => {
                        this.versions = versions.into_iter().map(|(_, v)| v).collect();
                        let items = this.versions.iter().map(|v| Choice { title: v.version.clone().into(), off: v.is_deprecated(), ..Choice::default() }).collect();
                        let chosen = this.versions.iter().position(|v| v.version == this.shown.version).unwrap_or_default();
                        fill(&this.choices, items, Some(chosen), window, cx);
                    }
                    Err(error) => this.note = Some(error.into()),
                }
                cx.notify();
            });
        });
        let icons = cx.new(|cx| Icons::new(200, cx));
        cx.observe(&icons, |_, _, cx| cx.notify()).detach();
        let mut this = Self {
            dock,
            repository,
            name,
            shown: chart.newest.clone(),
            versions: Vec::new(),
            choices,
            readme: None,
            icons,
            note: None,
            scroll: ScrollHandle::new(),
            _versions,
            _readme: Task::ready(()),
            _choice,
        };
        this.load_readme(cx);
        this
    }

    fn full_name(&self) -> String {
        format!("{}/{}", self.repository, self.name)
    }

    fn load_readme(&mut self, cx: &mut Context<Self>) {
        self.readme = None;
        let (chart, version) = (self.full_name(), self.shown.version.clone());
        let work = self.dock.update(cx, |dock, cx| dock.with_helm(move |helm| async move { helm.show("readme", &chart, &version).await }, cx));
        self._readme = cx.spawn(async move |this, cx| {
            let result = work.await;
            // The panel can be closed before the answer comes.
            _ = this.update(cx, |this, cx| {
                this.readme = Some(result.map(Into::into).map_err(Into::into));
                cx.notify();
            });
        });
        cx.notify();
    }
}

fn readme_view(version: &str, text: SharedString, cx: &App) -> TextView {
    let p = pal(cx);
    let code = StyleRefinement::default().bg(p.helm_description_code_background).text_color(p.text_color_accent);
    TextView::markdown(SharedString::from(format!("readme-{version}")), text).selectable(true).inline_code_style(code).on_link_click(|url, _, _, cx| open_url(url, cx))
}

impl Render for ChartDrawer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let version = &self.shown;
        let install = Button::new("install").primary().label("Install").on_click(cx.listener(|this, _, window, cx| {
            let (repository, version) = (this.repository.clone(), this.shown.clone());
            this.dock.update(cx, |dock, cx| install(dock, repository, version, window, cx));
            cx.emit(ListEvent::Close);
        }));
        let select = div().w(px(240.)).child(Select::new(&self.choices).id("chart-version").accessibility_label("Version").small().menu_max_h(px(320.)).disabled(self.versions.is_empty()));
        let home = version.home.clone().filter(|h| !h.is_empty()).map(|home| {
            let target = home.clone();
            link("home".into(), home, p.primary).on_click(move |_, _, cx| open_url(&target, cx)).test_support()
        });
        let maintainers = version.maintainers.iter().flatten().map(|m| {
            let (name, email) = (m.name.clone().unwrap_or_default(), m.email.clone().unwrap_or_default());
            div().child(if email.is_empty() { name } else { format!("{name}<{email}>") })
        });
        let keywords: Vec<_> = version.keywords.iter().flatten().flatten().map(|k| div().px(px(6.)).py(px(3.)).rounded(px(3.)).bg(p.color_vague).child(k.clone())).collect();
        let intro = div()
            .flex()
            .items_start()
            .gap(px(16.))
            .child(div().flex_none().p(px(8.)).rounded(px(3.)).bg(p.helm_logo_background).child(picture(version.icon.as_deref().unwrap_or_default(), 100., &self.icons, cx)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .justify_between()
                            .gap(px(16.))
                            .pb(px(8.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(p.text_color_accent)
                            .child(div().flex_1().min_w_0().child(version.description.clone().unwrap_or_default()))
                            .child(install),
                    )
                    .child(item("Version", select, cx))
                    .child(item("Home", div().children(home), cx))
                    .child(item("Maintainers", div().children(maintainers), cx))
                    .when(!keywords.is_empty(), |el| el.child(item("Keywords", div().flex().flex_wrap().gap(px(4.)).children(keywords), cx))),
            );
        let readme = match &self.readme {
            None => div().flex().justify_center().p(px(24.)).child(Spinner::new()),
            Some(Ok(text)) if text.trim().is_empty() => div().text_color(p.text_color_secondary).child("The chart has no README."),
            // The id has the version, because the view keeps the text of its first frame.
            Some(Ok(text)) => div().child(readme_view(&version.version, text.clone(), cx)),
            Some(Err(error)) => div().text_color(p.color_error).child(format!("The README cannot be loaded: {error}")),
        };
        let content = vec![intro.into_any_element(), div().mt(px(16.)).child(readme).into_any_element()];
        frame(format!("Chart: {}", self.full_name()), Vec::new(), self.note.clone(), &self.scroll, content, cx)
    }
}

/// A chart comes from the internet, so its links open only web pages.
fn open_url(url: &str, cx: &mut App) {
    if url.starts_with("https://") || url.starts_with("http://") {
        cx.open_url(url);
    }
}

/// The picture of a chart, or the one of Helm.
pub fn picture(url: &str, size: f32, icons: &Entity<Icons>, cx: &mut App) -> AnyElement {
    match icons.update(cx, |icons, cx| icons.get(url, cx)) {
        Some(image) => img(image).flex_none().size(px(size)).object_fit(ObjectFit::Contain).into_any_element(),
        None => ui::svg_icon("helm", size).text_color(pal(cx).text_color_secondary).into_any_element(),
    }
}

enum Mode {
    Install {
        namespace: Entity<Choices>,
        name: Entity<InputState>,
        /// The namespace and the name of the new release, and what Helm printed.
        done: Option<(String, String, SharedString)>,
        _version: Subscription,
    },
    Upgrade(Arc<Release>),
}

/// A tab that installs a chart or upgrades a release.
pub struct ChartTab {
    dock: Entity<Dock>,
    mode: Mode,
    chart: String,
    /// The versions and their repositories, in the order of `choices`.
    versions: Vec<(Arc<str>, Version)>,
    choices: Entity<Choices>,
    force: bool,
    values: Entity<EditorState>,
    /// The text of the editor before the changes of the user. `None` while it loads.
    saved: Option<String>,
    /// The values of the chart and the ones of the user that `saved` was made of. The version of the chart can be another one now.
    base: (Value, Value),
    busy: bool,
    error: Option<SharedString>,
    _versions: Task<()>,
    _values: Task<()>,
    _work: Task<()>,
}

impl EventEmitter<TabEvent> for ChartTab {}

impl Unsaved for ChartTab {
    fn is_changed(&self, cx: &App) -> bool {
        let is_done = matches!(self.mode, Mode::Install { done: Some(_), .. });
        !is_done && self.saved.as_ref().is_some_and(|saved| *saved != *self.values.read(cx).value())
    }
}

impl Focusable for ChartTab {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.values.focus_handle(cx)
    }
}

impl ChartTab {
    fn new(dock: Entity<Dock>, mode: Mode, chart: String, choices: Entity<Choices>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let values = cx.new(|cx| ui::yaml_editor(window, cx));
        Self {
            dock,
            mode,
            chart,
            versions: Vec::new(),
            choices,
            force: false,
            values,
            saved: None,
            base: (Value::Null, Value::Null),
            busy: false,
            error: None,
            _versions: Task::ready(()),
            _values: Task::ready(()),
            _work: Task::ready(()),
        }
    }

    /// Loads the versions. `first` finds the one that is chosen at the start.
    fn load_versions(&mut self, repository: Option<Arc<str>>, first: impl FnOnce(&[(Arc<str>, Version)]) -> usize + 'static, window: &mut Window, cx: &mut Context<Self>) {
        let (chart, with_repository) = (self.chart.clone(), repository.is_none());
        let work = self.dock.update(cx, |dock, cx| dock.with_helm(move |helm| async move { helm.versions(repository.as_deref(), &chart).await }, cx));
        self._versions = cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            // The tab can be closed before the answer comes.
            _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(versions) if versions.is_empty() => {
                        this.error = Some(format!("No Helm repository has the chart {}. Add its repository on the page Charts.", this.chart).into());
                    }
                    Ok(versions) => {
                        let title = |(repository, v): &(Arc<str>, Version)| if with_repository { format!("{repository}/{}-{}", v.name, v.version) } else { v.version.clone() };
                        let items = versions.iter().map(|v| Choice { title: title(v).into(), off: v.1.is_deprecated(), ..Choice::default() }).collect();
                        fill(&this.choices, items, Some(first(&versions)), window, cx);
                        this.versions = versions;
                    }
                    Err(error) => this.error = Some(error.into()),
                }
                cx.notify();
            });
        });
    }

    fn chosen(&self, cx: &App) -> Option<&(Arc<str>, Version)> {
        // A search in the list changes the numbers of its lines, so the title finds the version.
        let title = self.choices.read(cx).selected_value()?.clone();
        self.versions.iter().find(|(repository, v)| *title == *v.version || *title == *format!("{repository}/{}-{}", v.name, v.version))
    }

    fn show_values(&mut self, result: Result<(String, (Value, Value)), String>, window: &mut Window, cx: &mut Context<Self>) {
        match result {
            Ok((text, base)) => {
                self.base = base;
                self.values.update(cx, |editor, cx| editor.set_value(text, window, cx));
                // The editor can change the ends of lines.
                self.saved = Some(self.values.read(cx).value().to_string());
            }
            Err(error) => self.error = Some(error.into()),
        }
        cx.notify();
    }

    /// Loads the values of a version of the chart. The text of the user stays.
    fn load_chart_values(&mut self, chart: String, version: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_changed(cx) {
            return;
        }
        self.saved = None;
        self.error = None;
        let work = self.dock.update(cx, |dock, cx| dock.with_helm(move |helm| async move { helm.show("values", &chart, &version).await }, cx));
        self._values = cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            // The tab can be closed before the answer comes.
            _ = this.update_in(cx, |this, window, cx| {
                // Helm can read a file that Rens cannot. Then all of the text goes to Helm.
                let result = result.map(|text| { let defaults = helm::read_values(&text).unwrap_or_default(); (text, (defaults, Value::Null)) });
                this.show_values(result, window, cx);
            });
        });
        cx.notify();
    }

    fn run(&mut self, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((repository, version)) = self.chosen(cx).filter(|_| !self.busy && self.saved.is_some()) else { return };
        let (chart, version, text) = (format!("{repository}/{}", version.name), version.version.clone(), self.values.read(cx).value().to_string());
        let force = self.force;
        // A text without changes needs no reading.
        let values = if self.base.1.is_null() && !self.is_changed(cx) { Ok(String::new()) } else { helm::overrides(&self.base.0, &self.base.1, &text) };
        let values = match values {
            Ok(values) => values,
            Err(error) => {
                self.error = Some(error.to_string().into());
                return cx.notify();
            }
        };
        match &self.mode {
            Mode::Upgrade(release) => {
                let release = release.clone();
                let done = format!("Release {} successfully upgraded to version {version}", release.name);
                let change = Change { name: release.name.to_string(), namespace: release.namespace.as_deref().unwrap_or_default().into(), chart, version, values, force };
                let work = self.dock.update(cx, |dock, cx| dock.change_release(move |helm: Helm| async move { helm.upgrade(change, &release.kind).await }, move |()| done, window, cx));
                self._work = cx.spawn(async move |this, cx| {
                    let result = work.await;
                    _ = this.update(cx, |this, cx| {
                        this.busy = false;
                        match result {
                            Ok(()) if close => cx.emit(TabEvent::Saved),
                            Ok(()) => this.saved = Some(text),
                            Err(error) => this.error = Some(error.into()),
                        }
                        cx.notify();
                    });
                });
            }
            Mode::Install { namespace, name, .. } => {
                let Some(namespace) = namespace.read(cx).selected_value().map(ToString::to_string) else { return };
                let change = Change { name: name.read(cx).value().trim().to_owned(), namespace: namespace.clone(), chart, version, values, force };
                let done = |(name, _): &(String, String)| format!("Release {name} installed.");
                let work = self.dock.update(cx, |dock, cx| dock.change_release(move |helm: Helm| async move { helm.install(change).await }, done, window, cx));
                self._work = cx.spawn(async move |this, cx| {
                    let result = work.await;
                    _ = this.update(cx, |this, cx| {
                        this.busy = false;
                        match (result, &mut this.mode) {
                            (Ok((name, log)), Mode::Install { done, .. }) => *done = Some((namespace, name, log.into())),
                            (Ok(_), Mode::Upgrade(_)) => {}
                            (Err(error), _) => this.error = Some(error.into()),
                        }
                        cx.notify();
                    });
                });
            }
        }
        (self.busy, self.error) = (true, None);
        cx.notify();
    }

    fn render_done(&self, namespace: &str, name: &str, log: &SharedString, cx: &mut Context<Self>) -> Div {
        let (namespace, name, log) = (namespace.to_owned(), name.to_owned(), log.clone());
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .child(div().text_color(pal(cx).color_success).child(ui::material("check", 40.)))
            .child("Installation complete!")
            .child(
                div()
                    .flex()
                    .gap(px(12.))
                    .child(Button::new("view-release").primary().label("View Helm Release").on_click(cx.listener(move |this, _, _, cx| {
                        this.dock.update(cx, |_, cx| cx.emit(ShowRelease { namespace: namespace.clone(), name: name.clone() }));
                        cx.emit(TabEvent::Saved);
                    })))
                    .child(Button::new("show-notes").outline().label("Show Notes").on_click(move |_, window, cx| {
                        let log = log.clone();
                        window.open_alert_dialog(cx, move |dialog, _, _| {
                            let text = div().id("install-log").max_h(px(420.)).overflow_y_scroll().font_family("RobotoMono Nerd Font").text_size(px(12.)).child(log.clone());
                            dialog.title("Helm Chart Install").width(px(720.)).child(text).button_props(DialogButtonProps::default().ok_text("Close"))
                        });
                    })),
            )
    }
}

impl Render for ChartTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Mode::Install { done: Some((namespace, name, log)), .. } = &self.mode {
            return self.render_done(&namespace.clone(), &name.clone(), &log.clone(), cx);
        }
        let p = pal(cx);
        let ready = !self.busy && self.saved.is_some() && !self.versions.is_empty();
        let badge = |name: &'static str, value: String| {
            div().flex().flex_none().items_center().gap(px(8.)).child(name).child(div().px(px(6.)).py(px(2.)).rounded(px(3.)).bg(p.dock_badge_background).child(value))
        };
        let select = |state: &Entity<Choices>, id: &'static str, width: f32| {
            div().flex_none().w(px(width)).child(Select::new(state).id(id).accessibility_label(id).small().menu_max_h(px(320.)))
        };
        let info = match &self.mode {
            Mode::Install { namespace, name, .. } => div()
                .child("Version")
                .child(select(&self.choices, "Version", 160.))
                .child("Namespace")
                .child(select(namespace, "Namespace", 180.))
                .child(div().w(px(180.)).child(Input::new(name).small().aria_label("Release name"))),
            Mode::Upgrade(release) => div()
                .child(badge("Release", release.name.to_string()))
                .child(badge("Namespace", release.namespace.as_deref().unwrap_or_default().to_owned()))
                .child(badge("Version", release.version.to_string()))
                .child("Upgrade version")
                .child(select(&self.choices, "Upgrade version", 320.)),
        };
        let force = self.force;
        let check = ui::check("force-conflicts", "Force conflicts", force, cx).on_click(cx.listener(move |this, _, _, cx| {
            this.force = !force;
            cx.notify();
        }));
        let (verb, waiting, both) = match self.mode {
            Mode::Install { .. } => ("Install", "Installing...", false),
            Mode::Upgrade(_) => ("Upgrade", "Updating..", true),
        };
        let main = Button::new("chart-run").compact().disabled(!ready).label(verb).on_click(cx.listener(|this, _, window, cx| this.run(false, window, cx)));
        let body = match (&self.saved, &self.error) {
            (None, None) => div().flex().items_center().justify_center().child(Spinner::new()),
            (None, Some(_)) => div(),
            (Some(_), _) => div().bg(cx.global::<ActiveTheme>().editor_background).child(Editor::new(&self.values).appearance(false).h(relative(1.))),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .px(px(16.))
                    .py(px(8.))
                    .bg(p.dock_info_background)
                    .child(info.flex_1().min_w_0().flex().flex_wrap().items_center().gap(px(8.)).child(check.test_support()))
                    .when(self.busy, |el| el.child(div().text_color(p.text_color_secondary).child(waiting)))
                    .child(Button::new("chart-cancel").ghost().compact().label("Cancel").on_click(cx.listener(|_, _, _, cx| cx.emit(TabEvent::Cancelled))))
                    .child(if both { main.outline() } else { main.primary() })
                    .when(both, |el| {
                        el.child(Button::new("chart-run-close").primary().compact().disabled(!ready).label("Upgrade & Close").on_click(cx.listener(|this, _, window, cx| this.run(true, window, cx))))
                    }),
            )
            .children(self.error.clone().map(|e| div().id("chart-error").flex_none().max_h(px(120.)).overflow_y_scroll().px(px(16.)).py(px(8.)).text_color(p.color_error).child(e)))
            .child(body.flex_1().min_h_0())
    }
}

/// Opens the tab that installs a version of a chart.
pub fn install(dock: &mut Dock, repository: Arc<str>, version: Version, window: &mut Window, cx: &mut Context<Dock>) {
    let Some(link) = dock.link.clone() else { return };
    let title = format!("Helm Install: {repository}/{}", version.name);
    let this = cx.entity();
    let view = cx.new(|cx| {
        let versions = choices(window, cx);
        let _version = cx.subscribe_in(&versions, window, |this: &mut ChartTab, _, _: &SelectEvent<SearchableVec<Choice>>, window, cx| {
            let chosen = this.chosen(cx).map(|(repository, v)| (format!("{repository}/{}", v.name), v.version.clone()));
            if let Some((chart, version)) = chosen {
                this.load_chart_values(chart, version, window, cx);
            }
        });
        let mut names = link.cluster.namespaces.clone();
        names.sort();
        if names.is_empty() {
            names.push("default".into());
        }
        let namespace = choices(window, cx);
        let chosen = names.iter().position(|n| n == "default").unwrap_or_default();
        fill(&namespace, names.into_iter().map(|n| Choice { title: n.into(), ..Choice::default() }).collect(), Some(chosen), window, cx);
        // Helm refuses a name of more than 53 letters. Freelens allows 50.
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name (optional)").validate(|text, _| text.len() <= 50));
        let mode = Mode::Install { namespace, name, done: None, _version };
        let tab = ChartTab::new(this, mode, version.name.clone(), versions, window, cx);
        // The dock makes this tab now, so it cannot be asked for Helm before that ends.
        cx.defer_in(window, move |tab, window, cx| {
            let wanted = version.version.clone();
            tab.load_versions(Some(repository.clone()), move |all| all.iter().position(|(_, v)| v.version == wanted).unwrap_or_default(), window, cx);
            tab.load_chart_values(format!("{repository}/{}", version.name), version.version, window, cx);
        });
        tab
    });
    dock.open_view(None, title, "install", view, window, cx);
}

/// Opens the tab that upgrades a release, or shows the one that is open.
pub fn upgrade(dock: &mut Dock, release: Arc<Release>, window: &mut Window, cx: &mut Context<Dock>) {
    let (key, this, Some(link)) = (format!("upgrade:{}", uid(&release)), cx.entity(), dock.link.clone()) else { return };
    if dock.show(&key, cx) {
        return;
    }
    let title = format!("Helm Upgrade: {}", release.name);
    let view = cx.new(|cx| {
        let versions = choices(window, cx);
        let mut tab = ChartTab::new(this, Mode::Upgrade(release.clone()), release.chart.to_string(), versions, window, cx);
        let details = crate::helm::load(&link.cluster, &release);
        tab._values = cx.spawn_in(window, async move |this, cx| {
            let details = details.await.map_err(|e| e.to_string());
            // The tab can be closed before the answer comes.
            _ = this.update_in(cx, |this: &mut ChartTab, window, cx| {
                if let Ok(details) = &details {
                    let chart = details.chart.clone();
                    // The newest version of the repository that the release came from, or of any other one.
                    let first = move |all: &[(Arc<str>, Version)]| {
                        let own = helm::source(all, &chart).map(|(repository, _)| repository.clone());
                        let usable = |own: Option<&Arc<str>>| all.iter().position(|(r, v)| !v.is_deprecated() && own.is_none_or(|o| o == r));
                        usable(own.as_ref()).or_else(|| usable(None)).unwrap_or_default()
                    };
                    this.load_versions(None, first, window, cx);
                }
                this.show_values(details.and_then(|d| Ok((text(&d.all)?, (d.defaults, d.own)))), window, cx);
            });
        });
        tab
    });
    dock.open_view(Some(key), title, "refresh", view, window, cx);
}

/// The charts of an answer, by the uid of their rows.
pub fn by_uid(charts: Vec<Chart>) -> BTreeMap<Arc<str>, Chart> {
    charts.into_iter().map(|c| (row(&c).uid.clone(), c)).collect()
}

#[cfg(test)]
mod tests {
    use gpui_kit::prelude::*;
    use gpui_kit::{Context, TestAppContext, Window, test::TestWindowExt};

    struct Readme(String);

    impl Render for Readme {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            super::readme_view("1", self.0.clone().into(), cx)
        }
    }

    /// The README comes from the internet, and an overflow of the stack ends the app.
    #[gpui_kit::test]
    fn a_readme_with_deep_quotes_does_not_end_the_app(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let (_, window) = crate::store::test_window(profile.path(), cx, |_, _| Readme(">".repeat(2_000) + " text"));
        cx.update_window(window.into(), |_, window, cx| window.render_frame(cx)).unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| window.render_frame(cx)).unwrap();
    }
}
