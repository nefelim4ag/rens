//! The releases of Helm: the rows of their list, the panel with the details and what changes a release.

use std::sync::Arc;

use futures::StreamExt as _;
use futures::channel::oneshot;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Disableable as _, WindowExt as _};
use gpui_kit::prelude::*;
use gpui_kit::*;
use rens_core::actions::{Target, ask, run};
use rens_core::cluster::Cluster;
use rens_core::helm::{self, Change, Details, Helm, Release, Revision};
use rens_core::kinds::{Column, group_of};
use rens_core::rights::ReleaseChange;
use rens_core::model::{Cell, ObjectRef, Row, Tone};
use rens_core::{edit, format, json};
use serde_json::Value;

use crate::charts;
use crate::dock::Dock;
use crate::act::denied;
use crate::drawer::{action, denied_action, frame, item, link, read_only, title_bar};
use crate::list::{ListEvent, now};
use crate::store::store;
use crate::theme::{ActiveTheme, pal, tone};
use crate::ui::{self, px};

pub const TABLE: &str = "helm_releases";

pub fn column((id, title, grow, sortable): (&'static str, &'static str, f32, bool)) -> Column {
    Column { id: id.into(), title: title.into(), grow, sortable, hidden: false, right: false }
}

pub fn columns() -> Arc<[Column]> {
    [
        ("name", "Name", 1., true),
        ("namespace", "Namespace", 1., true),
        ("chart", "Chart", 1., true),
        ("revision", "Revision", 1., true),
        ("version", "Version", 1., false),
        ("app-version", "App Version", 1., false),
        ("status", "Status", 1., true),
        ("updated", "Updated", 1., true),
    ]
    .map(column)
    .into()
}

/// Names a release in the cluster. The object that has it changes with each revision.
pub fn uid(release: &Release) -> String {
    format!("{}/{}", release.namespace.as_deref().unwrap_or_default(), release.name)
}

fn namespace(release: &Release) -> String {
    release.namespace.as_deref().unwrap_or_default().to_owned()
}

/// `pending-install` as `Pending-install`, and its colour.
fn status(release: &Release) -> (String, Tone) {
    let tone = match &*release.status {
        "deployed" => Tone::Success,
        "failed" => Tone::Error,
        "uninstalling" => Tone::Warning,
        s if s.starts_with("pending-") => Tone::Info,
        _ => Tone::Plain,
    };
    let mut text = release.status.chars();
    (text.next().map(|c| c.to_uppercase().chain(text).collect()).unwrap_or_default(), tone)
}

pub fn row(release: &Release) -> Arc<Row> {
    let (status, tone) = status(release);
    Arc::new(Row {
        uid: uid(release).into(),
        name: release.name.clone(),
        namespace: release.namespace.clone(),
        search: format!("{} {} {status}", release.chart, release.version).to_lowercase().into(),
        cells: [
            Cell::Text(release.name.clone()),
            Cell::Namespace(release.namespace.clone().unwrap_or_default()),
            Cell::Text(release.chart.clone()),
            Cell::int(release.revision),
            Cell::Text(release.version.clone()),
            Cell::Text(release.app_version.clone()),
            Cell::Status(status.into(), tone),
            Cell::Age(release.updated),
        ]
        .into(),
        labels: Box::default(),
        owners: Box::default(),
        claims: Box::default(),
    })
}

type Act = fn(&mut Dock, Arc<Release>, &mut Window, &mut Context<Dock>);

/// What the user can do with a release: the icon, the title, the kind of the change and the work.
fn actions(release: &Release) -> Vec<(&'static str, &'static str, ReleaseChange, Act)> {
    let mut out: Vec<(&str, &str, ReleaseChange, Act)> = Vec::new();
    if release.revision > 1 {
        out.push(("history", "Rollback", ReleaseChange::Upgrade, |dock, release, window, cx| dock.rollback_dialog(release, window, cx)));
    }
    out.push(("refresh", "Upgrade", ReleaseChange::Upgrade, |dock, release, window, cx| charts::upgrade(dock, release, window, cx)));
    out.push(("delete", "Delete", ReleaseChange::Uninstall, |dock, release, window, cx| dock.uninstall(vec![release], window, cx)));
    out
}

