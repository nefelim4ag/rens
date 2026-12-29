//! The panel with the details of one object. It draws `rens_core::details` and knows no kinds.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Disableable as _, Sizable as _, WindowExt as _};
use gpui_kit::prelude::*;
use gpui_kit::*;
use rens_core::actions::{Target, ask, run, token_secrets};
use rens_core::cluster::{ApiResource, Cluster};
use rens_core::details::{self, Detail, ManagedFields, Part, Port, Related};
use rens_core::kinds::Kind;
use rens_core::model::{Cell, Meter, ObjectRef, Row, Tone};
use rens_core::overview::fill_pod;
use rens_core::prometheus::Prometheus;
use rens_core::usage::{self, Usages};
use rens_core::watch::{self, Errors, Query, Update};
use rens_core::{format, json::Json, menu};
use serde_json::Value;

use crate::act::container_item;
use crate::dock::Dock;
use crate::forwards;
use crate::list::{ListEvent, brick, now, render_cell, render_meter, round_button};
use crate::metrics::{self, Charts, Feed};
use crate::store::store;
use crate::theme::{pal, tone};
use crate::ui::{self, px};

/// shortcut: a related list shows 200 rows, use the virtual list here if users have more.
const RELATED_ROWS: usize = 200;
/// shortcut: a shorter annotation fits in the narrowest panel, so a click does nothing. A longer one can fit too, and then a click only shows the button.
const SHORT: usize = 24;
/// A longer text would make each frame slow.
const TEXT_LIMIT: usize = 50_000;
/// How often the pods of the panel get new numbers.
const USAGE_TIME: Duration = Duration::from_secs(120);

/// A value of a config map or of a secret that the user can change.
struct Field {
    state: Entity<TextareaState>,
    value: Seen,
}

/// The value that the text of the user started from. It stays while the text is different, because saving compares it with the cluster.
struct Seen {
    /// The object that has the value.
    uid: String,
    /// `None` when the cluster does not have the key.
    saved: Option<String>,
    /// The text on its way to the cluster, and whether the watcher has brought it. Nothing replaces the text of the user before the answer.
    sent: Option<(String, bool)>,
    question: Option<Question>,
}

/// The cluster has something else than the user started from. The user chooses between it and the text.
struct Question {
    now: Option<String>,
    /// The object was deleted, and another one has its name now.
    is_new_object: bool,
    /// The user asked to see `now` of a secret. As for the field itself, this is for the key until the user hides it.
    is_shown: bool,
}

impl Seen {
    /// Notes what the object `uid` has `now`. `false` when `text` is not a change of the user, so that the field can show the cluster.
    fn update(&mut self, uid: &str, now: Option<String>, text: &str) -> bool {
        let is_other = self.uid != uid;
        if is_other {
            uid.clone_into(&mut self.uid);
            self.sent = None;
        }
        let old = self.question.take();
        let is_edited = now.as_deref() != Some(text) && (self.sent.is_some() || self.saved.as_deref() != Some(text));
        let is_sent = self.sent.as_ref().is_some_and(|(sent, _)| now.as_ref() == Some(sent));
        if is_edited {
            let is_new_object = is_other || old.as_ref().is_some_and(|q| q.is_new_object);
            let is_shown = !is_other && old.is_some_and(|q| q.is_shown);
            // The old value can also come back after the sent one.
            let is_newer = !is_sent && (now != self.saved || self.sent.as_ref().is_some_and(|(_, is_brought)| *is_brought));
            self.question = (is_new_object || is_newer).then_some(Question { now, is_new_object, is_shown });
        } else if !is_sent {
            self.saved = now;
        }
        if let Some((_, is_brought)) = &mut self.sent {
            *is_brought |= is_sent;
        }
        is_edited
    }

    /// The answer to a save that started from `seen`.
    fn done(&mut self, seen: Option<&str>, is_saved: bool) {
        // With a question the cluster has a later value already.
        if let Some((sent, _)) = self.sent.take()
            && is_saved
            && self.saved.as_deref() == seen
            && self.question.is_none()
        {
            self.saved = Some(sent);
        }
    }
}

pub struct Drawer {
    pub target: ObjectRef,
    dock: Entity<Dock>,
    cluster: Arc<Cluster>,
    object: Rc<Value>,
    /// By the key of the value. The text of the user stays when the object changes.
    fields: HashMap<String, Field>,
    saving: bool,
    uid: String,
    details: Rc<Vec<Detail>>,
    /// Open folds and secrets, by their place in the panel.
    open: HashSet<String>,
    /// Lists of related objects, in the order of the panel. The last one has the events.
    related: Vec<RelatedList>,
    /// Config maps and secrets that the panel shows values of. Secrets are here without their values.
    found: HashMap<ObjectRef, Value>,
    /// The requests for `found` that were sent.
    asked: HashSet<ObjectRef>,
    /// The secrets with the tokens of a service account. `None`: not asked yet.
    tokens: Option<Vec<String>>,
    /// Values of secrets that the user opened.
    revealed: HashMap<(ObjectRef, String), String>,
    /// The marked subjects of a role binding, by their place.
    marked: BTreeSet<usize>,
    source: Arc<Prometheus>,
    /// The id of the cluster in the settings.
    cluster_id: String,
    /// In the order of the panel. The containers of a pod have one feed for all.
    charts: Vec<Entity<Charts>>,
    usages: Usages,
    usages_asked: Option<Instant>,
    _usages: Task<()>,
    /// The question that waits for its answer.
    _rights: Option<Task<()>>,
    /// The cluster that got the last question.
    rights_from: Option<Arc<Cluster>>,
    note: Option<SharedString>,
    scroll: ScrollHandle,
    _watch: Task<()>,
    _forwards: Subscription,
    _store: Subscription,
}

struct RelatedList {
    query: Related,
    kind: Arc<Kind>,
    rows: HashMap<Arc<str>, Arc<Row>>,
    errors: Errors,
    _watch: Task<()>,
}

impl EventEmitter<ListEvent> for Drawer {}

impl Drawer {
    /// `resource` is the API of the target.
    pub fn new(
        dock: Entity<Dock>,
        (cluster, source): (Arc<Cluster>, Arc<Prometheus>),
        target: ObjectRef,
        resource: ApiResource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let cluster_id = dock.read(cx).link.as_ref().map(|l| l.entry.id.clone()).unwrap_or_default();
        let mut object = watch::object(cluster.client.clone(), resource, target.namespace.as_deref().map(Into::into), target.name.to_string());
        let _watch = cx.spawn_in(window, async move |this, cx| {
            while let Some(update) = object.updates.next().await {
                if this.update_in(cx, |this, window, cx| this.show(update, window, cx)).is_err() {
                    return;
                }
            }
        });
        // The buttons of the ports show which ones are forwarded.
        let _forwards = cx.observe(&dock, |this, _, cx| {
            // A new cluster does not know the answers.
            if !this.has_asked(cx) {
                this.ask_rights(cx);
            }
            cx.notify();
        });
        // The user can choose another range.
        let _store = cx.observe(&store(cx), |this, _, cx| this.follow_metrics(cx));
        Self {
            target,
            dock,
            cluster,
            object: Rc::default(),
            fields: HashMap::new(),
            saving: false,
            uid: String::new(),
            details: Rc::default(),
            open: HashSet::new(),
            related: Vec::new(),
            found: HashMap::new(),
            asked: HashSet::new(),
            tokens: None,
            revealed: HashMap::new(),
            marked: BTreeSet::new(),
            source,
            cluster_id,
            charts: Vec::new(),
            usages: Usages::new(),
            usages_asked: None,
            _usages: Task::ready(()),
            _rights: None,
            rights_from: None,
            note: Some("Loading ...".into()),
            scroll: ScrollHandle::new(),
            _watch,
            _forwards,
            _store,
        }
    }

    /// Whether the cluster of now got the question about the rights.
    fn has_asked(&self, cx: &App) -> bool {
        let now = self.dock.read(cx).link.as_ref().map(|link| &link.cluster);
        now.zip(self.rights_from.as_ref()).is_some_and(|(now, asked)| Arc::ptr_eq(now, asked))
    }

    /// The buttons at the top need to know what the user may do.
    fn ask_rights(&mut self, cx: &mut Context<Self>) {
        // An object that changes often must not start its question again and again.
        if self._rights.is_some() || self.uid.is_empty() {
            return;
        }
        let Some(cluster) = self.dock.read(cx).link.as_ref().map(|link| link.cluster.clone()) else { return };
        self.rights_from = Some(cluster.clone());
        let (object, uid) = ((*self.object).clone(), self.uid.clone());
        let work = ask(async move { Ok(cluster.ask_rights(&object).await) });
        self._rights = Some(cx.spawn(async move |this, cx| {
            let is_new = work.await.unwrap_or_default();
            // The panel can be closed before the answer comes.
            _ = this.update(cx, |this, cx| {
                this._rights = None;
                if is_new {
                    cx.notify();
                }
                // The panel can have another object or another cluster now.
                if this.uid != uid || (this.dock.read(cx).link.is_some() && !this.has_asked(cx)) {
                    this.ask_rights(cx);
                }
            });
        }));
    }

