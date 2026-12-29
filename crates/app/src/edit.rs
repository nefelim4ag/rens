//! The tabs that change an object as YAML and that create new ones.

use std::rc::Rc;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Disableable as _, WindowExt as _};
use gpui_kit::prelude::*;
use gpui_kit::*;
use rens_core::actions::{Target, ask, run};
use rens_core::apply::{Plan, Wanted};
use rens_core::cluster::Cluster;
use rens_core::edit::{self, Save};
use rens_core::json::Json;
use rens_core::menu;
use rens_core::Error;
use serde_json::Value;

use crate::dock::Dock;
use crate::store::store;
use crate::theme::{self, ActiveTheme, pal};
use crate::ui::{self, px};

macro_rules! templates {
    ($($name:literal),* $(,)?) => { &[$(($name, include_str!(concat!("../../../assets/templates/", $name, ".yaml")))),*] };
}

const TEMPLATES: &[(&str, &str)] = templates!(
    "ClusterRole", "ClusterRoleBinding", "ConfigMap", "CronJob", "DaemonSet", "Deployment", "Ingress", "Job", "Namespace", "NetworkPolicy", "PersistentVolume",
    "PersistentVolumeClaim", "Pod", "PriorityClass", "ReplicaSet", "ReplicationController", "Role", "RoleBinding", "RuntimeClass", "Secret", "Service", "StatefulSet",
);

/// Why a tab with an editor wants to close.
pub enum TabEvent {
    /// It has done its work.
    Saved,
    Cancelled,
}

/// A view that knows whether it has text of the user that nothing keeps.
pub trait Unsaved {
    fn is_changed(&self, cx: &App) -> bool;
}

struct Loaded {
    target: Target,
    /// The object as the cluster has it, with its managed fields.
    object: Value,
    /// The role of the user does not allow a change.
    is_read_only: bool,
}

pub struct EditView {
    cluster: Option<Arc<Cluster>>,
    editor: Entity<EditorState>,
    dock: WeakEntity<Dock>,
    /// `None` for new objects, and while an object loads.
    loaded: Option<Loaded>,
    creates: bool,
    /// The text of new objects that the user did not write, or that the cluster has already.
    kept: String,
    sorted: bool,
    managed: bool,
    busy: bool,
    error: Option<SharedString>,
    /// The object of now, when the cluster has other changes in the places that the user changed.
    conflict: Option<Value>,
    _work: Task<()>,
}

impl EventEmitter<TabEvent> for EditView {}

impl Unsaved for EditView {
    fn is_changed(&self, cx: &App) -> bool {
        let text = self.editor.read(cx).value();
        if self.creates {
            return *text != *self.kept && !text.trim().is_empty();
        }
        // The order of the text and the managed fields are not changes of the user.
        self.first().is_some_and(|first| edit::parse(&text).ok() != Some(first))
    }
}

impl Focusable for EditView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl EditView {
    pub fn create(dock: WeakEntity<Dock>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new(dock, true, window, cx)
    }

    pub fn edit(dock: WeakEntity<Dock>, cluster: Option<Arc<Cluster>>, target: Target, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self { cluster, ..Self::new(dock, false, window, cx) };
        this.load(target, window, cx);
        this
    }