pub fn popup(dock: &Entity<Dock>, release: &Arc<Release>, window: &mut Window, cx: &mut App) -> Entity<PopupMenu> {
    let (dock, release) = (dock.downgrade(), release.clone());
    PopupMenu::build(window, cx, move |mut menu, _, cx| {
        // The cluster can be disconnected while the menu opens.
        let cluster = dock.upgrade().and_then(|dock| Some(dock.read(cx).link.as_ref()?.cluster.clone()));
        for (icon, title, change, act) in actions(&release) {
            if cluster.as_ref().is_some_and(|cluster| cluster.is_release_denied(change, &release)) {
                menu = menu.item(ui::menu_item(icon, denied(title)).disabled(true));
                continue;
            }
            let (dock, release) = (dock.clone(), release.clone());
            // The cluster can be disconnected while the menu is open.
            menu = menu.item(ui::menu_item(icon, title).on_click(move |_, window, cx| _ = dock.update(cx, |dock, cx| act(dock, release.clone(), window, cx))));
        }
        menu
    })
}

impl Dock {
    /// Runs work with Helm. Once started it ends also when nobody waits for its answer.
    pub fn with_helm<T: Send + 'static, F>(&self, work: impl FnOnce(Helm) -> F + Send + 'static, cx: &mut Context<Self>) -> Task<Result<T, String>>
    where
        F: Future<Output = rens_core::Result<T>> + Send + 'static,
    {
        let (cli, server_side) = (self.cli(cx), store(cx).read(cx).state.preferences.helm_server_side);
        cx.spawn(async move |_, _| {
            let cli = cli.await?;
            run(async move { work(Helm::new(cli, server_side)?).await }).await.map_err(|e| e.to_string())
        })
    }

    /// Runs a change of a release. The message about its end comes also when the tab or the panel that asked for it is closed.
    pub fn change_release<T: Send + 'static, F>(
        &self,
        work: impl FnOnce(Helm) -> F + Send + 'static,
        done: impl FnOnce(&T) -> String + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<T, String>>
    where
        F: Future<Output = rens_core::Result<T>> + Send + 'static,
    {
        let work = self.with_helm(work, cx);
        let (sender, answer) = oneshot::channel();
        cx.spawn_in(window, async move |_, cx| {
            let result = work.await;
            let note = match &result {
                Ok(value) => Notification::success(done(value)),
                Err(error) => Notification::error(error.clone()),
            };
            // Without the window there is no place for a message, and without the asker nobody needs the answer.
            _ = cx.update(|window, cx| window.push_notification(note, cx));
            _ = sender.send(result);
        })
        .detach();
        cx.spawn(async move |_, _| answer.await.unwrap_or_else(|_| Err("The window is closed.".into())))
    }

    pub fn uninstall(&mut self, releases: Vec<Arc<Release>>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cluster) = self.link.as_ref().map(|link| link.cluster.clone()).filter(|_| !releases.is_empty()) else { return };
        let work = ask(async move { Ok(cluster.split_releases(releases).await) });
        self.after_split(work, |release| uid(release), window, cx, Self::confirm_uninstall);
    }

    fn confirm_uninstall(&mut self, releases: Vec<Arc<Release>>, note: String, window: &mut Window, cx: &mut Context<Self>) {
        let names: Vec<_> = releases.iter().map(|r| uid(r)).collect();
        let text = format!("Remove {} {}?\nNote: The volumes of a StatefulSet stay in the cluster.{note}", if names.len() == 1 { "Helm release" } else { "Helm releases" }, names.join(", "));
        self.confirm(text, "Remove", window, cx, move |dock, window, cx| {
            let (all, count) = (releases.clone(), releases.len());
            let done = match all.as_slice() {
                [one] => format!("Release {} removed.", one.name),
                _ => format!("{count} releases removed."),
            };
            let work = move |helm: Helm| async move {
                let one = |release: Arc<Release>| {
                    let helm = helm.clone();
                    async move { helm.uninstall(&release.name, release.namespace.as_deref().unwrap_or_default(), &release.kind).await.err().map(|e| format!("{}: {e}", uid(&release))) }
                };
                // Each release needs a process of its own.
                let failed: Vec<_> = futures::stream::iter(all).map(one).buffer_unordered(8).filter_map(std::future::ready).collect().await;
                match failed.len() {
                    0 => Ok(()),
                    n => Err(rens_core::Error::Command(format!("{n} of {count} releases were not removed.\n{}", failed.join("\n")))),
                }
            };
            dock.change_release(work, move |()| done, window, cx).detach();
        });
    }

    fn rollback_dialog(&mut self, release: Arc<Release>, window: &mut Window, cx: &mut Context<Self>) {
        let asked = release.clone();
        let work = self.with_helm(move |helm| async move { helm.history(&asked.name, asked.namespace.as_deref().unwrap_or_default(), &asked.kind).await }, cx);
        let now = release.revision;
        let form = cx.new(|cx| Rollback {
            revisions: None,
            chosen: 0,
            _load: cx.spawn(async move |this: WeakEntity<Rollback>, cx| {
                let mut result = work.await;
                if let Ok(all) = &mut result {
                    // A rollback to the present revision would change nothing.
                    all.retain(|r| r.revision != now);
                }
                // The dialog can be closed before the answer comes.
                _ = this.update(cx, |this, cx| {
                    this.revisions = Some(result);
                    cx.notify();
                });
            }),
        });
        let dock = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (dock, fields, release) = (dock.clone(), form.clone(), release.clone());
            dialog
                .title(format!("Rollback {}", release.name))
                .width(px(560.))
                .child(form.clone())
                .button_props(DialogButtonProps::default().ok_text("Rollback").ok_variant(ButtonVariant::Danger).show_cancel(true))
                .on_ok(move |_, window, cx| {
                    let Some(revision) = fields.read(cx).chosen().map(|r| r.revision) else { return false };
                    let release = release.clone();
                    let done = format!("Release {} rolled back to revision {revision}.", release.name);
                    let work = move |helm: Helm| async move { helm.rollback(&release.name, release.namespace.as_deref().unwrap_or_default(), revision, &release.kind).await };
                    // The cluster can be disconnected while the dialog is open.
                    _ = dock.update(cx, |dock, cx| dock.change_release(work, move |()| done, window, cx).detach());
                    true
                })
        });
    }
}

