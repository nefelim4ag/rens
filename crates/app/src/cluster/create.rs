//! The windows that make a new object, and the one that changes the subjects of a role binding.

use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::input::{Enter, InputEvent, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use rens_core::actions::names;
use rens_core::details::encode;
use rens_core::json::Json;
use serde_json::{Value, json};

use super::*;

const RBAC: &str = "rbac.authorization.k8s.io";
const TOKEN: &str = "kubernetes.io/service-account-token";
const QUOTAS: [&str; 18] = [
    "limits.cpu",
    "limits.memory",
    "requests.cpu",
    "requests.memory",
    "requests.storage",
    "persistentvolumeclaims",
    "count/pods",
    "count/persistentvolumeclaims",
    "count/services",
    "count/secrets",
    "count/configmaps",
    "count/replicationcontrollers",
    "count/deployments.apps",
    "count/replicasets.apps",
    "count/statefulsets.apps",
    "count/jobs.batch",
    "count/cronjobs.batch",
    "count/deployments.extensions",
];

pub fn is_known(kind: &str) -> bool {
    ["Namespace", "Secret", "ResourceQuota", "ServiceAccount", "Role", "ClusterRole", "RoleBinding", "ClusterRoleBinding"].contains(&kind)
}

/// A line of a secret: an annotation, a label or a value.
struct Line {
    group: &'static str,
    key: Entity<InputState>,
    value: Entity<TextareaState>,
    /// The type of the secret needs this line.
    is_required: bool,
}

struct Form {
    api: ApiResource,
    /// The user changes this binding.
    binding: Option<Rc<Value>>,
    name: Entity<InputState>,
    /// `None` for a kind without a namespace.
    namespace: Option<String>,
    namespaces: Vec<String>,
    is_token: bool,
    lines: Vec<Line>,
    quota: usize,
    amount: Entity<InputState>,
    quotas: Vec<(&'static str, String)>,
    /// The kind, the namespace and the name.
    roles: Vec<(&'static str, Option<String>, String)>,
    is_loading: bool,
    role: Option<(String, String)>,
    accounts: Vec<(String, String)>,
    subjects: Vec<Value>,
    users: Entity<InputState>,
    groups: Entity<InputState>,
    is_busy: bool,
    error: Option<SharedString>,
    _load: Task<()>,
    _inputs: Vec<Subscription>,
}

/// Names between commas.
fn split(text: &str) -> impl Iterator<Item = &str> {
    text.split(',').map(str::trim).filter(|t| !t.is_empty())
}

fn subject(kind: &str, name: &str) -> Value {
    json!({"kind": kind, "name": name, "apiGroup": RBAC})
}

fn account(namespace: &str, name: &str) -> Value {
    json!({"kind": "ServiceAccount", "name": name, "namespace": namespace})
}

fn is_account(subject: &Value, namespace: &str, name: &str) -> bool {
    subject.str("/kind") == "ServiceAccount" && subject.str("/name") == name && subject.str("/namespace") == namespace
}

/// An empty value removes the quota.
fn put_quota(quotas: &mut Vec<(&'static str, String)>, name: &'static str, value: String) {
    quotas.retain(|(n, _)| *n != name);
    if !value.is_empty() {
        quotas.push((name, value));
    }
}

fn add(subjects: &mut Vec<Value>, kind: &str, text: &str) {
    for name in split(text) {
        if !subjects.iter().any(|s| s.str("/kind") == kind && s.str("/name") == name) {
            subjects.push(subject(kind, name));
        }
    }
}

impl Form {
    fn new(cluster: &Cluster, api: ApiResource, binding: Option<Rc<Value>>, all: Vec<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut input = |text: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(text));
        let (name, amount) = (input("Name"), input("Value"));
        let (users, groups) = (input("Names of users, with commas between them"), input("Names of groups, with commas between them"));
        let mut _inputs = Vec::new();
        for (field, kind) in [(&users, "User"), (&groups, "Group")] {
            _inputs.push(cx.subscribe_in(field, window, move |this, field, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    add(&mut this.subjects, kind, &field.read(cx).value());
                    field.update(cx, |field, cx| field.set_value("", window, cx));
                    cx.notify();
                }
            }));
        }
        _inputs.push(cx.subscribe_in(&amount, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.set_quota(window, cx);
            }
        }));
        let old = binding.as_deref().unwrap_or(&Value::Null);
        if binding.is_none() {
            name.update(cx, |name, cx| name.focus(window, cx));
        } else {
            name.update(cx, |name, cx| name.set_value(old.str("/metadata/name").to_owned(), window, cx));
        }
        let is_namespaced = cluster.kind(&api.group, &api.kind).is_some_and(|k| k.namespaced);
        let namespace = is_namespaced.then(|| Some(old.str("/metadata/namespace").to_owned()).filter(|n| !n.is_empty()).unwrap_or_else(|| "default".into()));
        let role = binding.as_ref().map(|b| (b.str("/roleRef/kind").to_owned(), b.str("/roleRef/name").to_owned()));
        let subjects = old.list("/subjects").to_vec();
        let mut this = Self {
            binding,
            name,
            namespace,
            namespaces: all,
            is_token: false,
            lines: Vec::new(),
            quota: 0,
            amount,
            quotas: Vec::new(),
            roles: Vec::new(),
            is_loading: false,
            role,
            accounts: Vec::new(),
            subjects,
            users,
            groups,
            is_busy: false,
            error: None,
            _load: Task::ready(()),
            _inputs,
            api,
        };
        if this.is_binding() {
            this.load(cluster, cx);
        }
        this
    }

    fn is_binding(&self) -> bool {
        self.api.kind.ends_with("Binding")
    }

    /// Gets the names of the roles and of the service accounts.
    fn load(&mut self, cluster: &Cluster, cx: &mut Context<Self>) {
        let kinds: &[&'static str] = if self.namespace.is_some() { &["Role", "ClusterRole"] } else { &["ClusterRole"] };
        let asked: Vec<_> = kinds.iter().filter_map(|k| Some((*k, cluster.kind(RBAC, k)?))).collect();
        let asked = asked.into_iter().chain(cluster.kind("", "ServiceAccount").map(|k| ("ServiceAccount", k)));
        let asked = asked.filter_map(|(name, kind)| Some((name, kind.api.clone(), cluster.query(kind, &[])?)));
        let (client, asked) = (cluster.client.clone(), asked.collect::<Vec<_>>());
        let work = ask(async move {
            let mut out = Vec::new();
            for (kind, api, query) in asked {
                out.push((kind, names(&client, &api, &query).await));
            }
            Ok(out)
        });
        self.is_loading = true;
        self._load = cx.spawn(async move |this, cx| {
            let found = work.await;
            // The window can be closed before the answer comes.
            _ = this.update(cx, |this, cx| {
                this.is_loading = false;
                for (kind, names) in found.unwrap_or_default() {
                    match names {
                        Ok(names) if kind == "ServiceAccount" => this.accounts = names.into_iter().map(|(ns, name)| (ns.unwrap_or_default(), name)).collect(),
                        Ok(names) => this.roles.extend(names.into_iter().map(|(ns, name)| (kind, ns, name))),
                        Err(error) => this.error = Some(format!("{kind}: {error}").into()),
                    }
                }
                cx.notify();
            });
        });
    }

    fn set_quota(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(quota), value) = (QUOTAS.get(self.quota), self.amount.read(cx).value().trim().to_owned()) else { return };
        put_quota(&mut self.quotas, quota, value);
        self.amount.update(cx, |amount, cx| amount.set_value("", window, cx));
        cx.notify();
    }

    fn add_line(&mut self, group: &'static str, key: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let is_required = !key.is_empty();
        let key = cx.new(|cx| InputState::new(window, cx).placeholder("Name").default_value(key));
        let value = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 5).placeholder("Value"));
        self.lines.push(Line { group, key, value, is_required });
        cx.notify();
    }

    fn set_type(&mut self, is_token: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.is_token = is_token;
        self.lines.retain(|l| !l.is_required);
        if is_token {
            self.add_line("annotations", "kubernetes.io/service-account.name", window, cx);
        }
        cx.notify();
    }

    /// The fields that the kind needs, or what the user has to do first.
    fn body(&self, cx: &App) -> Result<Value, &'static str> {
        if self.name.read(cx).value().trim().is_empty() {
            return Err("Enter a name.");
        }
        match &*self.api.kind {
            "Secret" => {
                let missing = |l: &&Line| l.is_required && l.value.read(cx).value().trim().is_empty();
                if self.lines.iter().any(|l| missing(&l)) {
                    return Err("A service account token needs the name of the service account.");
                }
                let of = |group: &str, encode: fn(String) -> String| -> serde_json::Map<String, Value> {
                    let pairs = self.lines.iter().filter(|l| l.group == group).map(|l| (l.key.read(cx).value().trim().to_owned(), l.value.read(cx).value().to_string()));
                    pairs.filter(|(k, _)| !k.is_empty()).map(|(k, v)| (k, encode(v).into())).collect()
                };
                let (annotations, labels, data) = (of("annotations", |v| v), of("labels", |v| v), of("data", |v| encode(v.into_bytes())));
                Ok(json!({"type": if self.is_token { TOKEN } else { "Opaque" }, "metadata": {"annotations": annotations, "labels": labels}, "data": data}))
            }
            "ResourceQuota" => {
                // With the value that is still in the field.
                let mut quotas = self.quotas.clone();
                let typed = self.amount.read(cx).value().trim().to_owned();
                if let Some(quota) = QUOTAS.get(self.quota).filter(|_| !typed.is_empty()) {
                    put_quota(&mut quotas, quota, typed);
                }
                let hard: serde_json::Map<_, _> = quotas.into_iter().map(|(name, value)| (name.to_owned(), value.into())).collect();
                Ok(json!({"spec": {"hard": hard}}))
            }
            _ if self.is_binding() => {
                let Some((kind, name)) = &self.role else { return Err("Select a role.") };
                let subjects = self.all_subjects(cx);
                if subjects.is_empty() {
                    return Err("Add a user, a group or a service account.");
                }
                Ok(json!({"roleRef": {"apiGroup": RBAC, "kind": kind, "name": name}, "subjects": subjects}))
            }
            "Role" | "ClusterRole" => Ok(json!({"rules": []})),
            _ => Ok(json!({})),
        }
    }

    /// With the names that are still in the fields.
    fn all_subjects(&self, cx: &App) -> Vec<Value> {
        let mut subjects = self.subjects.clone();
        add(&mut subjects, "User", &self.users.read(cx).value());
        add(&mut subjects, "Group", &self.groups.read(cx).value());
        subjects
    }

    fn render_lines(&self, group: &'static str, title: &'static str, cx: &mut Context<Self>) -> Div {
        let more = ui::icon_button(group, "add_circle_outline", "Add field", ui::ICON_SMALL, cx).on_click(cx.listener(move |this, _, window, cx| this.add_line(group, "", window, cx)));
        let lines = self.lines.iter().enumerate().filter(|(_, l)| l.group == group).map(|(ix, line)| {
            let remove = (!line.is_required).then(|| {
                ui::icon_button(("remove-line", ix), "remove_circle_outline", "Remove field", ui::ICON_SMALL, cx).on_click(cx.listener(move |this, _, _, cx| {
                    if ix < this.lines.len() {
                        this.lines.remove(ix);
                    }
                    cx.notify();
                }))
            });
            div().flex().items_center().gap(px(8.)).child(div().flex_1().child(Input::new(&line.key).disabled(line.is_required))).child(div().flex_1().child(Textarea::new(&line.value))).children(remove)
        });
        div().flex().flex_col().gap(px(8.)).child(div().flex().items_center().gap(px(8.)).child(title).child(more.test_support())).children(lines.collect::<Vec<_>>())
    }

    fn render_secret(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.entity().downgrade();
        let kinds = vec!["Opaque".into(), "Service Account Token".into()];
        // The window can be closed while its menu is open.
        let kind = ui::choice("Secret type", kinds, usize::from(self.is_token), move |ix, window, cx| _ = this.update(cx, |this, cx| this.set_type(ix == 1, window, cx)));
        let groups = [("annotations", "Annotations"), ("labels", "Labels"), ("data", "Data")].map(|(group, title)| self.render_lines(group, title, cx));
        div().flex().flex_col().gap(px(12.)).child(field("Secret type", kind)).children(groups)
    }

    fn render_quotas(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.entity().downgrade();
        let choice = ui::choice("Quota", QUOTAS.map(Into::into).into(), self.quota, move |ix, _, cx| {
            _ = this.update(cx, |this, cx| {
                this.quota = ix;
                cx.notify();
            });
        });
        let set = Button::new("set-quota").primary().label("Set").on_click(cx.listener(|this, _, window, cx| this.set_quota(window, cx)));
        let lines = self.quotas.iter().enumerate().map(|(ix, (name, value))| chip(("quota", ix), format!("{name}: {value}"), cx, move |this| _ = (ix < this.quotas.len()).then(|| this.quotas.remove(ix))));
        let lines = lines.collect::<Vec<_>>();
        let row = div().flex().items_center().gap(px(8.)).child(choice).child(div().flex_1().child(Input::new(&self.amount)).on_action(keep_enter)).child(set);
        div().flex().flex_col().gap(px(8.)).child("Values").child(row).child(div().flex().flex_wrap().gap(px(8.)).children(lines))
    }

    fn render_binding(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.entity().downgrade();
        let role = match (&self.binding, &self.role) {
            (Some(_), Some((kind, name))) => format!("{kind}: {name}").into_any_element(),
            _ => {
                let roles: Vec<_> = self.roles.iter().filter(|(_, ns, _)| ns.is_none() || *ns == self.namespace).map(|(kind, _, name)| (*kind, name.clone())).collect();
                let chosen = roles.iter().position(|(k, n)| self.role.as_ref().is_some_and(|(kind, name)| kind == k && name == n));
                let first = if self.is_loading { "Loading ..." } else if roles.is_empty() { "No roles found" } else { "Select a role ..." };
                let titles = [first.into()].into_iter().chain(roles.iter().map(|(kind, name)| if self.namespace.is_some() { format!("{kind}: {name}") } else { name.clone() }.into())).collect();
                let this = this.clone();
                let choose = move |ix: usize, window: &mut Window, cx: &mut App| {
                    let role = ix.checked_sub(1).and_then(|ix| roles.get(ix)).map(|(kind, name)| ((*kind).to_owned(), name.clone()));
                    _ = this.update(cx, |this, cx| this.set_role(role, window, cx));
                };
                ui::choice("Role", titles, chosen.map_or(0, |ix| ix + 1), choose).into_any_element()
            }
        };
        let accounts = self.accounts.clone();
        let label = Button::new("accounts").outline().accessibility_label("Service accounts").label("Select service accounts ...").dropdown_caret(true);
        let accounts = label.dropdown_menu(move |menu, _, cx| {
            let chosen = this.upgrade().map(|this| this.read(cx).subjects.clone()).unwrap_or_default();
            accounts.iter().fold(menu.scrollable(true).max_h(px(300.)), |menu, (namespace, name)| {
                let (this, namespace, name) = (this.clone(), namespace.clone(), name.clone());
                let is_chosen = chosen.iter().any(|s| is_account(s, &namespace, &name));
                menu.item(PopupMenuItem::new(format!("{name} ({namespace})")).checked(is_chosen).on_click(move |_, _, cx| {
                    _ = this.update(cx, |this, cx| {
                        let before = this.subjects.len();
                        this.subjects.retain(|s| !is_account(s, &namespace, &name));
                        if this.subjects.len() == before {
                            this.subjects.push(account(&namespace, &name));
                        }
                        cx.notify();
                    });
                }))
            })
        });
        let chips = |kind: &str, cx: &mut Context<Self>| {
            let of = self.subjects.iter().enumerate().filter(|(_, s)| s.str("/kind") == kind);
            let chips: Vec<_> = of
                .map(|(ix, s)| {
                    let text = if kind == "ServiceAccount" { format!("{} ({})", s.str("/name"), s.str("/namespace")) } else { s.str("/name").to_owned() };
                    chip(("subject", ix), text, cx, move |this| _ = (ix < this.subjects.len()).then(|| this.subjects.remove(ix)))
                })
                .collect();
            div().flex().flex_wrap().gap(px(8.)).children(chips)
        };
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(field(if self.namespace.is_some() { "Role Reference" } else { "Cluster Role Reference" }, role))
            .child(field("Users", Input::new(&self.users)).on_action(keep_enter).child(chips("User", cx)))
            .child(field("Groups", Input::new(&self.groups)).on_action(keep_enter).child(chips("Group", cx)))
            .child(field("Service Accounts", div().child(accounts)).child(chips("ServiceAccount", cx)))
    }

    /// A binding gets the name of its role, unless the user wrote another one.
    fn set_role(&mut self, role: Option<(String, String)>, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().to_string();
        if name.is_empty() || self.role.as_ref().is_some_and(|(_, old)| *old == name) {
            let new = role.as_ref().map(|(_, name)| name.clone()).unwrap_or_default();
            self.name.update(cx, |field, cx| field.set_value(new, window, cx));
        }
        self.role = role;
        cx.notify();
    }
}

