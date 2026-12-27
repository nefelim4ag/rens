//! The tabs that change an object as YAML and that create new ones.

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Disableable as _, WindowExt as _};
use gpui_kit::prelude::*;
use gpui_kit::*;
use k8r_core::actions::{Target, run};
use k8r_core::edit::{self, Save};
use k8r_core::json::Json;
use serde_json::Value;

use crate::dock::Dock;
use crate::theme::{ActiveTheme, pal};
use crate::ui::{self, px};

macro_rules! templates {
    ($($name:literal),* $(,)?) => { &[$(($name, include_str!(concat!("../../../assets/templates/", $name, ".yaml")))),*] };
}

const TEMPLATES: &[(&str, &str)] = templates!(
    "ClusterRole", "ClusterRoleBinding", "ConfigMap", "CronJob", "DaemonSet", "Deployment", "Ingress", "Job", "Namespace", "NetworkPolicy", "PersistentVolume",
    "PersistentVolumeClaim", "Pod", "PriorityClass", "ReplicaSet", "ReplicationController", "Role", "RoleBinding", "RuntimeClass", "Secret", "Service", "StatefulSet",
);

/// The tab has done its work and can close.
pub struct Saved;

struct Loaded {
    target: Target,
    /// The object as the cluster has it, with its managed fields.
    object: Value,
}

pub struct EditView {
    editor: Entity<EditorState>,
    dock: WeakEntity<Dock>,
    /// `None` for new objects, and while an object loads.
    loaded: Option<Loaded>,
    creates: bool,
    sorted: bool,
    managed: bool,
    busy: bool,
    error: Option<SharedString>,
    _work: Task<()>,
}

impl EventEmitter<Saved> for EditView {}

impl Focusable for EditView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl EditView {
    pub fn create(dock: WeakEntity<Dock>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new(dock, true, window, cx)
    }

    pub fn edit(dock: WeakEntity<Dock>, target: Target, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::new(dock, false, window, cx);
        this.load(target, window, cx);
        this
    }

    fn new(dock: WeakEntity<Dock>, creates: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| EditorState::new(window, cx).language("yaml").line_number(true).searchable(true));
        Self { editor, dock, loaded: None, creates, sorted: false, managed: false, busy: false, error: None, _work: Task::ready(()) }
    }

    /// Reads the object once. A later change in the cluster does not touch the text of the user.
    fn load(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = true;
        let work = run(target.for_edit());
        self._work = cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            // The tab can be closed before the answer comes.
            _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok((target, object)) => {
                        this.loaded = Some(Loaded { target, object });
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
        (self.sorted, self.managed, self.error) = (sorted, managed, None);
        self.set_text(&object, window, cx);
    }

    fn save(&mut self, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let text = self.editor.read(cx).value();
        let result = if self.creates { self.apply(&text, close, window, cx) } else { self.patch(&text, close, window, cx) };
        self.error = result.err().map(Into::into);
        cx.notify();
    }

    fn patch(&mut self, text: &str, close: bool, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        let (Some(first), Some(loaded)) = (self.first(), &self.loaded) else { return Err("The object is not loaded.".into()) };
        let current = edit::parse(text).map_err(|e| e.to_string())?;
        let Some(save): Option<Save> = edit::changes(&first, &current).map_err(|e| e.to_string())? else {
            if close {
                cx.emit(Saved);
            }
            window.push_notification(Notification::info("There are no changes to save."), cx);
            return Ok(());
        };
        let target = loaded.target.clone();
        let name = format!("{} {} updated.", target.api.kind, target.name);
        let work = run({
            let target = target.clone();
            async move { target.save(save).await }
        });
        self.busy = true;
        self._work = cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(()) => {
                        window.push_notification(Notification::success(name), cx);
                        if close { cx.emit(Saved) } else { this.load(target, window, cx) }
                    }
                    Err(error) => this.error = Some(error.to_string().into()),
                }
                cx.notify();
            });
        });
        Ok(())
    }

    fn apply(&mut self, text: &str, close: bool, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        let objects = edit::parse_all(text).map_err(|e| e.to_string())?;
        if objects.is_empty() {
            return Err("There is nothing to create.".into());
        }
        let Some(cli) = self.dock.update(cx, |dock, cx| dock.cli(cx)).ok() else { return Err("The cluster is disconnected.".into()) };
        self.busy = true;
        self._work = cx.spawn_in(window, async move |this, cx| {
            let mut problems = Vec::new();
            match cli.await {
                Err(error) => problems.push(error),
                Ok(cli) => {
                    for object in objects {
                        let cli = cli.clone();
                        match run(async move { cli.apply(object).await }).await {
                            Ok(made) => {
                                let text = format!("{} {} successfully created.", made.str("/kind"), made.str("/metadata/name"));
                                _ = this.update_in(cx, |_, window, cx| window.push_notification(Notification::success(text), cx));
                            }
                            Err(error) => problems.push(error.to_string()),
                        }
                    }
                }
            }
            _ = this.update(cx, |this, cx| {
                this.busy = false;
                if problems.is_empty() {
                    if close {
                        cx.emit(Saved);
                    }
                } else {
                    this.error = Some(problems.join("\n").into());
                }
                cx.notify();
            });
        });
        Ok(())
    }

    fn render_templates(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.entity().downgrade();
        Button::new("templates").outline().compact().label("Select Template ...").dropdown_caret(true).dropdown_menu(move |mut menu, _, _| {
            for (name, text) in TEMPLATES {
                let this = this.clone();
                menu = menu.item(PopupMenuItem::new(*name).on_click(move |_, window, cx| {
                    // The tab can be closed while its menu is open.
                    _ = this.update(cx, |this, cx| {
                        this.editor.update(cx, |editor, cx| editor.set_value(*text, window, cx));
                        this.error = None;
                        cx.notify();
                    });
                }));
            }
            menu.scrollable(true).max_h(px(320.))
        })
    }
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
        let ready = !self.busy && (self.creates || self.loaded.is_some());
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
                    .when(waiting, |el| el.child(div().text_color(p.text_color_secondary).child("Applying...")))
                    .child(Button::new("edit-cancel").ghost().compact().label("Cancel").on_click(cx.listener(|_, _, _, cx| cx.emit(Saved))))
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
            .child(div().flex_1().min_h_0().bg(cx.global::<ActiveTheme>().editor_background).child(Editor::new(&self.editor).appearance(false).h(relative(1.))))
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
        let weak = cx.entity().downgrade();
        let view = cx.new(|cx| EditView::edit(weak, target, window, cx));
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
            let objects = k8r_core::edit::parse_all(text).unwrap();
            assert!(!objects.is_empty() && objects.iter().all(|o| o["kind"].is_string()), "{name}");
        }
    }
}