    fn show(&mut self, update: Result<Option<Value>, String>, window: &mut Window, cx: &mut Context<Self>) {
        match update {
            Ok(Some(object)) => {
                let uid = object.str("/metadata/uid").to_owned();
                let old = self.object.str("/metadata/uid");
                let is_new_object = !old.is_empty() && old != uid;
                self.uid = uid;
                // The places belong to the old list.
                if is_new_object || self.object.at("/subjects") != object.at("/subjects") {
                    self.marked.clear();
                }
                self.object = Rc::new(object);
                self.note = None;
                self.fill_fields(window, cx);
                if is_new_object {
                    // The user did not ask to see the secrets of this object. A text with a question stays open.
                    let fields = &self.fields;
                    self.open.retain(|id| id.strip_prefix("secret-value/").is_none_or(|key| fields.get(key).is_some_and(|f| f.value.question.is_some())));
                }
                self.follow_related(cx);
                self.follow_metrics(cx);
                self.find_sources(cx);
                self.ask_rights(cx);
            }
            // The last known state stays on the screen.
            Ok(None) => {
                self.uid.clear();
                // A text on its way is lost with the object. So it stays a change of the user.
                self.fields.values_mut().for_each(|field| field.value.sent = None);
                self.note = Some(format!("{} {} does not exist now.", self.target.kind, self.target.name).into());
            }
            Err(error) => self.note = Some(error.into()),
        }
        cx.notify();
    }