struct Rollback {
    /// `None` while they load.
    revisions: Option<Result<Vec<Revision>, String>>,
    chosen: usize,
    _load: Task<()>,
}

impl Rollback {
    fn chosen(&self) -> Option<&Revision> {
        self.revisions.as_ref()?.as_ref().ok()?.get(self.chosen)
    }
}

impl Render for Rollback {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = |r: &Revision| {
            let updated = json::seconds(&r.updated).map(format::local_time).unwrap_or_else(|| r.updated.clone());
            SharedString::from(format!("{} - {} - {}, updated: {updated}", r.revision, r.chart, r.app_version))
        };
        match &self.revisions {
            None => div().flex().justify_center().child(ui::spinner(cx)),
            Some(Err(error)) => div().text_color(pal(cx).color_error).child(error.clone()),
            Some(Ok(all)) if all.is_empty() => div().child("No revisions to rollback."),
            Some(Ok(all)) => {
                let (this, chosen) = (cx.entity().downgrade(), self.chosen);
                let titles: Vec<_> = all.iter().map(title).collect();
                let label = titles.get(chosen).cloned().unwrap_or_default();
                let menu = Button::new("revision").outline().accessibility_label("Revision").label(label).dropdown_caret(true).dropdown_menu(move |mut menu, _, _| {
                    for (ix, title) in titles.iter().enumerate() {
                        let this = this.clone();
                        menu = menu.item(PopupMenuItem::new(title.clone()).checked(ix == chosen).on_click(move |_, _, cx| {
                            // The dialog can be closed while the menu is open.
                            _ = this.update(cx, |this, cx| {
                                this.chosen = ix;
                                cx.notify();
                            });
                        }));
                    }
                    menu.scrollable(true).max_h(px(320.))
                });
                div().flex().items_center().gap(px(8.)).child(div().font_weight(FontWeight::BOLD).child("Revision")).child(menu)
            }
        }
    }
}