/// Enter adds the text of the field to its list. It must not also send the form.
fn keep_enter(_: &Enter, _: &mut Window, _: &mut App) {}

fn field(title: &'static str, input: impl IntoElement) -> Div {
    div().flex().flex_col().gap(px(4.)).child(title).child(input)
}

/// A text with a button that removes it.
fn chip(id: (&'static str, usize), text: String, cx: &mut Context<Form>, remove: impl Fn(&mut Form) + 'static) -> Div {
    let button = ui::icon_button(id, "close", "Remove", ui::ICON_SMALLEST, cx).on_click(cx.listener(move |this, _, _, cx| {
        remove(this);
        cx.notify();
    }));
    div().flex().items_center().gap(px(4.)).px(px(6.)).py(px(3.)).rounded(px(3.)).bg(pal(cx).color_vague).child(text).child(button)
}

impl Render for Form {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let extra = match &*self.api.kind {
            "Secret" => Some(self.render_secret(cx)),
            "ResourceQuota" => Some(self.render_quotas(cx)),
            _ if self.is_binding() => Some(self.render_binding(cx)),
            _ => None,
        };
        let this = cx.entity().downgrade();
        let is_new = self.binding.is_none();
        let namespace = self.namespace.clone().map(|current| {
            let mut all = self.namespaces.clone();
            if !all.contains(&current) {
                all.insert(0, current.clone());
            }
            let (chosen, titles) = (all.iter().position(|n| *n == current).unwrap_or_default(), all.iter().map(|n| n.clone().into()).collect());
            let choose = move |ix: usize, _: &mut Window, cx: &mut App| {
                _ = this.update(cx, |this, cx| {
                    this.namespace = all.get(ix).cloned();
                    // A role belongs to one namespace.
                    this.role.take_if(|(kind, _)| kind == "Role");
                    cx.notify();
                });
            };
            field("Namespace", if is_new { ui::choice("Namespace", titles, chosen, choose).into_any_element() } else { current.into_any_element() })
        });
        let name = if is_new { Input::new(&self.name).into_any_element() } else { self.name.read(cx).value().into_any_element() };
        let form = div().flex().flex_col().gap(px(12.)).child(field("Name", name)).children(namespace).children(extra);
        let error = self.error.clone().map(|e| div().text_color(pal(cx).color_error).child(e));
        div().id("create").max_h(px(520.)).overflow_y_scroll().child(form.children(error))
    }
}