    fn new(dock: WeakEntity<Dock>, creates: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| ui::yaml_editor(window, cx));
        Self { cluster: None, editor, dock, loaded: None, creates, kept: String::new(), sorted: false, managed: false, busy: false, error: None, conflict: None, _work: Task::ready(()) }
    }

    /// Reads the object once. A later change in the cluster does not touch the text of the user.
    fn load(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = true;
        let cluster = self.cluster.clone();
        let work = ask(async move {
            let (target, object) = target.for_edit().await?;
            let Some(cluster) = cluster else { return Ok((target, object, false)) };
            cluster.ask_rights(&object).await;
            let is_read_only = cluster.is_denied(&menu::Action::Edit, &object);
            Ok((target, object, is_read_only))
        });
        self._work = cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            // The tab can be closed before the answer comes.
            _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok((target, object, is_read_only)) => {
                        this.loaded = Some(Loaded { target, object, is_read_only });
                        this.error = None;
                        this.show(window, cx);
                    }
                    Err(error) => this.error = Some(error.to_string().into()),
                }
                cx.notify();
            });
        });
    }

    /// The object as the editor shows it, before the changes of the user.
    fn first(&self) -> Option<Value> {
        let object = self.loaded.as_ref()?.object.clone();
        Some(if self.managed { object } else { edit::without_managed_fields(object) })
    }

    fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(object) = self.first() {
            self.set_text(&object, window, cx);
        }
    }

    fn set_text(&mut self, object: &Value, window: &mut Window, cx: &mut Context<Self>) {
        match edit::text(object, self.sorted) {
            Ok(text) => self.editor.update(cx, |editor, cx| editor.set_value(text, window, cx)),
            Err(error) => self.error = Some(error.to_string().into()),
        }
    }

    /// Changes how the text is shown and keeps what the user has typed.
    fn set_view(&mut self, sorted: bool, managed: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(loaded) = &self.loaded else { return };
        cx.notify();
        let mut object = match edit::parse(&self.editor.read(cx).value()) {
            Ok(object) => object,
            Err(error) => return self.error = Some(format!("Correct the YAML first: {error}").into()),
        };
        if managed && !self.managed {
            let fields = loaded.object.at("/metadata/managedFields").clone();
            if let (Some(meta), false) = (object.get_mut("metadata").and_then(Value::as_object_mut), fields.is_null()) {
                meta.insert("managedFields".into(), fields);
            }
        } else if !managed {
            object = edit::without_managed_fields(object);
        }
        // Without the order of the cluster in the text, the order of the loaded object comes back.
        if !sorted && self.sorted {
            object = ordered_as(object, &loaded.object);
        }
        (self.sorted, self.managed) = (sorted, managed);
        // The text of a conflict belongs to its buttons.
        if self.conflict.is_none() {
            self.error = None;
        }
        self.set_text(&object, window, cx);
    }

    fn save(&mut self, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let text = self.editor.read(cx).value();
        self.conflict = None;
        let result = if self.creates { self.create_all(&text, close, window, cx) } else { self.patch(&text, close, window, cx) };
        self.error = result.err().map(Into::into);
        cx.notify();
    }

    fn patch(&mut self, text: &str, close: bool, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        let (Some(first), Some(loaded)) = (self.first(), &self.loaded) else { return Err("The object is not loaded.".into()) };
        let current = edit::parse(text).map_err(|e| e.to_string())?;
        let Some(save): Option<Save> = edit::changes(&first, &current).map_err(|e| e.to_string())? else {
            if close {
                cx.emit(TabEvent::Saved);
            }
            window.push_notification(Notification::info("There are no changes to save."), cx);
            return Ok(());
        };
        let target = loaded.target.clone();
        let name = format!("{} {} updated.", target.api.kind, target.name);
        let work = run({
            let target = target.clone();
            async move {
                let saved = target.save(&first, &save).await;
                let conflict = match &saved {
                    // Without the object of now there is nothing to compare.
                    Err(Error::Conflict(_)) => target.get().await.ok(),
                    _ => None,
                };
                Ok((saved, conflict))
            }
        });
        self.busy = true;
        self._work = cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result.and_then(|(saved, conflict)| {
                    this.conflict = conflict;
                    saved
                }) {
                    Ok(()) => {
                        window.push_notification(Notification::success(name), cx);
                        if close { cx.emit(TabEvent::Saved) } else { this.load(target, window, cx) }
                    }
                    Err(error) => this.error = Some(error.to_string().into()),
                }
                cx.notify();
            });
        });
        Ok(())
    }

    fn create_all(&mut self, text: &str, close: bool, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        let objects = objects(text)?;
        let place = self.place(cx)?;
        let steps = objects.into_iter().map(|object| {
            let (cluster, namespace) = place.clone();
            run(async move {
                let wanted = Wanted::find(&cluster.client, &namespace, object).await?;
                match wanted.create().await {
                    Err(Error::Conflict(_)) => wanted.plan().await.map(|plan| Step::Exists(Box::new((wanted, plan)))),
                    made => made.map(|made| Step::Made(made, "created")),
                }
            })
            .boxed()
        });
        self.send(steps.collect(), false, close, window, cx);
        Ok(())
    }

    fn place(&self, cx: &App) -> Result<(Arc<Cluster>, String), String> {
        self.dock.upgrade().and_then(|dock| dock.read(cx).place(cx)).ok_or_else(|| "The cluster is disconnected.".into())
    }

    /// Makes the objects one after another, because one can need the one before it. Then it asks about those that exist. `again` means that the user said yes to that, but the objects are different now.
    fn send(&mut self, steps: Vec<BoxFuture<'static, rens_core::Result<Step>>>, again: bool, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = true;
        cx.notify();
        let sent = self.editor.read(cx).value().to_string();
        self._work = cx.spawn_in(window, async move |this, cx| {
            let (mut problems, mut existing) = (Vec::new(), Vec::new());
            for step in steps {
                match step.await {
                    Ok(Step::Made(made, verb)) => {
                        let text = format!("{} {} successfully {verb}.", made.str("/kind"), made.str("/metadata/name"));
                        _ = this.update_in(cx, |_, window, cx| window.push_notification(Notification::success(text), cx));
                    }
                    Ok(Step::Exists(found)) => existing.push(*found),
                    Err(error) => problems.push(error.to_string()),
                }
            }
            _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                let is_wrong = !problems.is_empty();
                if !existing.is_empty() {
                    let what = if again { "These objects changed in the cluster. Your changes were not applied" } else { "These objects exist already, and nothing changed them" };
                    problems.push(format!("{what}: {}", existing.iter().map(|(wanted, _)| wanted.title()).collect::<Vec<_>>().join(", ")));
                }
                this.error = (!problems.is_empty()).then(|| problems.join("\n").into());
                if problems.is_empty() {
                    this.kept = sent;
                    if close {
                        cx.emit(TabEvent::Saved);
                    }
                }
                if !existing.is_empty() {
                    let view = cx.entity().downgrade();
                    let reviews = existing.iter().map(|(wanted, plan)| Review::of_plan(wanted, Ok(plan))).collect();
                    let question = if again { "These objects changed after you saw them. Do you want to change them to your text?" } else { "These objects exist already. Do you want to change them to your text?" };
                    review(question, reviews, window, cx, Some(("Apply", Rc::new(move |window, cx| {
                        let steps = existing.iter().map(|(wanted, plan)| {
                            let (wanted, seen) = (wanted.clone(), plan.before.clone());
                            run(async move {
                                match wanted.apply(&seen).await {
                                    Err(Error::Conflict(_)) => wanted.plan().await.map(|plan| Step::Exists(Box::new((wanted, plan)))),
                                    made => made.map(|made| Step::Made(made, "updated")),
                                }
                            })
                            .boxed()
                        });
                        // The tab can be closed while the dialog is open. It closes only when no other problem is left.
                        _ = view.update(cx, |view, cx| view.send(steps.collect(), true, close && !is_wrong, window, cx));
                    }))));
                }
                cx.notify();
            });
        });
    }

    /// Shows what the text would change. The server makes its checks and keeps nothing.
    fn preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let text = self.editor.read(cx).value();
        let work = if self.creates { self.plans(&text, cx) } else { self.preview_save(&text) };
        cx.notify();
        let work = match work {
            Ok(work) => work,
            Err(error) => return self.error = Some(error.into()),
        };
        (self.busy, self.error, self.conflict) = (true, None, None);
        self._work = cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(reviews) => review("The changes that your text makes", reviews, window, cx, None),
                    Err(error) => this.error = Some(error.to_string().into()),
                }
                cx.notify();
            });
        });
    }

    fn plans(&self, text: &str, cx: &App) -> Result<BoxFuture<'static, rens_core::Result<Vec<Review>>>, String> {
        let (objects, (cluster, namespace)) = (objects(text)?, self.place(cx)?);
        let work = ask(async move {
            let mut out = Vec::new();
            for object in objects {
                let title = format!("{} {}", object.str("/kind"), object.str("/metadata/name"));
                out.push(match Wanted::find(&cluster.client, &namespace, object).await {
                    Ok(wanted) => Review::of_plan(&wanted, wanted.plan().await.as_ref()),
                    Err(error) => Review { title, notes: vec![error.to_string()], ..Review::default() },
                });
            }
            Ok(out)
        });
        Ok(work.boxed())
    }

    fn preview_save(&self, text: &str) -> Result<BoxFuture<'static, rens_core::Result<Vec<Review>>>, String> {
        let (Some(first), Some(loaded)) = (self.first(), &self.loaded) else { return Err("The object is not loaded.".into()) };
        let current = edit::parse(text).map_err(|e| e.to_string())?;
        let save = edit::changes(&first, &current).map_err(|e| e.to_string())?.ok_or("There are no changes to save.")?;
        let target = loaded.target.clone();
        let work = ask(async move {
            let (before, after) = target.preview(&first, &save).await?;
            Ok(vec![Review::new(format!("{} {}", target.api.kind, target.name), &before, &after)])
        });
        Ok(work.boxed())
    }

    /// Takes the object of now from the cluster, with or without the changes of the user.
    fn resolve(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let merged = if keep {
            // The user can have changed the text after the conflict.
            match self.merge(cx) {
                Ok(merged) => Some(merged),
                Err(error) => return self.error = Some(error),
            }
        } else {
            None
        };
        let (Some(now), Some(loaded)) = (self.conflict.take(), &mut self.loaded) else { return };
        loaded.object = now;
        self.error = None;
        let Some((merged, lost)) = merged else { return self.show(window, cx) };
        if !lost.is_empty() {
            self.error = Some(format!("Look at these places before you save. Your text replaces a newer change of the cluster there: {}", lost.join(", ")).into());
        }
        let merged = if self.managed { merged } else { edit::without_managed_fields(merged) };
        self.set_text(&merged, window, cx);
    }

    /// The object of now with the changes of the user, and the places where these replace a change of the cluster.
    fn merge(&self, cx: &App) -> Result<(Value, Vec<String>), SharedString> {
        let (Some(first), Some(now)) = (self.first(), &self.conflict) else { return Err("The object is not loaded.".into()) };
        let current = edit::parse(&self.editor.read(cx).value()).map_err(|e| format!("Correct the YAML first: {e}"))?;
        Ok(edit::merge(&first, now, &current))
    }

    fn compare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(first), Some(now)) = (self.first(), &self.conflict) else { return };
        let current = match edit::parse(&self.editor.read(cx).value()) {
            Ok(current) => current,
            Err(error) => {
                cx.notify();
                return self.error = Some(format!("Correct the YAML first: {error}").into());
            }
        };
        // Without a change of the user there is no place to compare.
        let places = edit::changes(&first, &current).ok().flatten().map(|save| edit::conflicts(&first, now, &save)).unwrap_or_default();
        let text = |object: &Value| edit::text(&edit::excerpt(object, &places), false).unwrap_or_else(|e| e.to_string());
        let [cluster, own] = [text(now), text(&current)].map(|text| cx.new(|cx| ui::yaml_editor(window, cx).default_value(text)));
        window.open_dialog(cx, move |dialog, _, _| {
            let side = |title: &'static str, editor: &Entity<EditorState>| div().flex_1().min_w_0().flex().flex_col().gap(px(8.)).child(title).child(div().h(px(420.)).child(Editor::new(editor).readonly(true).h(relative(1.))));
            dialog.title("Compare the changed places").width(px(1000.)).child(div().flex().gap(px(16.)).child(side("In the cluster", &cluster)).child(side("Your text", &own)))
        });
    }

    fn set_template(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| editor.set_value(text.to_owned(), window, cx));
        // The editor can change the ends of lines.
        self.kept = self.editor.read(cx).value().to_string();
        self.error = None;
        cx.notify();
    }

    fn render_templates(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.entity().downgrade();
        Button::new("templates").outline().compact().label("Select Template ...").dropdown_caret(true).disabled(self.busy).dropdown_menu(move |mut menu, _, _| {
            for (name, text) in TEMPLATES {
                let this = this.clone();
                menu = menu.item(PopupMenuItem::new(*name).on_click(move |_, window, cx| {
                    // The tab can be closed while its menu is open.
                    _ = this.update(cx, |this, cx| {
                        if !this.is_changed(cx) {
                            return this.set_template(text, window, cx);
                        }
                        let view = cx.entity().downgrade();
                        ui::ask_discard("The template takes the place of your text.".into(), window, cx, move |window, cx| _ = view.update(cx, |this, cx| this.set_template(text, window, cx)));
                    });
                }));
            }
            menu.scrollable(true).max_h(px(320.))
        })
    }
}