/// The panel with the details of a release.
pub struct ReleaseDrawer {
    release: Arc<Release>,
    dock: Entity<Dock>,
    cluster: Arc<Cluster>,
    details: Option<Details>,
    /// Only the values that the user gave.
    own_only: bool,
    values: Entity<EditorState>,
    /// The text of the editor before the changes of the user.
    saved: String,
    /// The values of the chart and the ones of the user that `saved` was made of. `None` when the text has only the ones of the user.
    base: Option<(Value, Value)>,
    saving: bool,
    note: Option<SharedString>,
    scroll: ScrollHandle,
    _rights: Task<()>,
    _load: Task<()>,
    _save: Task<()>,
}

impl EventEmitter<ListEvent> for ReleaseDrawer {}

impl ReleaseDrawer {
    pub fn new(dock: Entity<Dock>, cluster: Arc<Cluster>, release: Arc<Release>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let values = cx.new(|cx| ui::yaml_editor(window, cx));
        let mut this = Self {
            release,
            dock,
            cluster,
            details: None,
            own_only: false,
            values,
            saved: String::new(),
            base: None,
            saving: false,
            note: None,
            scroll: ScrollHandle::new(),
            _rights: Task::ready(()),
            _load: Task::ready(()),
            _save: Task::ready(()),
        };
        this.load(window, cx);
        this
    }

    pub fn is_changed(&self, cx: &App) -> bool {
        *self.values.read(cx).value() != *self.saved
    }

    pub fn release(&self) -> &Release {
        &self.release
    }

    /// `None` means that the release is gone.
    pub fn set_release(&mut self, release: Option<Arc<Release>>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(release) = release else {
            self.note = Some(format!("The release {} does not exist now.", self.release.name).into());
            return cx.notify();
        };
        if release != self.release {
            self.release = release;
            self.load(window, cx);
        }
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (cluster, release) = (self.cluster.clone(), self.release.clone());
        let rights = ask(async move { Ok(cluster.ask_release_rights(&release).await) });
        self._rights = cx.spawn(async move |this, cx| {
            // Without an answer the server says no later.
            _ = rights.await;
            _ = this.update(cx, |_, cx| cx.notify());
        });
        let work = load(&self.cluster, &self.release);
        self._load = cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            // The panel can be closed before the answer comes.
            _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(details) => {
                        this.details = Some(details);
                        this.note = None;
                        if this.is_changed(cx) {
                            this.note = Some("The release has changed. The editor keeps your text.".into());
                        } else {
                            this.show_values(window, cx);
                        }
                    }
                    Err(error) => this.note = Some(format!("Failed to load release: {error}").into()),
                }
                cx.notify();
            });
        });
    }

    fn show_values(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(details) = &self.details else { return };
        self.base = (!self.own_only).then(|| (details.defaults.clone(), details.own.clone()));
        match text(if self.own_only { &details.own } else { &details.all }) {
            Ok(text) => {
                self.values.update(cx, |editor, cx| editor.set_value(text, window, cx));
                // The editor can change the ends of lines.
                self.saved = self.values.read(cx).value().to_string();
            }
            Err(error) => self.note = Some(error.into()),
        }
    }

    fn set_own_only(&mut self, own_only: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.own_only = own_only;
        self.show_values(window, cx);
        cx.notify();
    }

    /// An upgrade to the same version of the chart, with the values of the editor.
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chart) = self.details.as_ref().map(|d| d.chart.clone()).filter(|_| !self.saving) else { return };
        let text = self.values.read(cx).value().to_string();
        let values = match self.base.as_ref().map_or_else(|| Ok(text.clone()), |(defaults, own)| helm::overrides(defaults, own, &text)) {
            Ok(values) => values,
            Err(error) => {
                self.note = Some(error.to_string().into());
                return cx.notify();
            }
        };
        let release = self.release.clone();
        let work = move |helm: Helm| async move {
            let versions = helm.versions(None, &chart.name).await?;
            let repository = helm::source(&versions, &chart).map(|(repository, _)| repository.clone());
            let repository = repository.ok_or_else(|| rens_core::Error::Invalid(format!("No Helm repository has the chart {} {}. Add its repository on the page Charts.", chart.name, chart.version)))?;
            let change = Change {
                name: release.name.to_string(),
                namespace: namespace(&release),
                chart: format!("{repository}/{}", chart.name),
                version: chart.version,
                values,
                force: false,
            };
            helm.upgrade(change, &release.kind).await
        };
        let done = format!("Release {} successfully updated!", self.release.name);
        let work = self.dock.update(cx, |dock, cx| dock.change_release(work, move |()| done, window, cx));
        self.saving = true;
        cx.notify();
        self._save = cx.spawn(async move |this, cx| {
            let result = work.await;
            _ = this.update(cx, |this, cx| {
                this.saving = false;
                if result.is_ok() {
                    this.saved = text;
                }
                cx.notify();
            });
        });
    }

    fn render_resources(&self, all: &[ObjectRef], cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = pal(cx);
        let mut out = Vec::new();
        for group in all.chunk_by(|a, b| a.kind == b.kind) {
            let Some(first) = group.first() else { continue };
            let namespaced = is_namespaced(&self.cluster, first);
            let cells = |name: AnyElement, namespace: AnyElement| {
                let cell = |grow: f32, content| div().flex_basis(px(0.)).flex_grow(grow).min_w_0().p(px(8.)).child(content);
                div().flex().child(cell(3., name)).when(namespaced, |el| el.child(cell(1., namespace)))
            };
            let head = cells("Name".into_any_element(), "Namespace".into_any_element()).bg(p.drawer_subtitle_background).text_color(p.table_header_color);
            let rows: Vec<_> = group
                .iter()
                .enumerate()
                .map(|(ix, object)| {
                    let mut target = object.clone();
                    target.namespace = if namespaced { object.namespace.clone().or_else(|| self.release.namespace.clone()) } else { None };
                    let place = SharedString::from(target.namespace.as_deref().unwrap_or_default().to_owned());
                    let name = link(SharedString::from(format!("object-{}-{ix}", object.kind)), object.name.to_string(), p.primary)
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(ListEvent::Follow(target.clone()))))
                        .test_support();
                    cells(name.into_any_element(), place.into_any_element()).when(ix % 2 == 0, |el| el.bg(p.table_bgc_stripe))
                })
                .collect();
            out.push(div().pt(px(8.)).pb(px(8.)).text_color(p.text_color_accent).child(SharedString::from(first.kind.clone())).into_any_element());
            out.push(div().mb(px(32.)).border_1().border_color(p.drawer_subtitle_background).rounded(px(3.)).overflow_hidden().child(head).children(rows).into_any_element());
        }
        out
    }
}