    /// Makes a field for each value, and shows a value that changed in the cluster when the user has not touched it.
    /// A text of the user stays, also when its key is gone or when another object has the name now.
    fn fill_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut details = details::of(&self.object);
        let mut old = std::mem::take(&mut self.fields);
        for (key, value, can_edit) in details.iter().filter_map(value_of) {
            let field = match old.remove(key) {
                Some(mut field) => {
                    let text = field.state.read(cx).value();
                    if !field.value.update(&self.uid, Some(value.clone()), &text) {
                        if !can_edit {
                            continue;
                        }
                        if *text != *value {
                            field.state.update(cx, |state, cx| state.set_value(value, window, cx));
                        }
                    }
                    field
                }
                None if can_edit => {
                    let state = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 20).default_value(value.clone()));
                    // The button for saving is active only after a change.
                    cx.observe(&state, |_, _, cx| cx.notify()).detach();
                    Field { state, value: Seen { uid: self.uid.clone(), saved: Some(value), sent: None, question: None } }
                }
                None => continue,
            };
            self.fields.insert(key.to_owned(), field);
        }
        let mut gone: Vec<_> = old.into_iter().filter_map(|(key, mut field)| field.value.update(&self.uid, None, &field.state.read(cx).value()).then_some((key, field))).collect();
        gone.sort_by(|a, b| a.0.cmp(&b.0));
        if !gone.is_empty() && !details.iter().any(|d| value_of(d).is_some()) {
            details.push(Detail::Title("Data".into()));
        }
        for (key, field) in gone {
            let (name, nothing) = (key.clone(), String::new());
            details.push(if &*self.target.kind == "Secret" { Detail::SecretValue { key: name, base64: nothing } } else { Detail::ConfigValue { key: name, value: nothing } });
            self.fields.insert(key, field);
        }
        self.details = Rc::new(details);
    }

    /// Gets the objects that the panel shows values of.
    /// shortcut: each one is read once, watch them if users need their changes in an open panel.
    fn find_sources(&mut self, cx: &mut Context<Self>) {
        let mut wanted = Vec::new();
        for detail in self.details.iter() {
            match detail {
                Detail::Item(_, parts) => wanted.extend(parts.iter().filter_map(|p| match p {
                    // One value of a secret is read when the user asks for it.
                    Part::Value(s) if s.key.is_none() || &*s.object.kind == "ConfigMap" => Some(s.object.clone()),
                    _ => None,
                })),
                Detail::Mounted(secret) => wanted.push(secret.clone()),
                Detail::DnsName(_) => wanted.push(details::dns_config()),
                Detail::Tokens(account) if self.tokens.is_none() => {
                    self.tokens = Some(Vec::new());
                    let (Some(api), Some(namespace)) = (self.cluster.api("v1", "Secret").cloned(), self.target.namespace.clone()) else { continue };
                    let (client, account) = (self.cluster.client.clone(), account.clone());
                    let work = ask(async move { token_secrets(&client, &api, &namespace, &account).await });
                    cx.spawn(async move |this, cx| {
                        // A user who may not list secrets sees no tokens.
                        let names = work.await.unwrap_or_default();
                        // The panel can be closed before the answer comes.
                        _ = this.update(cx, |this, cx| {
                            this.tokens = Some(names);
                            cx.notify();
                        });
                    })
                    .detach();
                }
                _ => {}
            }
        }
        wanted.retain(|object| self.asked.insert(object.clone()));
        for object in wanted {
            let Some(target) = self.source(&object) else { continue };
            let work = ask(async move { target.get_without_secrets().await });
            cx.spawn(async move |this, cx| {
                // Without the object the panel shows its name.
                let Ok(value) = work.await else { return };
                _ = this.update(cx, |this, cx| {
                    this.found.insert(object, value);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn source(&self, object: &ObjectRef) -> Option<Target> {
        let api = self.cluster.api(&object.api_version, &object.kind)?.clone();
        Some(Target { client: self.cluster.client.clone(), api, namespace: object.namespace.as_deref().map(Into::into), name: object.name.to_string(), uid: None })
    }

    /// Shows or hides one value of a secret.
    fn reveal(&mut self, secret: ObjectRef, key: String, window: &mut Window, cx: &mut Context<Self>) {
        let place = (secret, key);
        cx.notify();
        if self.revealed.remove(&place).is_some() {
            return;
        }
        let Some(target) = self.source(&place.0) else { return };
        let work = ask(async move { target.get().await });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            // The panel can be closed before the answer comes.
            _ = this.update_in(cx, |this, window, cx| {
                let value = result.map_err(|e| e.to_string()).and_then(|object| {
                    let base64 = object.at("/data").get(&place.1).and_then(Value::as_str).ok_or_else(|| format!("The secret {} has no value {}.", place.0.name, place.1))?;
                    Ok(details::decode(base64).unwrap_or_else(|| base64.to_owned()))
                });
                match value {
                    Ok(value) => _ = this.revealed.insert(place, value),
                    Err(error) => window.push_notification(Notification::error(error), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn is_changed(&self, cx: &App) -> bool {
        !self.changed_fields(cx).is_empty()
    }

    /// The key, the value that the user started from and the new one.
    fn changed_fields(&self, cx: &App) -> Vec<(String, Option<String>, String)> {
        let changed = |(key, field): (&String, &Field)| {
            let text = field.state.read(cx).value().to_string();
            (Some(&text) != field.value.saved.as_ref()).then(|| (key.clone(), field.value.saved.clone(), text))
        };
        self.fields.iter().filter_map(changed).collect()
    }

    fn save_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (values, Some(target)) = (self.changed_fields(cx), self.dock.read(cx).target(&self.object)) else { return };
        if values.is_empty() || self.saving {
            return;
        }
        // The field of a secret can be hidden, and its question too.
        let open: Vec<_> = values.iter().map(|(key, ..)| key.as_str()).filter(|key| self.fields.get(*key).is_some_and(|f| f.value.question.is_some())).collect();
        if !open.is_empty() {
            let text = format!("Nothing was saved. First choose between your text and the cluster for: {}", open.join(", "));
            return window.push_notification(Notification::warning(text), cx);
        }
        self.saving = true;
        cx.notify();
        for (key, _, text) in &values {
            if let Some(field) = self.fields.get_mut(key) {
                field.value.sent = Some((text.clone(), false));
            }
        }
        let (sent, uid) = (values.clone(), self.uid.clone());
        let work = run(async move { target.set_data(&sent).await });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            // The panel can be closed before the answer comes.
            _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                for (key, seen, _) in &values {
                    if let Some(field) = this.fields.get_mut(key) {
                        field.value.done(seen.as_deref(), result.is_ok());
                    }
                }
                let note = match result {
                    Ok(()) if this.uid == uid => Notification::success(format!("{} successfully updated.", this.target.kind)),
                    Ok(()) => Notification::warning(format!("Your text was saved, but somebody deleted this {} after that. Your text is not in the cluster now.", this.target.kind)),
                    Err(error) => Notification::error(error.to_string()),
                };
                window.push_notification(note, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Ends the choice between the text of the user and what the cluster has.
    fn choose(&mut self, key: &str, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if !keep {
            // The new field has the value of the cluster. One that the user has not seen stays hidden.
            if self.fields.remove(key).and_then(|f| f.value.question).is_some_and(|q| !q.is_shown) {
                self.open.remove(&format!("secret-value/{key}"));
            }
            return self.fill_fields(window, cx);
        }
        if let Some(field) = self.fields.get_mut(key)
            && let Some(question) = field.value.question.take()
        {
            field.value.saved = question.now;
        }
    }

    fn render_field(&self, key: &str, field: &Field, cx: &mut Context<Self>) -> AnyElement {
        let choice = field.value.question.as_ref().map(|question| {
            let button = |keep: bool, label: &'static str| {
                let name = key.to_owned();
                Button::new(SharedString::from(format!("value-{keep}/{key}"))).outline().compact().label(label).on_click(cx.listener(move |this, _, window, cx| this.choose(&name, keep, window, cx)))
            };
            let text = match (question.is_new_object, &question.now) {
                (true, Some(_)) => "This object was deleted while you edited it, and a new one has its name. The new one has:",
                (true, None) => "This object was deleted while you edited it, and a new one has its name. The new one does not have this key.",
                (false, Some(_)) => "This value changed in the cluster while you edited it. The cluster has now:",
                (false, None) => "This key was removed from the cluster while you edited its value.",
            };
            let now = question.now.as_ref().map(|now| {
                let id = format!("now/{key}");
                if &*self.target.kind != "Secret" {
                    return text_block(id, now, cx);
                }
                let (icon, tip) = if question.is_shown { ("visibility_off", "Hide") } else { ("visibility", "Show") };
                let name = key.to_owned();
                let toggle = cx.listener(move |this, _, _, cx| {
                    if let Some(question) = this.fields.get_mut(&name).and_then(|f| f.value.question.as_mut()) {
                        question.is_shown = !question.is_shown;
                        cx.notify();
                    }
                });
                let text = if question.is_shown { text_block(id, now, cx) } else { text_block(id, &"•".repeat(12), cx) };
                let button = ui::icon_button(SharedString::from(format!("secret-now/{key}")), icon, tip, ui::ICON_SMALL, cx).on_click(toggle).test_support();
                div().flex().items_start().gap(px(8.)).child(div().flex_1().min_w_0().child(text)).child(button)
            });
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .pt(px(8.))
                .child(div().text_color(pal(cx).color_warning).child(text))
                .children(now)
                .child(div().flex().gap(px(8.)).child(button(true, "Keep my text")).child(button(false, if question.now.is_some() { "Use the value of the cluster" } else { "Discard my text" })))
        });
        div().child(field_input(&field.state)).children(choice).into_any_element()
    }

    /// Starts a watcher for each new list. A change of the object keeps the lists that stay the same.
    fn follow_related(&mut self, cx: &mut Context<Self>) {
        let mut wanted: Vec<_> = self.details.iter().filter_map(|d| if let Detail::Related(r) = d { Some(r.clone()) } else { None }).collect();
        if &*self.target.kind != "Event" {
            wanted.push(self.events());
        }
        let mut old = std::mem::take(&mut self.related);
        for query in wanted {
            if let Some(ix) = old.iter().position(|r| r.query == query) {
                self.related.push(old.swap_remove(ix));
                continue;
            }
            // The cluster does not have this kind, or the user may not list it.
            let Some(kind) = self.cluster.kind(query.group, query.kind).cloned() else { continue };
            let Some(place) = self.cluster.query(&kind, query.namespace.as_slice()) else { continue };
            let list = Query { labels: query.labels.clone(), fields: query.fields.clone(), ..place };
            let mut updates = self.cluster.list(kind.clone(), list);
            let id = query.clone();
            let _watch = cx.spawn(async move |this, cx| {
                loop {
                    let update = updates.next().await;
                    let shown = this.update(cx, |this: &mut Self, cx| {
                        if let Some(list) = this.related.iter_mut().find(|r| r.query == id) {
                            list.apply(update);
                            list.fill(&this.usages);
                            cx.notify();
                        }
                    });
                    if shown.is_err() {
                        return;
                    }
                }
            });
            self.related.push(RelatedList { query, kind, rows: HashMap::new(), errors: Errors::default(), _watch });
        }
    }

    /// Makes the charts of the object. A change of the object keeps the charts that stay the same.
    fn follow_metrics(&mut self, cx: &mut Context<Self>) {
        let hidden = store(cx).read(cx).settings(&self.cluster_id).preferences.hidden_metrics;
        let wanted: Vec<_> = self.details.iter().filter_map(|d| if let Detail::Metrics(m) = d { Some(m.clone()) } else { None }).collect();
        let mut old = std::mem::take(&mut self.charts);
        for metrics in wanted.into_iter().filter(|m| !hidden.iter().any(|h| h == m.kind)) {
            if let Some(ix) = old.iter().position(|c| c.read(cx).metrics == metrics) {
                self.charts.push(old.swap_remove(ix));
                continue;
            }
            let names = metrics.queries();
            let feeds = self.charts.iter().chain(&old).map(|c| c.read(cx).feed.clone());
            let feed = feeds.into_iter().find(|f| f.read(cx).is_for(&metrics.scope, &names));
            let feed = feed.unwrap_or_else(|| cx.new(|_| Feed::new(self.source.clone(), metrics.scope.clone(), names)));
            let id = self.cluster_id.clone();
            self.charts.push(cx.new(|cx| Charts::new(id, metrics, feed, cx)));
        }
        cx.notify();
    }

    /// Runs each second while the panel is on the screen. Only this function asks for metrics, so a hidden panel asks nothing.
    pub fn tick(&mut self, cx: &mut Context<Self>) {
        let range = metrics::range(&self.cluster_id, cx);
        for chart in &self.charts {
            let feed = chart.read(cx).feed.clone();
            feed.update(cx, |feed, cx| feed.tick(range, cx));
        }
        let pods = self.related.iter().find(|r| r.query.kind == "Pod").and_then(|r| self.cluster.query(&r.kind, r.query.namespace.as_slice()));
        if let Some(query) = pods.filter(|_| self.usages_asked.is_none_or(|t| t.elapsed() > USAGE_TIME)) {
            self.usages_asked = Some(Instant::now());
            let client = self.cluster.client.clone();
            let work = ask(async move { usage::pods(&client, &query.namespaces, &query.fallback).await });
            self._usages = cx.spawn(async move |this, cx| {
                // Without metrics-server the cells say that there is no number.
                let usages = work.await.unwrap_or_default();
                // The panel can be closed before the answer comes.
                _ = this.update(cx, |this, cx| {
                    this.usages = usages;
                    this.related.iter_mut().for_each(|list| list.fill(&this.usages));
                    cx.notify();
                });
            });
        }
        cx.notify();
    }

    fn events(&self) -> Related {
        let fields = if &*self.target.kind == "Node" {
            // The kubelet puts the name of a node where the uid should be.
            format!("involvedObject.kind=Node,involvedObject.name={}", self.target.name)
        } else {
            format!("involvedObject.uid={}", self.object.str("/metadata/uid"))
        };
        Related {
            title: "Events".into(),
            kind: "Event",
            namespace: self.target.namespace.as_deref().map(Into::into),
            fields,
            columns: &["reason", "message", "source", "count", "last-seen"],
            ..Default::default()
        }
    }

    fn toggle(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.open.remove(id) {
            self.open.insert(id.to_owned());
        }
        cx.notify();
    }

    fn render_details(&self, list: &[Detail], path: &str, now: i64, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let last_value = list.iter().rposition(|d| value_of(d).is_some_and(|(key, ..)| self.fields.contains_key(key)));
        let mut out = Vec::new();
        for (ix, detail) in list.iter().enumerate() {
            out.push(self.render_detail(detail, format!("{path}/{ix}"), now, cx));
            if last_value == Some(ix) {
                let is_read_only = self.dock.read(cx).is_read_only(&self.object);
                let changed = !is_read_only && !self.saving && !self.uid.is_empty() && !self.changed_fields(cx).is_empty();
                let save = Button::new("save-values").primary().label("Save").disabled(!changed).on_click(cx.listener(|this, _, window, cx| this.save_fields(window, cx)));
                out.push(div().flex().items_center().gap(px(8.)).py(px(8.)).child(save).when(is_read_only, |el| el.child(read_only(cx))).into_any_element());
            }
        }
        out
    }

    fn render_detail(&self, detail: &Detail, id: String, now: i64, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        match detail {
            Detail::Item(name, parts) => {
                let value = self.render_parts(parts, &id, now, cx);
                item(name.to_string(), value, cx).into_any_element()
            }
            Detail::Title(title) => title_bar(title.to_string(), cx).into_any_element(),
            Detail::Subtitle(title, state) => div()
                .flex()
                .items_center()
                .gap(px(8.))
                .pt(px(16.))
                .pb(px(8.))
                .font_weight(FontWeight::BOLD)
                .text_color(p.text_color_accent)
                .children(state.as_ref().map(|b| brick(b, cx)))
                .child(title.clone())
                .into_any_element(),
            Detail::Table { head, rows } => {
                let cells = |cells: Vec<AnyElement>| {
                    div().flex().children(cells.into_iter().map(|c| div().flex_1().min_w_0().p(px(8.)).child(c)))
                };
                let titles = head.iter().map(|t| SharedString::from(t.to_string()).into_any_element()).collect();
                let mut table = div().flex().flex_col().child(cells(titles).text_color(p.table_header_color).border_b_1().border_color(p.border_faint_color));
                for (r, row) in rows.iter().enumerate() {
                    let row = row.iter().enumerate().map(|(c, parts)| self.render_parts(parts, &format!("{id}/{r}/{c}"), now, cx)).collect();
                    table = table.child(cells(row));
                }
                table.into_any_element()
            }
            Detail::Code(name, text, _) | Detail::ConfigValue { key: name, value: text } => {
                let field = if matches!(detail, Detail::ConfigValue { .. }) { self.fields.get(name) } else { None };
                let body = if let Some(field) = field { self.render_field(name, field, cx) } else { text_block(id, text, cx).into_any_element() };
                div().py(px(8.)).child(div().pb(px(4.)).child(name.clone())).child(body).into_any_element()
            }
            Detail::SecretValue { key, base64 } => {
                // The place in the list changes when certificates come or go. Then another key would be open.
                let id = format!("secret-value/{key}");
                let shown = self.open.contains(&id);
                let decoded = if shown { details::decode(base64) } else { None };
                let text = if shown { decoded.unwrap_or_else(|| base64.clone()) } else { "•".repeat(12) };
                let field = self.fields.get(key).filter(|_| shown);
                let body = if let Some(field) = field { self.render_field(key, field, cx) } else { text_block(format!("{id}/text"), &text, cx).into_any_element() };
                let (icon, tip) = if shown { ("visibility_off", "Hide") } else { ("visibility", "Show") };
                div()
                    .py(px(8.))
                    .child(div().pb(px(4.)).child(key.clone()))
                    .child(
                        div().flex().items_start().gap(px(8.)).child(div().flex_1().min_w_0().child(body)).child(
                            ui::icon_button(SharedString::from(id.clone()), icon, tip, ui::ICON_SMALL, cx)
                                .on_click(cx.listener(move |this, _, _, cx| this.toggle(&id, cx)))
                                .test_support(),
                        ),
                    )
                    .into_any_element()
            }
            Detail::Tokens(_) => {
                let secrets = self.tokens.iter().flatten().map(|name| details::link("v1", "Secret", self.target.namespace.as_deref(), name));
                let parts: Vec<_> = secrets.flat_map(|link| [link, Part::LineBreak]).collect();
                if parts.is_empty() { Empty.into_any_element() } else { item("Tokens", self.render_parts(&parts, &id, now, cx), cx).into_any_element() }
            }
            Detail::Mounted(secret) => {
                let unknown = || "<unknown>".into_any_element();
                let found = self.found.get(secret);
                let text = |value: &str| if value.is_empty() { unknown() } else { value.to_owned().into_any_element() };
                let name = self.render_parts(&[Part::Link(secret.name.to_string(), secret.clone())], &id, now, cx);
                let value = found.map_or_else(unknown, |_| self.render_secret(secret, "token", None, &id, cx));
                let created = text(&found.and_then(|s| s.time("/metadata/creationTimestamp")).map(format::local_time).unwrap_or_default());
                let kind = text(found.map(|s| s.str("/type")).unwrap_or_default());
                let lines = [("Name", name), ("Value", value), ("Created at", created), ("Type", kind)];
                div().pb(px(16.)).children(lines.map(|(title, value)| item(title, value, cx))).into_any_element()
            }
            Detail::DnsName(name) => {
                let (name, is_known) = details::dns_name(name, self.found.get(&details::dns_config()));
                let text = ui::selectable(id.clone(), name.clone()).min_w_0().when(!is_known, |el| {
                    let tip = "Rens cannot read the domain of this cluster. This is the default domain.";
                    el.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx))
                });
                item("DNS Name", div().flex().items_center().gap(px(8.)).child(text).child(ui::CopyButton(format!("{id}/copy").into(), name)), cx).into_any_element()
            }
            Detail::Subjects(rows) => self.render_subjects(rows, &id, now, cx),
            Detail::Related(query) => self.render_related(query, now, cx),
            Detail::Metrics(metrics) => self.charts.iter().find(|c| c.read(cx).metrics == *metrics).cloned().map_or_else(|| Empty.into_any_element(), IntoElement::into_any_element),
            Detail::ManagedFields(entries) => {
                let rows = entries.iter().map(|entry| {
                    // The place in the list changes when a program comes or goes. Then another entry would be open.
                    let id = format!("managed-fields/{}", entry.key);
                    let (shown, key) = (self.open.contains(&id), id.clone());
                    managed_fields(id, entry, shown, now, cx.listener(move |this, _, _, cx| this.toggle(&key, cx)), cx)
                });
                item("Managed Fields", div().flex().flex_col().gap(px(4.)).children(rows), cx).into_any_element()
            }
            Detail::Fold(title, inner) => {
                let shown = self.open.contains(&id);
                let key = id.clone();
                let toggle = cx.listener(move |this, _, _, cx| this.toggle(&key, cx));
                div()
                    .py(px(4.))
                    .child(div().flex().child(div().flex_1().min_w_0().child(title.clone())).child(show_or_hide(id.clone(), title, shown, toggle, cx)))
                    .when(shown, |el| el.children(self.render_details(inner, &id, now, cx)))
                    .into_any_element()
            }
        }
    }

    /// The value of a secret, or `label` while the user has not opened it.
    fn render_secret(&self, secret: &ObjectRef, key: &str, label: Option<AnyElement>, id: &str, cx: &mut Context<Self>) -> AnyElement {
        let shown = self.revealed.get(&(secret.clone(), key.to_owned()));
        let (icon, tip) = if shown.is_some() { ("visibility_off", "Hide") } else { ("visibility", "Show") };
        let (target, name) = (secret.clone(), key.to_owned());
        let button = ui::icon_button(SharedString::from(format!("{id}/{key}/show")), icon, tip, ui::ICON_SMALL, cx)
            .on_click(cx.listener(move |this, _, window, cx| this.reveal(target.clone(), name.clone(), window, cx)))
            .test_support();
        let text = shown.map_or_else(|| label.unwrap_or_else(|| "•".repeat(12).into_any_element()), |value| ui::selectable(SharedString::from(format!("{id}/{key}/text")), value.clone()).into_any_element());
        div().max_w_full().flex().items_center().gap(px(8.)).child(div().min_w_0().child(text)).child(button).into_any_element()
    }

    fn render_value(&self, source: &details::Source, id: SharedString, cx: &mut Context<Self>) -> AnyElement {
        let is_secret = &*source.object.kind == "Secret";
        let values = self.found.get(&source.object).map(|o| o.at("/data"));
        let target = source.object.clone();
        let link = link(id.clone(), source.label.clone(), pal(cx).primary).on_click(cx.listener(move |_, _, _, cx| cx.emit(ListEvent::Follow(target.clone())))).test_support().into_any_element();
        let Some(key) = &source.key else {
            // All values, each on a line of its own.
            let lines: Vec<_> = values.into_iter().flat_map(|v| v.pairs("")).map(|(key, value)| {
                let value = if is_secret { self.render_secret(&source.object, key, None, &id, cx) } else { ui::selectable(SharedString::from(format!("{id}/{key}")), value.str("").to_owned()).into_any_element() };
                div().flex().gap(px(8.)).child(format!("{}{key} : ", source.prefix)).child(div().min_w_0().child(value)).into_any_element()
            }).collect();
            return if lines.is_empty() { link } else { div().w_full().flex().flex_col().gap(px(4.)).children(lines).into_any_element() };
        };
        if is_secret {
            return self.render_secret(&source.object, key, Some(link), &id, cx);
        }
        match values.and_then(|v| v.get(key)).and_then(Value::as_str) {
            Some(value) => ui::selectable(id, value.to_owned()).max_w_full().into_any_element(),
            None => link,
        }
    }

    fn render_parts(&self, parts: &[Part], id: &str, now: i64, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let one = |(ix, part): (usize, &Part)| {
            let key = SharedString::from(format!("{id}#{ix}"));
            match part {
                Part::Text(text) => ui::selectable(key, text.clone()).max_w_full().into_any_element(),
                Part::Status(text, t) => ui::selectable(key, text.clone()).max_w_full().text_color(tone(*t, cx)).into_any_element(),
                Part::Bool(value) => {
                    let color = if *value { p.color_success } else { p.color_error };
                    div().text_color(color).child(if *value { "True" } else { "False" }).into_any_element()
                }
                Part::Badge(text, t, tip) => badge(key, text, *t, tip, cx).into_any_element(),
                Part::Annotation(text) => {
                    // The place in the list changes when annotations come or go. Then another one would be open.
                    let id = format!("{id}/{}", text.split_once('=').map_or(&**text, |(key, _)| key));
                    let shown = self.open.contains(&id);
                    annotation(id.clone().into(), text, shown, cx.listener(move |this, _, _, cx| this.toggle(&id, cx)), cx).into_any_element()
                }
                Part::Link(text, target) => {
                    let target = target.clone();
                    link(key, text.clone(), p.primary)
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(ListEvent::Follow(target.clone()))))
                        .test_support()
                        .into_any_element()
                }
                Part::Url(url) => {
                    let target = url.clone();
                    link(key, url.clone(), p.primary).on_click(move |_, _, cx| cx.open_url(&target)).into_any_element()
                }
                Part::Time(at) => ui::selectable(key, format!("{} ago ({})", format::age(now - at), format::local_time(*at))).max_w_full().into_any_element(),
                Part::Expiry(at) => {
                    let left = at - now;
                    let color = if left <= 0 { p.color_error } else if left <= 30 * 86400 { p.color_warning } else { p.text_color_primary };
                    let text = if left <= 0 { format!("{} ago", format::age(-left)) } else { format!("in {}", format::age(left)) };
                    // The last hours of the year 9999 have no local time.
                    let time = Some(format::local_time(*at)).filter(|t| !t.is_empty()).map(|t| format!(" ({t})")).unwrap_or_default();
                    ui::selectable(key, format!("{text}{time}")).max_w_full().text_color(color).into_any_element()
                }
                Part::Value(source) => self.render_value(source, key, cx),
                Part::Port(port) => self.render_port(port, key, cx),
                Part::LineBreak => div().w_full().into_any_element(),
            }
        };
        let children: Vec<_> = parts.iter().enumerate().map(one).collect();
        if children.is_empty() {
            return div().child("—").into_any_element();
        }
        div().flex().flex_wrap().gap_x(px(8.)).gap_y(px(4.)).children(children).into_any_element()
    }

    /// A click on the port opens it in the browser. The button makes or ends its forward.
    fn render_port(&self, port: &Port, id: SharedString, cx: &mut Context<Self>) -> AnyElement {
        let new = forwards::of_port(port);
        let key = forwards::key(&new);
        let known = self.dock.read(cx).forward(&key, cx);
        let title = match &known {
            Some((_, true)) => "Stop/Remove",
            Some((_, false)) => "Remove",
            None => "Forward...",
        };
        let (open, dock, primary) = (known.clone(), self.dock.clone(), pal(cx).primary);
        let (own, other) = (new.clone(), dock.clone());
        let button = Button::new(SharedString::from(format!("{id}-forward"))).primary().xsmall().label(title).on_click(move |_, window, cx| {
            other.update(cx, |dock, cx| match &known {
                Some(_) => dock.remove_forward(&key, cx),
                None => dock.forward_dialog(own.clone(), window, cx),
            });
        });
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                link(id, port.label.clone(), primary)
                    .on_click(move |_, window, cx| {
                        dock.update(cx, |dock, cx| match &open {
                            Some((forward, true)) => dock.open_forward(&forwards::key(forward), cx),
                            Some((forward, false)) => dock.start_forward(forward.clone(), true, window, cx),
                            None => dock.start_forward(new.clone(), true, window, cx),
                        });
                    })
                    .test_support(),
            )
            .child(button)
            .into_any_element()
    }

    /// The actions of the object as icons in the head of the panel.
    fn render_actions(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.object.is_null() {
            return Vec::new();
        }
        let this = cx.entity().downgrade();
        let act = |action: menu::Action| {
            let this = this.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                // The panel can be closed while a menu is open.
                _ = this.update(cx, |this, cx| {
                    this.dock.update(cx, |dock, cx| dock.act(&this.object, action.clone(), window, cx));
                    // The panel stays when it has text of the user.
                    if !this.is_changed(cx) {
                        cx.emit(ListEvent::Close);
                    }
                });
            }
        };
        let mut out = Vec::new();
        for item in self.dock.read(cx).items(&self.object) {
            let id = SharedString::from(format!("act-{}", item.title));
            if item.containers.len() < 2 {
                out.push(action(id, item.icon, item.title).on_click(act(item.action)).test_support().into_any_element());
                continue;
            }
            let lines: Vec<_> = item.containers.into_iter().map(|(title, state, action)| (title, state, std::rc::Rc::new(act(action)))).collect();
            let button = Button::new(id).ghost().compact().accessibility_label(item.title).tooltip(item.title).child(div().text_color(pal(cx).drawer_title_text).child(ui::glyph(item.icon, ui::ICON)));
            let menu = button.dropdown_menu(move |mut menu, _, _| {
                for (title, state, act) in &lines {
                    let act = act.clone();
                    menu = menu.item(container_item(title.clone(), state.clone()).on_click(move |event, window, cx| act(event, window, cx)));
                }
                menu
            });
            out.push(menu.into_any_element());
        }
        out
    }

    fn render_subjects(&self, rows: &[[Vec<Part>; 3]], id: &str, now: i64, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let line = |mark: AnyElement, cells: Vec<AnyElement>| {
            div().flex().items_center().child(div().flex_none().w(px(36.)).px(px(8.)).child(mark)).children(cells.into_iter().map(|c| div().flex_1().min_w_0().p(px(8.)).child(c)))
        };
        let head = line(Empty.into_any_element(), ["Type", "Name", "Namespace"].map(IntoElement::into_any_element).into());
        let mut table = div().child(head.text_color(p.table_header_color).border_b_1().border_color(p.border_faint_color));
        for (ix, row) in rows.iter().enumerate() {
            let is_marked = self.marked.contains(&ix);
            let cells = row.iter().enumerate().map(|(c, parts)| self.render_parts(parts, &format!("{id}/{ix}/{c}"), now, cx)).collect();
            table = table.child(
                line(ui::checkbox(is_marked, p.text_color_primary).into_any_element(), cells)
                    .id(("subject", ix))
                    .cursor_pointer()
                    .role(Role::CheckBox)
                    .aria_label(SharedString::from(format!("Subject {}", ix + 1)))
                    .when(is_marked, |el| el.bg(p.table_bgc_selected))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.marked.remove(&ix) {
                            this.marked.insert(ix);
                        }
                        cx.notify();
                    }))
                    .test_support(),
            );
        }
        if self.dock.read(cx).is_read_only(&self.object) {
            return table.child(div().flex().justify_end().py(px(12.)).child(read_only(cx))).into_any_element();
        }
        let remove = (!self.marked.is_empty()).then(|| {
            round_button("remove-subjects", "remove", "Remove the selected bindings", p.color_error).on_click(cx.listener(|this, _, window, cx| this.remove_subjects(window, cx))).test_support()
        });
        let edit = round_button("edit-subjects", "add", "Edit the bindings", p.primary).on_click(cx.listener(|this, _, _, cx| cx.emit(ListEvent::EditBinding(this.object.clone())))).test_support();
        table.child(div().flex().justify_end().gap(px(8.)).py(px(12.)).children(remove).child(edit)).into_any_element()
    }

    fn remove_subjects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.dock.read(cx).target(&self.object) else { return };
        let left: Vec<_> = self.object.list("/subjects").iter().enumerate().filter(|(ix, _)| !self.marked.contains(ix)).map(|(_, s)| s.clone()).collect();
        let text = format!("Remove the selected bindings ({}) of {}?", self.marked.len(), target.name);
        let object = self.object.clone();
        self.dock.update(cx, |dock, cx| {
            dock.confirm(text, "Remove", window, cx, move |dock, window, cx| {
                let (target, object, left) = (target.clone(), (*object).clone(), left.clone());
                dock.change(async move { target.set_subjects(&object, &left).await }, window, cx);
            });
        });
    }

    /// What a pod uses of its node, as a bar.
    fn share_of_node(&self, column: &str, value: &Cell, cx: &App) -> Option<AnyElement> {
        let (id, name, path) = match column {
            "cpuUsage" => ("cpu", "CPU", "/status/capacity/cpu"),
            "memoryUsage" => ("memory", "Memory", "/status/capacity/memory"),
            _ => return None,
        };
        let (Cell::Number(used, text), true) = (value, &*self.target.kind == "Node") else { return None };
        let max = format::quantity(self.object.str(path)).filter(|max| *max > 0. && *used >= 0.)?;
        let meter = Meter { used: Some(*used), max, text: (&**text).into(), tip: format!("{name}: {:.0}%", (used * 100. / max).ceil()).into(), ..Meter::default() };
        Some(render_meter(id, &meter, cx))
    }

    fn render_related(&self, query: &Related, now: i64, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let Some(list) = self.related.iter().find(|r| r.query == *query) else { return Empty.into_any_element() };
        if list.rows.is_empty() && list.errors.text().is_none() && query.kind != "Event" {
            return Empty.into_any_element();
        }
        let columns: Vec<_> = query.columns.iter().filter_map(|id| list.kind.column(id)).collect();
        let mut rows: Vec<_> = list.rows.values().cloned().collect();
        if query.kind == "Event" {
            // The newest event is the first one.
            let seen = list.kind.column("last-seen");
            let cell = |r: &Row| seen.and_then(|ix| r.cells.get(ix)).cloned().unwrap_or_default();
            rows.sort_by(|a, b| cell(a).compare(&cell(b)).then_with(|| a.uid.cmp(&b.uid)));
        } else {
            // The pod that uses the most CPU is the first one.
            let cpu = |r: &Row| list.kind.column("cpuUsage").and_then(|ix| r.cells.get(ix)).cloned().unwrap_or_default();
            rows.sort_by(|a, b| rens_core::model::natural(&a.name, &b.name).then_with(|| a.uid.cmp(&b.uid)));
            rows.sort_by(|a, b| cpu(b).compare(&cpu(a)));
        }
        let hidden = rows.len().saturating_sub(RELATED_ROWS);
        let cell = |ix: usize| {
            let grow = list.kind.columns.get(ix).map_or(1., |c| c.grow.max(0.6));
            div().flex_basis(px(0.)).flex_grow(grow).min_w_0().overflow_hidden().p(px(8.))
        };
        let head = columns.iter().map(|ix| cell(*ix).child(div().truncate().child(SharedString::from(list.kind.columns.get(*ix).map_or(String::new(), |c| c.title.to_string())))));
        let head = div().flex().text_color(p.table_header_color).border_b_1().border_color(p.border_faint_color).children(head);
        let is_event = query.kind == "Event";
        let mut body = Vec::new();
        for (n, row) in rows.iter().take(RELATED_ROWS).enumerate() {
            let target = ObjectRef {
                api_version: list.kind.api.api_version.as_str().into(),
                kind: list.kind.api.kind.as_str().into(),
                namespace: row.namespace.clone(),
                name: row.name.clone(),
            };
            let hover = p.table_bgc_selected;
            let cells: Vec<_> = columns
                .iter()
                .filter_map(|ix| {
                    let value = row.cells.get(*ix)?;
                    // The text of an event is what the user came to read, so it is not cut.
                    let content = match value {
                        rens_core::model::Cell::Text(text) if is_event => div().child(SharedString::from(text.clone())).into_any_element(),
                        _ => match list.kind.columns.get(*ix).and_then(|c| self.share_of_node(&c.id, value, cx)) {
                            Some(bar) => bar,
                            None => render_cell(*ix, value, now, cx),
                        },
                    };
                    Some(cell(*ix).child(content))
                })
                .collect();
            body.push(
                div()
                    .id(SharedString::from(row.uid.to_string()))
                    .flex()
                    .cursor_pointer()
                    .when(n.is_multiple_of(2), |el| el.bg(p.table_bgc_stripe))
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(ListEvent::Follow(target.clone()))))
                    .children(cells),
            );
        }
        let note = match list.errors.text() {
            Some(error) => Some(div().text_color(p.color_error).child(error)),
            None if rows.is_empty() => Some(div().text_color(p.text_color_secondary).child("No items found")),
            None if hidden > 0 => Some(div().text_color(p.text_color_secondary).child(format!("{hidden} more are not shown"))),
            None => None,
        };
        div()
            .child(title_bar(query.title.to_string(), cx))
            .when(!rows.is_empty(), |el| el.child(head))
            .children(body)
            .children(note.map(|n| n.p(px(8.))))
            .into_any_element()
    }
}