fn objects(text: &str) -> Result<Vec<Value>, String> {
    let objects = edit::objects(text).map_err(|e| e.to_string())?;
    if objects.is_empty() { Err("There is nothing to create.".into()) } else { Ok(objects) }
}

enum Step {
    /// The object as the cluster has it, and what happened to it.
    Made(Value, &'static str),
    Exists(Box<(Wanted, Plan)>),
}

/// What a text changes in one object.
#[derive(Default)]
struct Review {
    title: String,
    notes: Vec<String>,
    lines: Vec<(char, String)>,
}

impl Review {
    fn new(title: String, before: &Value, after: &Value) -> Self {
        match edit::difference(before, after) {
            Ok(lines) if lines.is_empty() => Self { title, notes: vec!["Nothing changes.".into()], lines },
            Ok(lines) => Self { title, notes: Vec::new(), lines },
            Err(error) => Self { title, notes: vec![error.to_string()], lines: Vec::new() },
        }
    }

    fn of_plan(wanted: &Wanted, plan: Result<&Plan, &Error>) -> Self {
        let plan = match plan {
            Ok(plan) => plan,
            Err(error) => return Self { title: wanted.title(), notes: vec![error.to_string()], ..Self::default() },
        };
        if let Some(text) = &plan.unknown {
            return Self { title: wanted.title(), notes: vec![format!("The cluster cannot show the changes before it makes them. {text}")], ..Self::default() };
        }
        let mut review = Self::new(wanted.title(), &plan.before, &plan.after);
        if !plan.removed.is_empty() {
            // The answer of the server still has them.
            review.notes = vec![format!("Your text does not have these fields any more, so they go away: {}", plan.removed.join(", "))];
        }
        if !plan.taken.is_empty() {
            review.notes.push(format!("Your text replaces values that somebody else set: {}", plan.taken.join(", ")));
        }
        review
    }
}

/// The most lines of one object in a dialog. A definition of a resource can have 10,000.
const LINES: usize = 1000;

type Act = Rc<dyn Fn(&mut Window, &mut App)>;

fn review(title: &'static str, reviews: Vec<Review>, window: &mut Window, cx: &mut App, act: Option<(&'static str, Act)>) {
    let family = theme::mono(&store(cx).read(cx).state.preferences.editor_configuration.font_family, cx);
    let reviews = Rc::new(reviews);
    window.open_alert_dialog(cx, move |dialog, _, cx| {
        let p = pal(cx);
        let blocks = reviews.iter().map(|review| {
            let more = review.lines.len().saturating_sub(LINES);
            let lines = review.lines.iter().take(LINES).map(|(sign, text)| {
                let color = match sign {
                    '+' => p.color_success,
                    '-' => p.color_error,
                    _ => p.text_color_secondary,
                };
                let text = if *sign == '~' { "...".into() } else { format!("{sign} {text}") };
                div().whitespace_nowrap().text_color(color).child(text)
            });
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(div().font_weight(FontWeight::BOLD).child(review.title.clone()))
                .children(review.notes.iter().map(|note| div().text_color(p.color_warning).child(note.clone())))
                .child(div().font_family(family.clone()).text_size(px(12.)).children(lines))
                .when(more > 0, |el| el.child(format!("... and {more} more lines")))
        });
        let content = div().id("review").max_h(px(460.)).overflow_scroll().flex().flex_col().gap(px(16.)).children(blocks);
        let dialog = dialog.title(title).width(px(860.)).child(content);
        let Some((label, act)) = act.clone() else { return dialog };
        dialog.button_props(DialogButtonProps::default().ok_text(label).show_cancel(true)).on_ok(move |_, window, cx| {
            act(window, cx);
            true
        })
    });
}