/// A kind that is not known here has the namespace of the release, as in Helm.
fn is_namespaced(cluster: &Cluster, object: &ObjectRef) -> bool {
    let group = group_of(&object.api_version);
    let custom = || cluster.custom.iter().find(|c| c.api.group == group && c.api.kind == *object.kind).map(|c| c.namespaced);
    cluster.kind(group, &object.kind).map(|k| k.namespaced).or_else(custom).unwrap_or(true)
}

/// Reads the values, the notes and the objects of a release.
pub fn load(cluster: &Cluster, release: &Release) -> impl Future<Output = rens_core::Result<Details>> + use<> {
    // Its list came from this kind, so the cluster has it.
    let api = cluster.kind("", &release.kind).map(|k| k.api.clone());
    let (client, namespace, name) = (cluster.client.clone(), Some(namespace(release)), release.object.to_string());
    ask(async move {
        let api = api.ok_or_else(|| rens_core::Error::Invalid("the cluster does not have the kind of the release".into()))?;
        helm::details(Target { client, api, namespace, name, uid: None }).await
    })
}

/// The values as YAML. No values are an empty text.
pub fn text(values: &serde_json::Value) -> Result<String, String> {
    if values.as_object().is_none_or(serde_json::Map::is_empty) { Ok(String::new()) } else { edit::text(values, true).map_err(|e| e.to_string()) }
}