impl RelatedList {
    /// Sets the CPU and the memory of pods.
    fn fill(&mut self, usages: &Usages) {
        if let (Some(cpu), Some(memory)) = (self.kind.column("cpuUsage"), self.kind.column("memoryUsage")) {
            self.rows.values_mut().for_each(|row| fill_pod(Arc::make_mut(row), cpu, memory, usages));
        }
    }

    fn apply(&mut self, update: Update) {
        self.errors.see(&update);
        let wanted = |row: &Arc<Row>| {
            let has = |list: &[Arc<str>], item: &Option<String>| item.as_ref().is_none_or(|i| list.iter().any(|x| **x == **i));
            // A column that the kind does not have matches nothing, or the list would show the whole cluster.
            let same = |(id, text): &(&str, String)| self.kind.column(id).and_then(|ix| row.cells.get(ix)).is_some_and(|c| c.plain() == *text);
            has(&row.owners, &self.query.owner) && has(&row.claims, &self.query.claim) && self.query.cell.as_ref().is_none_or(same)
        };
        let (rows, deleted) = match update {
            Update::Reset(scope, rows) => {
                self.rows.retain(|_, row| scope.is_some() && row.namespace != scope);
                (rows, Vec::new())
            }
            Update::Change(rows, deleted) => (rows, deleted),
            Update::Complete | Update::Polled | Update::Failed(..) => return,
        };
        let (keep, drop): (Vec<_>, Vec<_>) = rows.into_iter().partition(wanted);
        for uid in deleted.into_iter().chain(drop.into_iter().map(|r| r.uid.clone())) {
            self.rows.remove(&uid);
        }
        self.rows.extend(keep.into_iter().map(|r| (r.uid.clone(), r)));
    }
}

