//! Pages with input fields: a new cluster and the settings of a cluster.

use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::switch::Switch;
use gpui_kit::prelude::*;
use gpui_kit::*;
use k8r_core::kubeconfig::{self, Entry};
use k8r_core::state::{ClusterSettings, app_folder};

use crate::store::store;
use crate::theme::pal;

/// The page is finished and can be left.
pub struct Done;

pub struct AddCluster {
    editor: Entity<EditorState>,
    /// The contexts of the pasted text, or what is wrong with it.
    found: Result<Vec<String>, SharedString>,
    _change: Subscription,
}

impl EventEmitter<Done> for AddCluster {}

impl AddCluster {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| EditorState::new(window, cx).language("yaml").line_number(true));
        let _change = cx.subscribe(&editor, |this, editor, event, cx| {
            if matches!(event, InputEvent::Change) {
                let text = editor.read(cx).value();
                this.found = if text.trim().is_empty() { Ok(Vec::new()) } else { kubeconfig::contexts(&text).map_err(|e| e.to_string().into()) };
                cx.notify();
            }
        });
        Self { editor, found: Ok(Vec::new()), _change }
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).value();
        match kubeconfig::add_pasted(&text, &app_folder("k8r").join("kubeconfigs")) {
            Ok(entries) => {
                store(cx).update(cx, |store, cx| {
                    // The next check of the files finds them too, but that can take 3 s.
                    let new: Vec<_> = entries.iter().filter(|e| store.entry(&e.id).is_none()).cloned().collect();
                    store.entries.extend(new);
                    store.change(cx, |state| {
                        for entry in entries.into_iter().filter(|e| !state.clusters.iter().any(|c| c.id == e.id)).collect::<Vec<_>>() {
                            state.clusters.push(settings_of(&entry));
                        }
                    });
                });
                cx.emit(Done);
            }
            Err(error) => {
                self.found = Err(error.to_string().into());
                cx.notify();
            }
        }
    }
}

fn settings_of(entry: &Entry) -> ClusterSettings {
    ClusterSettings { id: entry.id.clone(), kube_config_path: entry.path.clone(), context_name: entry.context.clone(), ..Default::default() }
}

fn page(title: impl Into<SharedString>, cx: &App) -> Div {
    let p = pal(cx);
    let title = div().text_size(px(20.)).text_color(p.text_color_accent).child(title.into());
    div().w_full().max_w(px(740.)).flex().flex_col().gap(px(16.)).child(title)
}

impl Render for AddCluster {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let (count, note, color) = match &self.found {
            Ok(names) if names.is_empty() => (0, SharedString::default(), p.text_color_secondary),
            Ok(names) => (names.len(), format!("Contexts: {}", names.join(", ")).into(), p.text_color_secondary),
            Err(error) => (0, error.clone(), p.color_error),
        };
        div().id("add-cluster").size_full().overflow_y_scroll().p(px(24.)).flex().justify_center().child(
            page("Add clusters", cx)
                .child("Paste a kubeconfig. k8r keeps it in a file of its own and does not change ~/.kube/config.")
                .child(div().h(px(420.)).border_1().border_color(p.border_color).child(Editor::new(&self.editor).h(relative(1.))))
                .child(div().text_color(color).child(note))
                .child(div().flex().child(
                    Button::new("add").primary().disabled(count == 0).label(if count > 1 { "Add clusters" } else { "Add cluster" }).on_click(cx.listener(|this, _, _, cx| this.add(cx))),
                )),
        )
    }
}

type Read = fn(&ClusterSettings) -> String;
type Write = fn(&mut ClusterSettings, String);

fn names(text: &str) -> Vec<String> {
    text.split([',', ' ', '\n']).filter(|n| !n.is_empty()).map(ToOwned::to_owned).collect()
}

/// Title, help, then how the field reads and writes the settings.
const FIELDS: &[(&str, &str, Read, Write)] = &[
    ("Name", "Empty: the name of the context.", |s| s.preferences.cluster_name.clone(), |s, v| s.preferences.cluster_name = v),
    (
        "Icon text",
        "Up to three letters for the icon.",
        |s| s.preferences.icon_short_name.clone().unwrap_or_default(),
        |s, v| s.preferences.icon_short_name = Some(v.chars().take(3).collect()).filter(|t: &String| !t.is_empty()),
    ),
    (
        "Namespaces",
        "Fill this in when you may not list the namespaces of the cluster. Separate the names with commas.",
        |s| s.accessible_namespaces.join(", "),
        |s, v| s.accessible_namespaces = names(&v),
    ),
    ("HTTPS proxy", "For example http://proxy:3128. Empty: the proxy of the kubeconfig.", |s| s.preferences.https_proxy.clone(), |s, v| s.preferences.https_proxy = v),
];

/// The changes of the connection work after a reconnect.
pub struct ClusterForm {
    entry: Entry,
    inputs: Vec<Entity<InputState>>,
    _changes: Vec<Subscription>,
}

impl ClusterForm {
    pub fn new(entry: Entry, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = store(cx).read(cx).settings(&entry.id);
        let inputs: Vec<_> = FIELDS.iter().map(|(_, _, read, _)| cx.new(|cx| InputState::new(window, cx).default_value(read(&settings)))).collect();
        let watch = |(input, (_, _, _, write)): (&Entity<InputState>, &'static (&str, &str, Read, Write))| {
            cx.subscribe(input, move |this: &mut Self, input, event, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = input.read(cx).value().trim().to_owned();
                    this.change(cx, |settings| write(settings, value));
                }
            })
        };
        let _changes = inputs.iter().zip(FIELDS).map(watch).collect();
        Self { entry, inputs, _changes }
    }

    fn change(&self, cx: &mut Context<Self>, change: impl FnOnce(&mut ClusterSettings)) {
        store(cx).update(cx, |store, cx| {
            store.change(cx, |state| {
                let at = state.clusters.iter().position(|c| c.id == self.entry.id).unwrap_or_else(|| {
                    state.clusters.push(settings_of(&self.entry));
                    state.clusters.len() - 1
                });
                if let Some(settings) = state.clusters.get_mut(at) {
                    change(settings);
                }
            });
        });
        cx.notify();
    }
}

impl Render for ClusterForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let skip = store(cx).read(cx).settings(&self.entry.id).preferences.skip_namespace_authorization_check;
        let fields = self.inputs.iter().zip(FIELDS).map(|(input, (title, help, _, _))| {
            div().flex().flex_col().gap(px(6.)).child(*title).child(Input::new(input).aria_label(*title)).child(div().text_size(px(12.)).text_color(p.text_color_secondary).child(*help))
        });
        div().id("cluster-form").size_full().overflow_y_scroll().p(px(24.)).flex().justify_center().child(
            page(format!("Settings: {}", self.entry.context), cx)
                .child(div().text_color(p.text_color_secondary).child(format!("{} ({})", self.entry.path.display(), self.entry.server)))
                .children(fields)
                .child(
                    Switch::new("skip-check")
                        .checked(skip)
                        .label("Show all kinds without a check of my permissions")
                        .on_click(cx.listener(|this, on: &bool, _, cx| {
                            let on = *on;
                            this.change(cx, |settings| settings.preferences.skip_namespace_authorization_check = on);
                        })),
                )
                .child(div().text_color(p.text_color_secondary).child("Reconnect to the cluster to use new namespaces, a new proxy or a new permission check.")),
        )
    }
}