impl Render for ReleaseDrawer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let release = self.release.clone();
        let act = |act: Act| {
            let (dock, release) = (self.dock.clone(), release.clone());
            cx.listener(move |this, _: &ClickEvent, window, cx| {
                dock.update(cx, |dock, cx| act(dock, release.clone(), window, cx));
                // The panel stays when it has text of the user.
                if !this.is_changed(cx) {
                    cx.emit(ListEvent::Close);
                }
            })
        };
        let buttons: Vec<_> = actions(&release)
            .into_iter()
            .map(|(icon, title, change, f)| {
                let id = SharedString::from(format!("act-{title}"));
                if self.cluster.is_release_denied(change, &release) {
                    return denied_action(id, icon, title).into_any_element();
                }
                action(id, icon, title).on_click(act(f)).test_support().into_any_element()
            })
            .collect();
        let is_read_only = self.cluster.is_release_denied(ReleaseChange::Upgrade, &release);
        let upgrade = Button::new("upgrade").primary().label("Upgrade").disabled(is_read_only).min_w(px(150.)).on_click(act(charts::upgrade));
        let (status, color) = status(&release);
        let badge = div().flex().child(div().px(px(6.)).py(px(3.)).rounded(px(3.)).map(|el| if color == Tone::Plain { el.bg(p.color_vague) } else { el.bg(tone(color, cx)).text_color(white()) }).child(status));
        let updated = format!("{} ago ({})", format::age(now() - release.updated), format::local_time(release.updated));
        let text = |text: &Arc<str>| SharedString::from(text.clone());
        let mut content = vec![
            item("Chart", div().flex().items_center().justify_between().gap(px(8.)).child(text(&release.chart)).child(upgrade), cx).into_any_element(),
            item("Updated", updated, cx).into_any_element(),
            item("Namespace", SharedString::from(namespace(&release)), cx).into_any_element(),
            item("Version", text(&release.version), cx).into_any_element(),
            item("Status", badge, cx).into_any_element(),
        ];
        match &self.details {
            None if self.note.is_none() => content.push(div().flex().justify_center().p(px(24.)).child(ui::spinner(cx)).into_any_element()),
            None => {}
            Some(details) => {
                // Helm says here why a release failed.
                if &*release.status == "failed" {
                    content.push(item("Description", details.description.clone(), cx).into_any_element());
                }
                let own = self.own_only;
                content.push(title_bar("Values", cx).into_any_element());
                content.push(
                    div()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(px(8.))
                        .child(
                            ui::check("own-values", "User-supplied values only", own, cx)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if !this.is_changed(cx) {
                                        return this.set_own_only(!own, window, cx);
                                    }
                                    let view = cx.entity().downgrade();
                                    // The panel can be closed while the dialog is open.
                                    ui::ask_discard("The other view loads the values again.".into(), window, cx, move |window, cx| _ = view.update(cx, |this, cx| this.set_own_only(!own, window, cx)));
                                }))
                                .test_support(),
                        )
                        .child(div().w_full().h(px(300.)).bg(cx.global::<ActiveTheme>().editor_background).child(Editor::new(&self.values).appearance(false).h(relative(1.))))
                        .child(Button::new("save-values").primary().label("Save").disabled(self.saving || is_read_only).on_click(cx.listener(|this, _, window, cx| this.save(window, cx))))
                        .when(is_read_only, |el| el.child(read_only(cx)))
                        .when(self.saving, |el| el.child(div().text_color(p.text_color_secondary).child("Saving ...")))
                        .into_any_element(),
                );
                content.push(title_bar("Notes", cx).into_any_element());
                content.push(div().font_family("RobotoMono Nerd Font").text_size(px(12.)).child(details.notes.clone()).into_any_element());
                content.push(title_bar("Resources", cx).into_any_element());
                match &details.resources {
                    Ok(all) => content.extend(self.render_resources(all, cx)),
                    Err(error) => content.push(div().text_color(p.color_error).child(format!("The objects of the release cannot be read: {error}")).into_any_element()),
                }
            }
        }
        frame(release.name.to_string(), buttons, self.note.clone(), &self.scroll, content, cx)
    }
}

#[cfg(test)]
mod tests {
    use rens_core::helm::Release;
    use rens_core::model::Tone;

    #[test]
    fn the_status_of_a_release() {
        let status = |text: &str| super::status(&Release { status: text.into(), ..Release::default() });
        assert_eq!(status("pending-install"), ("Pending-install".into(), Tone::Info));
        assert_eq!(status("failed"), ("Failed".into(), Tone::Error));
        assert_eq!(status(""), (String::new(), Tone::Plain));
    }

    #[test]
    fn no_values_are_an_empty_text() {
        assert_eq!(super::text(&serde_json::Value::Null).unwrap(), "");
        assert_eq!(super::text(&serde_json::json!({})).unwrap(), "");
        assert_eq!(super::text(&serde_json::json!({"b": 1, "a": "on"})).unwrap(), "a: \"on\"\nb: 1\n");
    }
}