/// A line with a name and its value.
pub fn item(name: impl Into<SharedString>, value: impl IntoElement, cx: &App) -> Div {
    let p = pal(cx);
    div()
        .flex()
        .py(px(8.))
        .border_b_1()
        .border_color(p.border_faint_color)
        .child(div().w(relative(0.3)).flex_none().pr(px(8.)).text_color(p.drawer_item_name_color).child(name.into()))
        .child(div().flex_1().min_w_0().text_color(p.drawer_item_value_color).child(value))
}

/// The head of a part of the panel.
pub fn title_bar(title: impl Into<SharedString>, cx: &App) -> Div {
    let p = pal(cx);
    div().mx(px(-24.)).my(px(24.)).px(px(24.)).py(px(12.)).bg(p.drawer_subtitle_background).text_color(p.text_color_accent).child(title.into())
}

/// Why the buttons beside this text are off.
pub fn read_only(cx: &App) -> Div {
    div().text_color(pal(cx).text_color_secondary).child("Your role does not allow you to change this.")
}

/// An action as an icon in the head of the panel. The caller adds the click.
pub fn action(id: impl Into<ElementId>, icon: &'static str, title: impl Into<SharedString>) -> Stateful<Div> {
    let title = title.into();
    let label = title.clone();
    let tip = move |window: &mut Window, cx: &mut App| gpui_kit::component::tooltip::Tooltip::new(title.clone()).build(window, cx);
    div().id(id).cursor_pointer().role(Role::Button).aria_label(label).child(ui::glyph(icon, ui::ICON)).tooltip(tip)
}