/// Puts the keys of maps into the order that they have in `model`. New keys go to the end.
fn ordered_as(value: Value, model: &Value) -> Value {
    match (value, model) {
        (Value::Object(mut map), Value::Object(model)) => {
            let mut out = serde_json::Map::new();
            for (key, inner) in model {
                if let Some(value) = map.shift_remove(key) {
                    out.insert(key.clone(), ordered_as(value, inner));
                }
            }
            out.extend(map);
            Value::Object(out)
        }
        (Value::Array(list), Value::Array(model)) => {
            Value::Array(list.into_iter().enumerate().map(|(ix, v)| ordered_as(v, model.get(ix).unwrap_or(&Value::Null))).collect())
        }
        (value, _) => value,
    }
}

impl Render for EditView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let is_read_only = self.loaded.as_ref().is_some_and(|loaded| loaded.is_read_only);
        let ready = !self.busy && !is_read_only && (self.creates || self.loaded.is_some());
        let badge = |name: &'static str, value: String| {
            div().flex().items_center().gap(px(8.)).child(name).child(div().px(px(6.)).py(px(2.)).rounded(px(3.)).bg(p.dock_badge_background).child(value))
        };
        let info = match &self.loaded {
            Some(Loaded { target, .. }) => {
                let namespace = target.namespace.clone().map(|n| badge("Namespace", n));
                let (sorted, managed) = (self.sorted, self.managed);
                div()
                    .flex()
                    .items_center()
                    .gap(px(16.))
                    .child(badge("Kind", target.api.kind.clone()))
                    .child(badge("Name", target.name.clone()))
                    .children(namespace)
                    .child(ui::check("edit-sorted", "Sort", sorted, cx).on_click(cx.listener(move |this, _, window, cx| this.set_view(!sorted, managed, window, cx))).test_support())
                    .child(ui::check("edit-managed", "Managed Fields", managed, cx).on_click(cx.listener(move |this, _, window, cx| this.set_view(sorted, !managed, window, cx))).test_support())
            }
            None if self.creates => div().child(self.render_templates(cx)),
            None => div().child(if self.busy { "Loading ..." } else { "" }),
        };
        let verb = if self.creates { "Create" } else { "Save" };
        // The first load of an object has a text of its own.
        let waiting = self.busy && (self.creates || self.loaded.is_some());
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
                    .child(div().flex_1().min_w_0().overflow_hidden().child(info))
                    .when(is_read_only, |el| el.child(div().flex_none().text_color(p.text_color_secondary).child("Read-only")))
                    .when(waiting, |el| el.child(div().text_color(p.text_color_secondary).child("Applying...")))
                    .child(Button::new("edit-cancel").ghost().compact().label("Cancel").on_click(cx.listener(|_, _, _, cx| cx.emit(TabEvent::Cancelled))))
                    .child(Button::new("edit-preview").ghost().compact().disabled(!ready).label("Preview").on_click(cx.listener(|this, _, window, cx| this.preview(window, cx))))
                    .child(Button::new("edit-save").outline().compact().disabled(!ready).label(verb).on_click(cx.listener(|this, _, window, cx| this.save(false, window, cx))))
                    .child(
                        Button::new("edit-save-close")
                            .primary()
                            .compact()
                            .disabled(!ready)
                            .label(format!("{verb} & Close"))
                            .on_click(cx.listener(|this, _, window, cx| this.save(true, window, cx))),
                    ),
            )
            .children(self.error.clone().map(|e| {
                div().id("edit-error").flex_none().max_h(px(120.)).overflow_y_scroll().px(px(16.)).py(px(8.)).text_color(p.color_error).child(e)
            }))
            .children(self.conflict.is_some().then(|| {
                let button = |id: &'static str, label: &'static str| Button::new(id).outline().compact().label(label);
                div()
                    .flex()
                    .flex_none()
                    .gap(px(8.))
                    .px(px(16.))
                    .pb(px(8.))
                    .child(button("conflict-compare", "Compare").on_click(cx.listener(|this, _, window, cx| this.compare(window, cx))))
                    .child(button("conflict-keep", "Put my changes into the new object").on_click(cx.listener(|this, _, window, cx| this.resolve(true, window, cx))))
                    .child(button("conflict-drop", "Discard my changes").on_click(cx.listener(|this, _, window, cx| this.resolve(false, window, cx))))
            }))
            .child(div().flex_1().min_h_0().bg(cx.global::<ActiveTheme>().editor_background).child(Editor::new(&self.editor).appearance(false).readonly(self.busy).h(relative(1.))))
    }
}