impl ClusterPane {
    /// Opens the window for a new object, or for the subjects of `binding`.
    pub(super) fn create(&mut self, api: ApiResource, binding: Option<Rc<Value>>, window: &mut Window, cx: &mut Context<Self>) {
        let Status::Ready(cluster) = &self.status else { return };
        let target = Target { client: cluster.client.clone(), api: api.clone(), namespace: None, name: String::new(), uid: None };
        let all = self.names.iter().filter(|name| cluster.shows(name)).cloned().collect();
        let is_new = binding.is_none();
        let form = cx.new(|cx| Form::new(cluster, api.clone(), binding, all, window, cx));
        let pane = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (pane, fields, target) = (pane.clone(), form.clone(), target.clone());
            dialog
                .title(format!("{} {}", if is_new { "Create" } else { "Edit" }, api.kind))
                .width(px(560.))
                .child(form.clone())
                .button_props(DialogButtonProps::default().ok_text(if is_new { "Create" } else { "Update" }).show_cancel(true))
                // The window stays open until the cluster answers.
                .on_ok(move |_, window, cx| {
                    fields.update(cx, |form, cx| form.send(target.clone(), pane.clone(), window, cx));
                    false
                })
        });
    }
}

impl Form {
    fn send(&mut self, target: Target, pane: WeakEntity<ClusterPane>, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let body = match self.body(cx) {
            Ok(body) => body,
            Err(problem) => return self.error = Some(problem.into()),
        };
        if self.is_busy {
            return;
        }
        (self.is_busy, self.error) = (true, None);
        let target = Target { namespace: self.namespace.clone(), name: self.name.read(cx).value().trim().to_owned(), ..target };
        let made = ObjectRef {
            api_version: target.api.api_version.as_str().into(),
            kind: target.api.kind.as_str().into(),
            namespace: target.namespace.as_deref().map(Into::into),
            name: target.name.as_str().into(),
        };
        let binding = self.binding.as_deref().cloned();
        let work = run(async move {
            match binding {
                Some(binding) => target.set_subjects(&binding, body.list("/subjects")).await,
                None => target.create(body).await,
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            // The user can close the window before the answer comes.
            _ = this.update_in(cx, |this, window, cx| {
                this.is_busy = false;
                match result {
                    Ok(()) => {
                        window.close_dialog(cx);
                        _ = pane.update(cx, |pane, cx| pane.follow(&made, window, cx));
                    }
                    Err(error) => this.error = Some(error.to_string().into()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn a_quota_has_one_value() {
        let mut quotas = vec![("pods", "5".to_owned()), ("services", "1".to_owned())];
        super::put_quota(&mut quotas, "pods", "7".into());
        super::put_quota(&mut quotas, "services", String::new());
        assert_eq!(quotas, [("pods", "7".to_owned())]);
    }

    #[test]
    fn names_become_subjects_once() {
        let mut subjects = vec![super::account("a", "x"), super::subject("User", "ann")];
        super::add(&mut subjects, "User", " ann, bob ,,bob,");
        super::add(&mut subjects, "Group", "ann");
        assert_eq!(subjects.len(), 4);
        assert_eq!(subjects.get(2), Some(&json!({"kind": "User", "name": "bob", "apiGroup": super::RBAC})));
        assert!(super::is_account(&subjects[0], "a", "x") && !super::is_account(&subjects[0], "b", "x"));
    }
}