/// The panel with its head: the title with a button that copies the name, the actions and the button that closes it. A note stays over the content.
pub fn frame<V: EventEmitter<ListEvent>>(title: String, actions: Vec<AnyElement>, note: Option<SharedString>, scroll: &ScrollHandle, content: Vec<AnyElement>, cx: &mut Context<V>) -> Div {
    let p = pal(cx);
    // The kind is in front of the name. A name can have a colon too, such as `system:node`.
    let name = title.split_once(": ").map_or(&*title, |(_, name)| name).to_owned();
    // With the title in it, the next object does not show that its name was copied.
    let copy = ui::CopyButton(format!("copy-name/{title}").into(), name);
    div()
        .size_full()
        .flex()
        .flex_col()
        .occlude()
        .bg(p.content_color)
        .shadow_lg()
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(12.))
                .min_h(px(54.))
                .px(px(20.))
                .py(px(8.))
                .bg(p.blue)
                .text_color(p.drawer_title_text)
                .child(div().flex_1().min_w_0().flex().items_center().gap(px(8.)).font_weight(FontWeight::BOLD).child(div().min_w_0().child(title)).child(copy))
                .children(actions)
                .child(ui::icon_button("close-drawer", "close", "Close", ui::ICON, cx).on_click(cx.listener(|_, _, _, cx| cx.emit(ListEvent::Close))).test_support()),
        )
        .children(note.map(|n| div().flex_none().px(px(24.)).pt(px(16.)).text_color(p.color_warning).child(n)))
        .child(div().id("drawer-content").flex_1().min_h_0().overflow_y_scroll().track_scroll(scroll).p(px(24.)).children(content))
}

pub fn link(id: SharedString, text: String, color: Hsla) -> Stateful<Div> {
    let text = SharedString::from(text);
    div().id(id).cursor_pointer().role(Role::Link).aria_label(text.clone()).text_color(color).hover(|s| s.underline()).child(text)
}

/// The key and the text of a value, and whether it can be edited here. A binary or a very long one cannot.
fn value_of(detail: &Detail) -> Option<(&str, String, bool)> {
    let (key, value, is_text) = match detail {
        Detail::ConfigValue { key, value } => (key, value.clone(), true),
        // The base64 of a binary is also what a save compares.
        Detail::SecretValue { key, base64 } => details::decode(base64).map_or_else(|| (key, base64.clone(), false), |text| (key, text, true)),
        _ => return None,
    };
    let can_edit = is_text && value.len() <= TEXT_LIMIT;
    Some((key, value, can_edit))
}

/// A label or another short text on a colour. Its menu copies it.
fn badge(id: SharedString, text: &str, color: Tone, tip: &str, cx: &App) -> impl IntoElement {
    let tip = SharedString::from(tip.to_owned());
    let el = ui::selectable(id, text.to_owned())
        .map(|el| if color == Tone::Plain { el.bg(pal(cx).color_vague) } else { el.bg(tone(color, cx)).text_color(white()) })
        .when(!tip.is_empty(), |el| el.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)));
    chip(el, text)
}