/// For the tab of one object.
pub fn key(target: &Target) -> String {
    format!("edit:{}/{}/{}/{}", target.api.group, target.api.kind, target.namespace.as_deref().unwrap_or_default(), target.name)
}

pub fn open(dock: &mut Dock, target: Target, window: &mut Window, cx: &mut Context<Dock>) {
    let key = key(&target);
    if !dock.show(&key, cx) {
        let title = format!("{}: {}", target.api.kind, target.name);
        let (weak, cluster) = (cx.entity().downgrade(), dock.link.as_ref().map(|link| link.cluster.clone()));
        let view = cx.new(|cx| EditView::edit(weak, cluster, target, window, cx));
        dock.open_view(Some(key), title, "edit", view, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn the_order_of_the_cluster_comes_back() {
        let model = json!({"kind": "Pod", "spec": {"b": 1, "a": [{"y": 1, "x": 2}]}});
        let sorted = json!({"kind": "Pod", "spec": {"a": [{"x": 3, "y": 1}], "b": 1, "new": true}});
        let text = super::ordered_as(sorted, &model).to_string();
        assert_eq!(text, r#"{"kind":"Pod","spec":{"b":1,"a":[{"y":1,"x":3}],"new":true}}"#);
    }

    #[test]
    fn templates_are_objects() {
        for (name, text) in super::TEMPLATES {
            let objects = rens_core::edit::parse_all(text).unwrap();
            assert!(!objects.is_empty() && objects.iter().all(|o| o["kind"].is_string()), "{name}");
        }
    }
}
