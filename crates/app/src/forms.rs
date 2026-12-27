//! Pages with input fields: a new cluster and the settings of a cluster.

use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::switch::Switch;
use gpui_kit::prelude::*;
use gpui_kit::*;
use k8r_core::kubeconfig::{self, Entry};
use k8r_core::prometheus::Provider;
use k8r_core::state::{ClusterSettings, PrometheusProvider, PrometheusService, app_folder};

use crate::store::store;
use crate::theme::pal;
use crate::ui::px;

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

type Field = (&'static str, &'static str, Read, Write);
/// Whether a field is shown for a provider.
type IsShown = fn(Option<Provider>) -> bool;

/// Title, help, then how the field reads and writes the settings.
const FIELDS: &[Field] = &[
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

fn service(settings: &ClusterSettings) -> PrometheusService {
    settings.preferences.prometheus.clone().unwrap_or_default()
}

fn change_service(settings: &mut ClusterSettings, change: impl FnOnce(&mut PrometheusService)) {
    let mut service = service(settings);
    change(&mut service);
    settings.preferences.prometheus = Some(service).filter(|s| *s != PrometheusService::default());
}

fn provider(settings: &ClusterSettings) -> Option<Provider> {
    settings.preferences.prometheus_provider.as_ref().and_then(|p| Provider::find(&p.kind))
}

const ADDRESS: &str = "Prometheus service address";
const TOKEN: &str = "Bearer token";

/// The fields of the metrics. The last value says for which provider the field is shown.
const METRICS: &[(Field, IsShown)] = &[
    (
        (
            ADDRESS,
            "<namespace>/<service>:<port>. Empty: k8r looks for the service.",
            |s| service(s).address(),
            // The page tells the user about a text that is not an address.
            |s, v| change_service(s, |p| _ = p.set_address(&v)),
        ),
        |p| p.is_some_and(Provider::has_address),
    ),
    (
        (
            "Custom path prefix",
            "The start of the path of each request, for example /prometheus.",
            |s| service(s).prefix,
            |s, v| change_service(s, |p| p.prefix = if v.is_empty() { v } else { format!("/{}", v.trim_start_matches('/')) }),
        ),
        |p| p.is_some_and(Provider::has_address),
    ),
    (
        (
            "Prometheus ingress/route",
            "The external URL of Prometheus. k8r then connects to it directly and not through the API server.",
            |s| service(s).direct_url,
            |s, v| change_service(s, |p| p.direct_url = v),
        ),
        |p| p == Some(Provider::OpenShift),
    ),
    (
        (
            TOKEN,
            "The token of a service account that can read the metrics. k8r sends it only to the ingress or route above, and keeps it in its settings file.",
            |s| service(s).bearer_token,
            |s, v| change_service(s, |p| p.bearer_token = v),
        ),
        |p| p == Some(Provider::OpenShift),
    ),
    (
        (
            "Filesystem mountpoints",
            "The file systems that count for the disk of a node, as a regular expression. Empty: /|/local.",
            |s| s.preferences.filesystem_mountpoints.clone(),
            |s, v| s.preferences.filesystem_mountpoints = v,
        ),
        |_| true,
    ),
];

/// The kinds with charts that the user can hide.
const CHARTS: [&str; 12] =
    ["Cluster", "Node", "Pod", "Deployment", "StatefulSet", "Container", "Ingress", "PersistentVolumeClaim", "ReplicaSet", "DaemonSet", "Job", "Namespace"];

/// The changes of the connection work after a reconnect.
pub struct ClusterForm {
    entry: Entry,
    /// In the order of `FIELDS` and then `METRICS`.
    inputs: Vec<(Entity<InputState>, &'static Field)>,
    _changes: Vec<Subscription>,
}

impl ClusterForm {
    pub fn new(entry: Entry, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = store(cx).read(cx).settings(&entry.id);
        let fields = FIELDS.iter().chain(METRICS.iter().map(|(field, _)| field));
        let inputs: Vec<_> = fields.map(|field| (cx.new(|cx| InputState::new(window, cx).default_value(field.2(&settings)).masked(field.0 == TOKEN)), field)).collect();
        let watch = |(input, field): &(Entity<InputState>, &'static Field)| {
            let write = field.3;
            cx.subscribe(input, move |this: &mut Self, input, event, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = input.read(cx).value().trim().to_owned();
                    this.change(cx, |settings| write(settings, value));
                }
            })
        };
        let _changes = inputs.iter().map(watch).collect();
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

    fn render_field(&self, input: &Entity<InputState>, (title, help, ..): &Field, cx: &App) -> Div {
        let p = pal(cx);
        let is_bad = *title == ADDRESS && !PrometheusService::default().set_address(input.read(cx).value().trim());
        let (note, color) = if is_bad { ("This is not an address. Write <namespace>/<service>:<port>. k8r uses the last correct address.", p.color_error) } else { (*help, p.text_color_secondary) };
        let field = if *title == TOKEN { Input::new(input).mask_toggle() } else { Input::new(input) };
        div().flex().flex_col().gap(px(6.)).child(*title).child(field.aria_label(*title)).child(div().text_size(px(12.)).text_color(color).child(note))
    }

    /// A button with a menu. `set` gets the place of the chosen item.
    fn render_choice(&self, title: &'static str, items: Vec<SharedString>, chosen: usize, set: fn(&mut ClusterSettings, usize), cx: &Context<Self>) -> Div {
        let this = cx.entity().downgrade();
        let label = items.get(chosen).cloned().unwrap_or_default();
        let button = Button::new(title).outline().accessibility_label(title).label(label).dropdown_caret(true).dropdown_menu(move |mut menu, _, _| {
            for (ix, item) in items.iter().enumerate() {
                let this = this.clone();
                menu = menu.item(PopupMenuItem::new(item.clone()).checked(ix == chosen).on_click(move |_, _, cx| {
                    // The page can be closed while the menu is open.
                    _ = this.update(cx, |this, cx| this.change(cx, |settings| set(settings, ix)));
                }));
            }
            menu
        });
        div().flex().flex_col().gap(px(6.)).child(title).child(div().flex().child(button))
    }

    fn render_metrics(&self, settings: &ClusterSettings, cx: &mut Context<Self>) -> Div {
        let p = pal(cx);
        let provider = provider(settings);
        let titles = ["Auto Detect Prometheus"].into_iter().chain(Provider::ALL.map(Provider::title)).map(Into::into).collect();
        let chosen = Provider::ALL.into_iter().position(|p| Some(p) == provider).map_or(0, |ix| ix + 1);
        let providers = self.render_choice("Prometheus", titles, chosen, |settings, ix| {
            let provider = ix.checked_sub(1).and_then(|ix| Provider::ALL.get(ix));
            settings.preferences.prometheus_provider = provider.map(|p| PrometheusProvider { kind: p.id().into() });
        }, cx);
        let is_get = settings.preferences.prometheus_request_method == "GET";
        let method = self.render_choice("Prometheus request method", vec!["POST".into(), "GET".into()], usize::from(is_get), |settings, ix| {
            settings.preferences.prometheus_request_method = if ix == 1 { "GET" } else { "POST" }.into();
        }, cx);
        let https = provider.is_some_and(Provider::has_address).then(|| {
            Switch::new("https").checked(service(settings).https).label("Use HTTPS for Prometheus requests").on_click(cx.listener(|this, on: &bool, _, cx| {
                let on = *on;
                this.change(cx, |settings| change_service(settings, |p| p.https = on));
            }))
        });
        let fields: Vec<_> =
            self.inputs.iter().skip(FIELDS.len()).zip(METRICS).filter(|(_, (_, is_shown))| is_shown(provider)).map(|((input, field), _)| self.render_field(input, field, cx)).collect();
        let hidden = &settings.preferences.hidden_metrics;
        let boxes = CHARTS.map(|kind| {
            div().w(px(220.)).child(Checkbox::new(kind).label(kind).checked(hidden.iter().any(|h| h == kind)).on_click(cx.listener(move |this, on: &bool, _, cx| {
                let on = *on;
                this.change(cx, |settings| {
                    let hidden = &mut settings.preferences.hidden_metrics;
                    hidden.retain(|h| h != kind);
                    if on {
                        hidden.push(kind.into());
                    }
                });
            })))
        });
        let set_all = |id: &'static str, title: &'static str, kinds: &'static [&'static str]| {
            Button::new(id).outline().label(title).on_click(cx.listener(move |this, _, _, cx| {
                this.change(cx, |settings| settings.preferences.hidden_metrics = kinds.iter().map(|k| (*k).into()).collect());
            }))
        };
        let buttons = div().flex().gap(px(8.)).child(set_all("hide-all", "Hide all metrics", &CHARTS)).child(set_all("hide-none", "Reset", &[]).disabled(hidden.is_empty()));
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(div().pt(px(16.)).text_size(px(16.)).text_color(p.text_color_accent).child("Metrics"))
            .child(providers)
            .children(https)
            .children(fields)
            .child(method)
            .child("Hide metrics from the UI")
            .child(div().flex().flex_wrap().gap(px(8.)).children(boxes))
            .child(buttons)
            .when(hidden.is_empty(), |el| el.child(div().text_color(p.text_color_secondary).child("All metrics are visible on the UI")))
    }
}

impl Render for ClusterForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let settings = store(cx).read(cx).settings(&self.entry.id);
        let metrics = self.render_metrics(&settings, cx);
        let fields: Vec<_> = self.inputs.iter().take(FIELDS.len()).map(|(input, field)| self.render_field(input, field, cx)).collect();
        div().id("cluster-form").size_full().overflow_y_scroll().p(px(24.)).flex().justify_center().child(
            page(format!("Settings: {}", self.entry.context), cx)
                .child(div().text_color(p.text_color_secondary).child(format!("{} ({})", self.entry.path.display(), self.entry.server)))
                .children(fields)
                .child(
                    Switch::new("skip-check")
                        .checked(settings.preferences.skip_namespace_authorization_check)
                        .label("Show all kinds without a check of my permissions")
                        .on_click(cx.listener(|this, on: &bool, _, cx| {
                            let on = *on;
                            this.change(cx, |settings| settings.preferences.skip_namespace_authorization_check = on);
                        })),
                )
                .child(div().text_color(p.text_color_secondary).child("Reconnect to the cluster to use new namespaces, a new proxy or a new permission check."))
                .child(metrics.pb(px(24.))),
        )
    }
}