/// The shape and the menu of a badge. `text` is what the menu copies.
fn chip(el: Stateful<Div>, text: &str) -> impl IntoElement {
    let copied = text.to_owned();
    el.max_w_full().px(px(6.)).py(px(3.)).rounded(px(3.)).test_support().context_menu(move |menu, _, _| {
        copies(&copied).into_iter().fold(menu, |menu, (title, text)| {
            menu.item(PopupMenuItem::new(title).on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))))
        })
    })
}

/// An annotation can have many pages of text, so it has one line until a click opens it. A button closes it, because a click in the open text selects.
fn annotation(id: SharedString, text: &str, is_open: bool, toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static, cx: &App) -> impl IntoElement {
    let line = one_line(text);
    let el = if is_open {
        let less = ui::icon_button("less", "arrow_drop_up", "Show less", ui::ICON_SMALL, cx).on_click(toggle).test_support();
        div().id(id).w_full().flex().items_start().child(ui::selectable("open", text.to_owned()).flex_1().min_w_0()).child(less)
    } else {
        ui::selectable(id, line.clone()).truncate().when(line.len() > SHORT, |el| {
            el.cursor_pointer().role(Role::Button).aria_label(line).aria_expanded(false).on_click(move |event, window, cx| {
                // The end of a selection with the mouse is not a click.
                let moved = matches!(event, ClickEvent::Mouse(e) if (e.up.position - e.down.position).magnitude() > 3.);
                if !moved {
                    toggle(event, window, cx);
                }
            })
        })
    };
    chip(el.bg(pal(cx).color_vague), text)
}

/// The switch of something that is collapsed. `title` is its name for a screen reader.
fn show_or_hide(id: String, title: &str, shown: bool, toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static, cx: &App) -> impl IntoElement {
    let (text, icon) = if shown { ("Hide", "arrow_drop_up") } else { ("Show", "arrow_drop_down") };
    div()
        .id(SharedString::from(id))
        .flex()
        .flex_none()
        .cursor_pointer()
        .role(Role::Button)
        .aria_label(SharedString::from(format!("{text} {title}")))
        .on_click(toggle)
        .child(div().underline().text_color(pal(cx).blue).child(text))
        .child(ui::material(icon, ui::ICON_SMALL))
        .test_support()
}

/// Who owns fields of the object, with the time of the last change in the tooltip. A click on the switch shows the fields.
fn managed_fields(id: String, entry: &ManagedFields, shown: bool, now: i64, toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static, cx: &App) -> Div {
    let tip = entry.time.map(|at| SharedString::from(format!("{} ago ({})", format::age(now - at), format::local_time(at))));
    let label = div()
        .id(SharedString::from(format!("{id}/label")))
        .child(entry.label.clone())
        .when_some(tip, |el, tip| el.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)));
    let fields = shown.then(|| {
        let copy = ui::CopyButton(format!("{id}/copy").into(), entry.yaml.clone());
        let text = text_block(format!("{id}/text"), &entry.yaml, cx).flex_1().min_w_0().max_h(px(200.));
        div().flex().items_start().gap(px(8.)).py(px(4.)).child(ui::InnerScroll(format!("{id}/fields").into(), text)).child(copy)
    });
    div().child(div().flex().gap(px(8.)).child(div().flex_1().min_w_0().child(label)).child(show_or_hide(id, &entry.label, shown, toggle, cx))).children(fields)
}

/// The start of a text, with one space for each line break and indent. The panel cuts what does not fit.
fn one_line(text: &str) -> SharedString {
    let start = text.char_indices().nth(500).and_then(|(at, _)| text.get(..at));
    let line = start.unwrap_or(text).split_whitespace().collect::<Vec<_>>().join(" ");
    if start.is_some() { format!("{line}…").into() } else { line.into() }
}

/// What the menu of a label, an annotation or another badge copies.
fn copies(text: &str) -> Vec<(&'static str, String)> {
    let parts = text.split_once('=').map(|(key, value)| [("Copy key", key.to_owned()), ("Copy value", value.to_owned())]);
    std::iter::once(("Copy", text.to_owned())).chain(parts.into_iter().flatten()).collect()
}

fn field_input(state: &Entity<TextareaState>) -> Div {
    div().font_family("RobotoMono Nerd Font").text_size(px(12.)).child(Textarea::new(state))
}

fn text_block(id: String, text: &str, cx: &App) -> Div {
    let p = pal(cx);
    let cut = text.char_indices().nth(TEXT_LIMIT).map(|(at, _)| at);
    let shown = cut.and_then(|at| text.get(..at)).unwrap_or(text);
    div()
        .p(px(8.))
        .bg(p.input_control_background)
        .border_1()
        .border_color(p.input_control_border)
        .rounded(px(3.))
        .font_family("RobotoMono Nerd Font")
        .text_size(px(12.))
        .child(ui::selectable(SharedString::from(id), shown.to_owned()))
        .when(cut.is_some(), |el| el.child(div().pt(px(8.)).text_color(p.color_warning).child("The text is too long to show all of it.")))
}

impl Render for Drawer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (now, details) = (now(), self.details.clone());
        let mut content = self.render_details(&details, "", now, cx);
        if !details.is_empty() && &*self.target.kind != "Event" {
            content.push(self.render_related(&self.events(), now, cx));
        }
        let title = format!("{}: {}", self.target.kind, self.target.name);
        let actions = self.render_actions(cx);
        frame(title, actions, self.note.clone(), &self.scroll, content, cx)
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::prelude::*;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{Context, ScrollDelta, ScrollHandle, TestAppContext, Window, div, point, px};
    use rens_core::model::Tone;

    use super::Seen;

    fn new() -> Seen {
        Seen { uid: "1".into(), saved: some("a"), sent: None, question: None }
    }

    fn seen(value: &Seen) -> (Option<&str>, Option<(Option<&str>, bool)>) {
        (value.saved.as_deref(), value.question.as_ref().map(|q| (q.now.as_deref(), q.is_new_object)))
    }

    #[expect(clippy::unnecessary_wraps, reason = "the tests compare it with an option")]
    fn some(text: &str) -> Option<String> {
        Some(text.to_owned())
    }

    #[expect(clippy::unnecessary_wraps, reason = "the tests compare it with an option")]
    fn sent(text: &str) -> Option<(String, bool)> {
        Some((text.to_owned(), false))
    }

    struct Label;

    impl Render for Label {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(super::badge("label".into(), "team=payments", Tone::Plain, "", cx))
        }
    }

    #[gpui_kit::test]
    fn the_menu_of_a_label_copies_its_value(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let (_, window) = crate::store::test_window(profile.path(), cx, |_, _| Label);
        for step in 0..3 {
            cx.update_window(window.into(), |_, window, cx| {
                window.render_frame(cx);
                match step {
                    0 => window.right_click("label", cx),
                    1 => window.press("down", cx),
                    _ => {
                        window.press("down", cx);
                        window.press("down", cx);
                        window.press("enter", cx);
                    }
                }
            }).unwrap();
            cx.run_until_parked();
        }
        assert_eq!(cx.update(|cx| cx.read_from_clipboard()).and_then(|item| item.text()).as_deref(), Some("payments"));
    }

    struct Note(bool);

    impl Render for Note {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let text = format!("example.com/config={}", "word ".repeat(2000));
            let toggle = cx.listener(|this: &mut Self, _: &gpui_kit::ClickEvent, _, cx| {
                this.0 = !this.0;
                cx.notify();
            });
            div().w(px(300.)).h(px(600.)).child(super::annotation("note".into(), &text, self.0, toggle, cx))
        }
    }

    #[gpui_kit::test]
    fn a_long_annotation_has_one_line_until_a_click(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let (view, window) = crate::store::test_window(profile.path(), cx, |_, _| Note(false));
        let mut act = |step: &dyn Fn(&mut Window, &mut gpui_kit::App)| {
            cx.update_window(window.into(), |_, window, cx| {
                window.render_frame(cx);
                step(window, cx);
                window.render_frame(cx);
            }).unwrap();
            cx.run_until_parked();
            let height = cx.update_window(window.into(), |_, window, cx| {
                window.render_frame(cx);
                window.find("note").bounds().size.height
            }).unwrap();
            (view.read_with(cx, |view, _| view.0), height > px(40.))
        };
        // A selection over the cut end of the line does not open it.
        assert_eq!(act(&|window, cx| window.drag(point(px(20.), px(12.)), point(px(298.), px(12.)), cx)), (false, false));
        assert_eq!(act(&|window, cx| window.click("note", cx)), (true, true));
        // A click in the open text does not close it.
        assert_eq!(act(&|window, cx| window.click_at("note", point(px(20.), px(12.)), cx)), (true, true));
        assert_eq!(act(&|window, cx| window.click("less", cx)), (false, false));
    }

    struct Head(&'static str);

    impl gpui_kit::EventEmitter<super::ListEvent> for Head {}

    impl Render for Head {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            super::frame(self.0.into(), Vec::new(), None, &ScrollHandle::new(), Vec::new(), cx)
        }
    }

    #[gpui_kit::test]
    fn the_head_of_the_panel_copies_the_name(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let (view, window) = crate::store::test_window(profile.path(), cx, |_, _| Head(""));
        for (title, name) in [("Service: web", "web"), ("ClusterRole: system:node", "system:node"), ("my-release", "my-release")] {
            view.update(cx, |view, cx| {
                view.0 = title;
                cx.notify();
            });
            let id = gpui_kit::SharedString::from(format!("copy-name/{title}"));
            let label = |cx: &mut TestAppContext, click: bool| {
                let label = cx.update_window(window.into(), |_, window, cx| {
                    window.render_frame(cx);
                    if click {
                        window.click(id.clone(), cx);
                        window.render_frame(cx);
                    }
                    window.find(id.clone()).label().map(ToOwned::to_owned)
                }).unwrap();
                cx.run_until_parked();
                label
            };
            assert_eq!(label(cx, false).as_deref(), Some("Copy"));
            assert_eq!(label(cx, true).as_deref(), Some("Copied!"));
            assert_eq!(cx.update(|cx| cx.read_from_clipboard()).and_then(|item| item.text()).as_deref(), Some(name));
            cx.executor().advance_clock(std::time::Duration::from_secs(4));
            cx.run_until_parked();
            assert_eq!(label(cx, false).as_deref(), Some("Copy"));
        }
    }

    struct Managed {
        open: Option<String>,
        scroll: ScrollHandle,
    }

    impl Render for Managed {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let rows = [("a", 100), ("b", 1)].map(|(id, lines)| {
                let yaml = (0..lines).map(|n| format!("f:{n}: {{}}\n")).collect();
                let entry = super::ManagedFields { key: id.into(), label: format!("{id}: Update"), time: Some(0), yaml };
                let toggle = cx.listener(move |this: &mut Self, _: &gpui_kit::ClickEvent, _, cx| {
                    this.open = if this.open.is_some() { None } else { Some(id.into()) };
                    cx.notify();
                });
                super::managed_fields(id.into(), &entry, self.open.as_deref() == Some(id), 60, toggle, cx)
            });
            div().id("panel").w(px(300.)).h(px(300.)).overflow_y_scroll().track_scroll(&self.scroll).children(rows).child(div().h(px(900.)))
        }
    }

    #[gpui_kit::test]
    fn managed_fields_open_in_a_box_that_scrolls_alone(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().unwrap();
        let (view, window) = crate::store::test_window(profile.path(), cx, |_, _| Managed { open: None, scroll: ScrollHandle::new() });
        let mut act = |step: &dyn Fn(&mut Window, &mut gpui_kit::App)| {
            cx.update_window(window.into(), |_, window, cx| {
                window.render_frame(cx);
                step(window, cx);
                window.render_frame(cx);
            }).unwrap();
            cx.run_until_parked();
            view.read_with(cx, |view, _| (view.open.clone(), view.scroll.offset().y))
        };
        let wheel = |id: &'static str, y: f32| move |window: &mut Window, cx: &mut gpui_kit::App| window.scroll(id, ScrollDelta::Pixels(point(px(0.), px(y))), cx);
        assert_eq!(act(&|window, cx| window.click("a", cx)), (Some("a".into()), px(0.)));
        act(&|window, _| assert_eq!(window.find("a/fields").bounds().size.height, px(200.)));
        assert_eq!(act(&wheel("a/fields", -50.)).1, px(0.));
        act(&|window, cx| window.click("a/copy", cx));
        act(&|window, cx| window.click("a", cx));
        // A short box does not stop the wheel of the panel.
        assert_eq!(act(&|window, cx| window.click("b", cx)).0, Some("b".into()));
        assert_eq!(act(&wheel("b/fields", -50.)).1, px(-50.));
        assert!(cx.update(|cx| cx.read_from_clipboard()).and_then(|item| item.text()).is_some_and(|text| text.starts_with("f:0: {}\nf:1: {}")));
    }

    #[test]
    fn a_line_of_an_annotation_is_short() {
        assert_eq!(super::one_line("a=b"), "a=b");
        assert_eq!(super::one_line("a={\n\t\"b\": 1\r\n}"), "a={ \"b\": 1 }");
        let line = super::one_line(&"ё".repeat(501));
        assert!(line.chars().count() == 501 && line.ends_with('…'));
    }

    #[test]
    fn a_label_is_copied_whole_or_in_parts() {
        let texts = |text| super::copies(text).into_iter().map(|(_, text)| text).collect::<Vec<_>>();
        assert_eq!(texts("app.kubernetes.io/name=web"), ["app.kubernetes.io/name=web", "app.kubernetes.io/name", "web"]);
        assert_eq!(texts("query=a=b"), ["query=a=b", "query", "a=b"]);
        assert_eq!(texts("Ready"), ["Ready"]);
    }

    #[test]
    fn a_newer_value_does_not_hide_a_conflict() {
        let mut value = new();
        // Not touched: the field shows the new value.
        assert!(!value.update("1", some("b"), "a"));
        assert!(value.update("1", some("c"), "mine"));
        assert_eq!(seen(&value), (Some("b"), Some((Some("c"), false))));
        // The old value is back.
        assert!(value.update("1", some("b"), "mine"));
        assert_eq!(seen(&value), (Some("b"), None));
        // The key is removed.
        assert!(value.update("1", None, "mine"));
        assert_eq!(seen(&value), (Some("b"), Some((None, false))));
        value.update("1", some("b"), "mine");

        // The watcher brings the saved value before the answer, while the user types more.
        value.sent = sent("mine");
        assert!(value.update("1", some("mine"), "mine more"));
        value.done(Some("b"), true);
        assert_eq!(seen(&value), (Some("mine"), None));
        // After an error the text is still a change.
        value.sent = sent("more");
        value.done(Some("mine"), false);
        assert_eq!(seen(&value), (Some("mine"), None));
        value.sent = sent("more");
        value.done(Some("mine"), true);
        assert_eq!(seen(&value), (Some("more"), None));
    }

    #[test]
    fn a_text_does_not_go_to_a_new_object_without_a_question() {
        let mut value = new();
        // The new object has the same value, and later changes do not end the question.
        assert!(value.update("2", some("a"), "mine"));
        assert_eq!(seen(&value), (Some("a"), Some((Some("a"), true))));
        assert!(value.update("2", None, "mine"));
        assert!(value.update("2", some("a"), "mine"));
        assert_eq!(seen(&value), (Some("a"), Some((Some("a"), true))));
        // Without a text of the user there is no question.
        let mut value = new();
        assert!(!value.update("2", some("b"), "a"));
        assert_eq!(seen(&value), (Some("b"), None));
    }

    #[test]
    fn a_text_stays_until_the_answer_to_its_save() {
        // Each order of five events: the watcher brings a value or no key, the object is deleted, another one has the name, the answer comes.
        const EVENTS: [&str; 7] = ["mine", "a", "other", "no key", "deleted", "new object", "answer"];
        for mut number in 0..7_usize.pow(5) {
            let mut value = new();
            value.sent = sent("mine");
            let (mut text, mut now, mut uid) = (some("mine"), some("a"), 1);
            let (mut is_waiting, mut is_brought, mut is_deleted, mut order) = (true, false, false, Vec::new());
            for _ in 0..5 {
                let event = EVENTS[number % 7];
                number /= 7;
                // A deleted object has no more values, and the text was sent only to the first object.
                if is_deleted && !matches!(event, "new object" | "answer") || uid > 1 && event == "mine" {
                    continue;
                }
                order.push(event);
                match event {
                    "deleted" => {
                        value.sent = None;
                        is_deleted = true;
                    }
                    "answer" => {
                        value.done(Some("a"), true);
                        is_waiting = false;
                    }
                    _ => {
                        now = match event {
                            "no key" => None,
                            "new object" => some("a"),
                            value => some(value),
                        };
                        uid += usize::from(event == "new object");
                        is_brought |= event == "mine";
                        is_deleted = false;
                        // The panel removes the field of a key that is gone.
                        let Some(mine) = &text else { break };
                        if !value.update(&uid.to_string(), now.clone(), mine) {
                            text = now.clone();
                        }
                    }
                }
                assert!(!is_waiting || text == some("mine"), "{order:?}");
                // A text that looks saved is in the cluster.
                let is_clean = value.saved == text && value.question.is_none();
                assert!(is_waiting || !is_brought || !is_clean || text == now, "{order:?}");
            }
        }
    }

    #[test]
    fn a_new_object_does_not_show_its_secret() {
        let mut value = new();
        let is_shown = |value: &Seen| value.question.as_ref().unwrap().is_shown;
        value.update("1", some("b"), "mine");
        assert!(!is_shown(&value));
        value.question.as_mut().unwrap().is_shown = true;
        value.update("1", some("c"), "mine");
        assert!(is_shown(&value));
        value.update("2", some("c"), "mine");
        assert!(!is_shown(&value));
    }
}
