//! Follows lists and single objects of a cluster. A list keeps rows and drops the objects.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use futures::channel::mpsc;
use futures::stream::BoxStream;
use futures::{FutureExt, SinkExt, StreamExt};
use kube::api::{ApiResource, ObjectMeta};
use kube::runtime::watcher::{self, Event};
use kube::runtime::{WatchStreamExt, watcher as start};
use kube::{Api, Client, Resource};
use tokio::time::Instant;
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::cluster::RUNTIME;
use crate::json::Json;
use crate::kinds::Kind;
use crate::model::Row;

/// An object as it came, with the few fields that the watcher reads.
/// Without `WHOLE` it has no `managedFields`. They are about half of a list, and no row shows them.
#[derive(Clone, Debug)]
pub struct Object<const WHOLE: bool = true> {
    meta: ObjectMeta,
    pub value: Value,
}

/// Reads a map and skips `managedFields` in its metadata, so that they never take memory.
#[derive(Clone, Copy, PartialEq)]
enum Slim {
    Object,
    Metadata,
}

impl<'de> DeserializeSeed<'de> for Slim {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Slim {
    type Value = Value;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("an object")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut fields = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            let value = match (self, &*key) {
                (Self::Metadata, "managedFields") => {
                    map.next_value::<IgnoredAny>()?;
                    continue;
                }
                (Self::Object, "metadata") => map.next_value_seed(Self::Metadata)?,
                _ => map.next_value()?,
            };
            fields.insert(key, value);
        }
        Ok(Value::Object(fields))
    }
}

impl<'de, const WHOLE: bool> Deserialize<'de> for Object<WHOLE> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut value = if WHOLE { Value::deserialize(deserializer)? } else { Slim::Object.deserialize(deserializer)? };
        let text = |path| value.at(path).as_str().map(ToOwned::to_owned);
        let meta = ObjectMeta {
            name: text("/metadata/name"),
            namespace: text("/metadata/namespace"),
            uid: text("/metadata/uid"),
            resource_version: text("/metadata/resourceVersion"),
            ..Default::default()
        };
        if value.is_null() {
            value = Value::Object(serde_json::Map::new());
        }
        Ok(Self { meta, value })
    }
}

impl<const WHOLE: bool> Serialize for Object<WHOLE> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.value.serialize(serializer)
    }
}

impl<const WHOLE: bool> Resource for Object<WHOLE> {
    type DynamicType = ApiResource;
    type Scope = kube::core::DynamicResourceScope;

    fn kind(api: &ApiResource) -> Cow<'_, str> {
        api.kind.as_str().into()
    }

    fn group(api: &ApiResource) -> Cow<'_, str> {
        api.group.as_str().into()
    }

    fn version(api: &ApiResource) -> Cow<'_, str> {
        api.version.as_str().into()
    }

    fn api_version(api: &ApiResource) -> Cow<'_, str> {
        api.api_version.as_str().into()
    }

    fn plural(api: &ApiResource) -> Cow<'_, str> {
        api.plural.as_str().into()
    }

    fn meta(&self) -> &ObjectMeta {
        &self.meta
    }

    fn meta_mut(&mut self) -> &mut ObjectMeta {
        &mut self.meta
    }
}

pub fn api(client: &Client, resource: &ApiResource, namespace: Option<&str>) -> Api<Object> {
    api_of(client, resource, namespace)
}

fn api_of<const WHOLE: bool>(client: &Client, resource: &ApiResource, namespace: Option<&str>) -> Api<Object<WHOLE>> {
    match namespace {
        Some(namespace) => Api::namespaced_with(client.clone(), namespace, resource),
        None => Api::all_with(client.clone(), resource),
    }
}

/// What to list. An empty selector selects all.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Query {
    /// Empty means the whole cluster.
    pub namespaces: Vec<String>,
    /// Used when the whole cluster is asked for and the API server refuses.
    pub fallback: Vec<String>,
    pub labels: String,
    pub fields: String,
    /// How many objects one answer has. Zero means the usual number.
    pub page: u32,
}

/// What is kept of an object of a list.
pub trait Item: Send + Sync + 'static {
    fn uid(&self) -> &Arc<str>;
    fn namespace(&self) -> Option<&Arc<str>>;
}

impl Item for Row {
    fn uid(&self) -> &Arc<str> {
        &self.uid
    }

    fn namespace(&self) -> Option<&Arc<str>> {
        self.namespace.as_ref()
    }
}

pub enum Update<T = Row> {
    /// All rows of one namespace, or of the whole cluster.
    Reset(Option<Arc<str>>, Vec<Arc<T>>),
    /// Changed rows, then the uids of the deleted ones.
    Change(Vec<Arc<T>>, Vec<Arc<str>>),
    /// All namespaces of the query have sent their first rows.
    Complete,
    /// The list of one namespace, or of the whole cluster. The watcher tries again by itself.
    Failed(Option<Arc<str>>, String),
}

/// The namespaces whose list cannot be read now. An answer of one does not hide the error of another.
#[derive(Default)]
pub struct Errors(BTreeMap<Option<Arc<str>>, String>);

impl Errors {
    pub fn see<T: Item>(&mut self, update: &Update<T>) {
        match update {
            Update::Failed(scope, text) => _ = self.0.insert(scope.clone(), text.clone()),
            Update::Reset(None, _) => self.0.clear(),
            Update::Reset(scope, _) => _ = self.0.remove(scope),
            Update::Change(rows, deleted) if !self.0.is_empty() => {
                // A deleted row does not say its namespace, but the whole cluster has one list.
                if !rows.is_empty() || !deleted.is_empty() {
                    self.0.remove(&None);
                }
                rows.iter().for_each(|row| _ = self.0.remove(&row.namespace().cloned()));
            }
            Update::Change(..) | Update::Complete => {}
        }
    }

    pub fn text(&self) -> Option<String> {
        let first = self.0.values().next()?;
        Some(if self.0.len() == 1 { first.clone() } else { format!("{first} (and {} more namespaces)", self.0.len() - 1) })
    }
}

/// The state of a list after its updates.
pub struct Items<T> {
    rows: HashMap<Arc<str>, Arc<T>>,
    errors: Errors,
}

impl<T> Default for Items<T> {
    fn default() -> Self {
        Self { rows: HashMap::new(), errors: Errors::default() }
    }
}

impl<T: Item> Items<T> {
    /// A failed update changes nothing and gives its text back.
    pub fn apply(&mut self, update: Update<T>) -> Result<(), String> {
        self.errors.see(&update);
        let (rows, deleted) = match update {
            Update::Reset(scope, rows) => {
                self.rows.retain(|_, row| scope.is_some() && row.namespace() != scope.as_ref());
                (rows, Vec::new())
            }
            Update::Change(rows, deleted) => (rows, deleted),
            Update::Complete => return Ok(()),
            Update::Failed(_, text) => return Err(text),
        };
        for uid in deleted {
            self.rows.remove(&uid);
        }
        self.rows.extend(rows.into_iter().map(|row| (row.uid().clone(), row)));
        Ok(())
    }

    /// Why the list is not complete now.
    pub fn error(&self) -> Option<String> {
        self.errors.text()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<T>> {
        self.rows.values()
    }

    pub fn get(&self, uid: &str) -> Option<&Arc<T>> {
        self.rows.get(uid)
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

/// Stops its watcher when it is dropped.
pub struct Subscription<T> {
    pub updates: mpsc::Receiver<T>,
    task: tokio::task::AbortHandle,
}

impl<T> Drop for Subscription<T> {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(crate) fn subscribe<T: Send + 'static, F: Future<Output = ()> + Send + 'static>(run: impl FnOnce(mpsc::Sender<T>) -> F) -> Subscription<T> {
    let (sender, updates) = mpsc::channel(16);
    Subscription { updates, task: RUNTIME.spawn(run(sender)).abort_handle() }
}

/// Several changes in this time make one update of the screen.
const BATCH: Duration = Duration::from_millis(150);

/// One namespace, or the whole cluster.
type Scope = Option<Arc<str>>;
type Events = BoxStream<'static, (Scope, Result<Event<Object<false>>, watcher::Error>)>;

fn events(client: &Client, kind: &Kind, query: &Query, namespace: Option<&str>) -> Events {
    let config = watcher::Config {
        label_selector: Some(query.labels.clone()).filter(|s| !s.is_empty()),
        field_selector: Some(query.fields.clone()).filter(|s| !s.is_empty()),
        // A CRD can have a schema of a megabyte.
        page_size: Some(match query.page {
            0 if kind.api.kind == "CustomResourceDefinition" => 25,
            0 => 500,
            page => page,
        }),
        ..Default::default()
    };
    let scope: Option<Arc<str>> = namespace.map(Into::into);
    start(api_of(client, &kind.api, namespace), config).default_backoff().map(move |e| (scope.clone(), e)).boxed()
}

pub fn list(client: Client, kind: Arc<Kind>, query: Query) -> Subscription<Update> {
    let row = kind.clone();
    follow(client, kind, query, move |object| row.row(object))
}

/// The same as `list`, but the rows of each page come at once as a change. The reset with all rows comes after the last page.
pub fn list_by_page(client: Client, kind: Arc<Kind>, query: Query) -> Subscription<Update> {
    let row = kind.clone();
    start_list(client, kind, query, true, move |object| row.row(object))
}

/// All rows as they are now. `None` when the cluster refuses, or does not answer in a minute.
pub async fn rows(client: Client, kind: Arc<Kind>, query: Query) -> Option<Vec<Arc<Row>>> {
    let mut list = list(client, kind, query);
    let all = async {
        let mut items = Items::default();
        while let Some(update) = list.updates.next().await {
            if matches!(update, Update::Complete) {
                return Some(items.rows.into_values().collect());
            }
            items.apply(update).ok()?;
        }
        None
    };
    tokio::time::timeout(Duration::from_secs(60), all).await.ok()?
}

/// The most rows that `Kept` has. A row takes about a kilobyte.
const KEPT_ROWS: usize = 30_000;

struct KeptList {
    table: String,
    /// Empty means the whole cluster.
    namespaces: Vec<String>,
    rows: Vec<Arc<Row>>,
}

/// `all` has each of the namespaces `some`. Empty means the whole cluster.
fn covers(all: &[String], some: &[String]) -> bool {
    all.is_empty() || !some.is_empty() && some.iter().all(|n| all.contains(n))
}

/// The rows of closed lists, the last one at the end. A list shows them when it opens again, until the cluster answers.
#[derive(Default)]
pub struct Kept(Vec<KeptList>);

impl Kept {
    pub fn put(&mut self, table: String, namespaces: Vec<String>, rows: Vec<Arc<Row>>) {
        self.0.retain(|list| list.table != table);
        self.0.push(KeptList { table, namespaces, rows });
        while self.0.len() > 1 && self.0.iter().map(|list| list.rows.len()).sum::<usize>() > KEPT_ROWS {
            self.0.remove(0);
        }
    }

    pub fn has(&self, table: &str) -> bool {
        self.0.iter().any(|list| list.table == table)
    }

    /// The open list has all rows of `namespaces` now, so older rows of the same ones only take memory.
    pub fn release(&mut self, table: &str, namespaces: &[String]) {
        self.0.retain(|list| list.table != table || !covers(namespaces, &list.namespaces));
    }

    /// `None` when the kept list does not have all of `namespaces`.
    pub fn get(&self, table: &str, namespaces: &[String]) -> Option<Vec<Arc<Row>>> {
        let list = self.0.iter().find(|list| list.table == table)?;
        let wanted = |row: &&Arc<Row>| namespaces.is_empty() || row.namespace.as_deref().is_some_and(|own| namespaces.iter().any(|n| n == own));
        covers(&list.namespaces, namespaces).then(|| list.rows.iter().filter(wanted).cloned().collect())
    }
}

/// A list that keeps what `project` makes of each object.
pub fn follow<T: Item>(client: Client, kind: Arc<Kind>, query: Query, project: impl Fn(&Value) -> T + Send + 'static) -> Subscription<Update<T>> {
    start_list(client, kind, query, false, project)
}

fn start_list<T: Item>(client: Client, kind: Arc<Kind>, query: Query, by_page: bool, project: impl Fn(&Value) -> T + Send + 'static) -> Subscription<Update<T>> {
    subscribe(move |mut out| async move {
        let whole = !kind.namespaced || query.namespaces.is_empty();
        let per_namespace = |names: &[String]| {
            futures::stream::select_all(names.iter().map(|n| events(&client, &kind, &query, Some(n))))
        };
        let mut stream = if whole {
            futures::stream::select_all([events(&client, &kind, &query, None)])
        } else {
            per_namespace(&query.namespaces)
        };
        let mut first = true;
        // The namespaces that have not sent their first rows. A watcher can send them again later, so a number is not enough.
        let all = |names: &[String]| names.iter().map(|n| Some(n.as_str().into())).collect();
        let mut missing: Vec<Scope> = if whole { vec![None] } else { all(&query.namespaces) };
        // Rows of a namespace whose list is not complete yet.
        let mut lists: Vec<(Scope, Vec<Arc<T>>)> = Vec::new();
        let (mut changed, mut deleted) = (Vec::<Arc<T>>::new(), Vec::<Arc<str>>::new());
        let mut complete = false;
        // When the first of these changes must be on the screen.
        let mut end = Instant::now();
        // Rows of a list that is not complete, which are not sent yet.
        let mut page = Vec::<Arc<T>>::new();
        loop {
            let next = if !page.is_empty() {
                // The objects of one page come without a wait between them.
                match stream.next().now_or_never() {
                    Some(next) => next,
                    None => {
                        if out.send(Update::Change(std::mem::take(&mut page), Vec::new())).await.is_err() {
                            return;
                        }
                        continue;
                    }
                }
            } else if changed.is_empty() && deleted.is_empty() {
                stream.next().await
            } else {
                // `timeout_at` alone does not end when each event is ready at once.
                let is_full = changed.len() + deleted.len() >= 1000 || Instant::now() >= end;
                match if is_full { None } else { tokio::time::timeout_at(end, stream.next()).await.ok() } {
                    Some(next) => next,
                    None => {
                        let update = Update::Change(std::mem::take(&mut changed), std::mem::take(&mut deleted));
                        if out.send(update).await.is_err() {
                            return;
                        }
                        continue;
                    }
                }
            };
            let was_empty = changed.is_empty() && deleted.is_empty();
            let Some((scope, event)) = next else { return };
            let update = match event {
                Ok(Event::Init) => {
                    lists.retain(|(s, _)| *s != scope);
                    lists.push((scope, Vec::new()));
                    continue;
                }
                Ok(Event::InitApply(object)) => {
                    if let Some((_, rows)) = lists.iter_mut().find(|(s, _)| *s == scope) {
                        let row = Arc::new(project(&object.value));
                        if by_page {
                            page.push(row.clone());
                        }
                        rows.push(row);
                    }
                    continue;
                }
                Ok(Event::InitDone) => {
                    // The reset has them.
                    let is_other = |row: &Arc<T>| scope.is_some() && row.namespace() != scope.as_ref();
                    page.retain(is_other);
                    changed.retain(is_other);
                    missing.retain(|s| *s != scope);
                    let rows = lists.iter().position(|(s, _)| *s == scope).map(|i| lists.swap_remove(i).1).unwrap_or_default();
                    Update::Reset(scope, rows)
                }
                Ok(Event::Apply(object)) => {
                    let row = Arc::new(project(&object.value));
                    changed.retain(|r| r.uid() != row.uid());
                    deleted.retain(|uid| uid != row.uid());
                    changed.push(row);
                    if was_empty {
                        end = Instant::now() + BATCH;
                    }
                    continue;
                }
                Ok(Event::Delete(object)) => {
                    let uid: Arc<str> = object.value.str("/metadata/uid").into();
                    changed.retain(|r| *r.uid() != uid);
                    deleted.push(uid);
                    if was_empty {
                        end = Instant::now() + BATCH;
                    }
                    continue;
                }
                Err(error) if first && whole && kind.namespaced && !query.fallback.is_empty() && forbidden(&error) => {
                    stream = per_namespace(&query.fallback);
                    missing = all(&query.fallback);
                    first = false;
                    continue;
                }
                // The app says itself that the connection is lost. The rows stay, and the watcher goes on later.
                Err(error) if !first && lost(&error) => continue,
                Err(error) => Update::Failed(scope, describe(error)),
            };
            first = false;
            // The rows of the last missing namespace are in this update.
            let is_complete = missing.is_empty() && !std::mem::replace(&mut complete, missing.is_empty());
            if out.send(update).await.is_err() || is_complete && out.send(Update::Complete).await.is_err() {
                return;
            }
        }
    })
}

/// The connection gave this error, not the API server.
fn lost(error: &watcher::Error) -> bool {
    use kube::Error::{HyperError, ReadEvents, Service};
    use watcher::Error::{InitialListFailed, WatchFailed, WatchStartFailed};
    matches!(error, InitialListFailed(e) | WatchStartFailed(e) | WatchFailed(e) if matches!(e, HyperError(_) | ReadEvents(_) | Service(_)))
}

fn forbidden(error: &watcher::Error) -> bool {
    use watcher::Error::{InitialListFailed, WatchFailed, WatchStartFailed};
    matches!(error, InitialListFailed(kube::Error::Api(s)) | WatchStartFailed(kube::Error::Api(s)) | WatchFailed(kube::Error::Api(s)) if s.code == 403)
}

fn describe(error: watcher::Error) -> String {
    use watcher::Error::{InitialListFailed, WatchFailed, WatchStartFailed};
    match error {
        InitialListFailed(e) | WatchStartFailed(e) | WatchFailed(e) => crate::Error::from(e).to_string(),
        other => other.to_string(),
    }
}

/// The open object. `None` means that it is deleted.
pub fn object(client: Client, resource: ApiResource, namespace: Option<String>, name: String) -> Subscription<Result<Option<Value>, String>> {
    subscribe(|mut out| async move {
        let objects = api(&client, &resource, namespace.as_deref());
        let mut stream = kube::runtime::watcher::watch_object(objects, &name.replace('\\', "\\\\").replace(',', "\\,").replace('=', "\\=")).default_backoff().boxed();
        while let Some(next) = stream.next().await {
            let next = next.map_err(describe).map(|object| {
                object.map(|o| {
                    let mut value = o.value;
                    // Items of a list come without these two.
                    if let Some(fields) = value.as_object_mut() {
                        fields.insert("apiVersion".into(), resource.api_version.clone().into());
                        fields.insert("kind".into(), resource.kind.clone().into());
                    }
                    value
                })
            });
            if out.send(next).await.is_err() {
                return;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn rows(count: usize, namespace: &str) -> Vec<Arc<Row>> {
        let kind = crate::kinds::KINDS.iter().find(|k| k.api.kind == "Pod").unwrap();
        (0..count).map(|n| Arc::new(kind.row(&json!({"metadata": {"name": n.to_string(), "namespace": namespace, "uid": format!("{namespace}{n}")}})))).collect()
    }

    #[test]
    fn kept_rows() {
        let names = |list: &[&str]| list.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        let mut kept = Kept::default();
        kept.put("pods".into(), Vec::new(), [rows(2, "a"), rows(3, "b")].concat());
        assert_eq!(kept.get("pods", &[]).unwrap().len(), 5);
        assert_eq!(kept.get("pods", &names(&["b"])).unwrap().len(), 3);
        assert!(kept.get("nodes", &[]).is_none());
        // Rows of one namespace do not stand for the others.
        kept.put("pods".into(), names(&["a"]), rows(2, "a"));
        assert!(kept.get("pods", &[]).is_none());
        assert!(kept.get("pods", &names(&["a", "b"])).is_none());
        assert_eq!(kept.get("pods", &names(&["a"])).unwrap().len(), 2);
        // Newer rows of another namespace or of another table do not stand for these.
        kept.release("pods", &names(&["b"]));
        kept.release("nodes", &[]);
        assert!(kept.has("pods"));
        kept.release("pods", &names(&["a", "b"]));
        assert!(!kept.has("pods"));
        kept.put("pods".into(), Vec::new(), rows(2, "a"));
        kept.release("pods", &names(&["a"]));
        assert!(kept.has("pods"));
        kept.release("pods", &[]);
        assert!(!kept.has("pods"));
        kept.put("pods".into(), Vec::new(), rows(2, "a"));
        // The oldest list goes first, and the newest one stays at any size.
        kept.put("jobs".into(), Vec::new(), rows(KEPT_ROWS - 1, "a"));
        assert!(!kept.has("pods") && kept.has("jobs"));
        kept.put("events".into(), Vec::new(), rows(KEPT_ROWS + 1, "a"));
        assert!(!kept.has("jobs") && kept.has("events"));
    }

    #[test]
    fn a_list_skips_the_managed_fields() {
        let mut object = json!({"kind": "Pod", "metadata": {"uid": "u", "managedFields": [{"manager": "m"}], "name": "a"}, "spec": {"managedFields": [1]}});
        let text = object.to_string();
        assert_eq!(serde_json::from_str::<Object>(&text).unwrap().value, object);
        object["metadata"].as_object_mut().unwrap().shift_remove("managedFields");
        let slim: Object<false> = serde_json::from_str(&text).unwrap();
        assert_eq!((slim.value, slim.meta.uid.as_deref()), (object, Some("u")));
        assert_eq!(serde_json::from_str::<Object<false>>("null").unwrap().value, json!({}));
        assert_eq!(serde_json::from_str::<Object<false>>(r#"{"metadata": null}"#).unwrap().value, json!({"metadata": null}));
    }

    fn pod(name: &str, namespace: &str) -> Value {
        json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": name, "namespace": namespace, "uid": format!("{namespace}-{name}"), "resourceVersion": "2"}})
    }

    /// Lists one pod for each namespace. `slow` never answers, and `bad` refuses. Then `event` gives the changes.
    fn server(event: impl Fn(usize) -> Option<Duration> + Clone + Send + 'static) -> Client {
        crate::connection::tests::server(move |url| {
            let namespace = url.split('/').nth(4).unwrap_or_default().to_owned();
            if namespace == "slow" {
                return futures::stream::pending().boxed();
            }
            if namespace == "bad" {
                return futures::stream::iter([Err(kube::Error::Api(Box::new(serde_json::from_value(json!({"status": "Failure", "message": "you may not", "reason": "Forbidden", "code": 403})).unwrap())))]).boxed();
            }
            if !url.contains("watch=") {
                let list = json!({"apiVersion": "v1", "kind": "PodList", "metadata": {"resourceVersion": "1"}, "items": [pod("first", &namespace)]});
                return futures::stream::iter([Ok(list.to_string())]).boxed();
            }
            let event = event.clone();
            futures::stream::iter(0..).then(move |i| {
                let (wait, line) = (event(i), format!("{}\n", json!({"type": "MODIFIED", "object": pod("first", &namespace)})));
                async move {
                    match wait {
                        Some(time) if time.is_zero() => {}
                        Some(time) => tokio::time::sleep(time).await,
                        None => std::future::pending().await,
                    }
                    Ok(line)
                }
            }).boxed()
        })
    }

    fn pods() -> Arc<Kind> {
        crate::kinds::KINDS.iter().find(|k| k.api.kind == "Pod").unwrap().clone()
    }

    fn of(namespaces: &[&str]) -> Query {
        Query { namespaces: namespaces.iter().map(|n| (*n).to_owned()).collect(), ..Query::default() }
    }

    #[test]
    fn changes_without_a_pause() {
        // One pod changes each 50 ms, or all the time.
        for wait in [50, 0] {
            RUNTIME.block_on(async {
                let mut list = list(server(move |_| Some(Duration::from_millis(wait))), pods(), of(&["a"]));
                assert!(matches!(list.updates.next().await, Some(Update::Reset(..))));
                assert!(matches!(list.updates.next().await, Some(Update::Complete)));
                let start = Instant::now();
                assert!(matches!(list.updates.next().await, Some(Update::Change(..))));
                assert!(start.elapsed() < BATCH * 3, "{:?}", start.elapsed());
            });
        }
    }

    #[test]
    fn an_error_belongs_to_its_namespace() {
        let mut items = Items::default();
        let bad = |scope: Option<&str>| Update::<Row>::Failed(scope.map(Into::into), format!("no {scope:?}"));
        assert!(items.apply(bad(Some("a"))).is_err() && items.apply(bad(Some("b"))).is_err());
        items.apply(Update::Reset(Some("c".into()), rows(1, "c"))).unwrap();
        items.apply(Update::Change(rows(1, "c"), Vec::new())).unwrap();
        assert!(items.error().unwrap().ends_with("(and 1 more namespaces)"));
        items.apply(Update::Reset(Some("a".into()), Vec::new())).unwrap();
        assert_eq!(items.error().unwrap(), "no Some(\"b\")");
        items.apply(Update::Change(rows(1, "b"), Vec::new())).unwrap();
        assert_eq!(items.error(), None);
        assert!(items.apply(bad(None)).is_err());
        items.apply(Update::Reset(None, Vec::new())).unwrap();
        assert_eq!((items.error(), items.len()), (None, 0));
    }

    #[test]
    fn a_list_is_complete_with_all_namespaces() {
        RUNTIME.block_on(async {
            let quiet = || server(|_| None);
            assert_eq!(super::rows(quiet(), pods(), of(&["a", "b"])).await.unwrap().len(), 2);
            for other in ["slow", "bad"] {
                let mut list = list(quiet(), pods(), of(&["a", other]));
                let mut resets = 0;
                while let Ok(Some(update)) = tokio::time::timeout(Duration::from_millis(400), list.updates.next()).await {
                    match update {
                        Update::Reset(scope, _) => {
                            assert_eq!(scope.as_deref(), Some("a"));
                            resets += 1;
                        }
                        Update::Failed(scope, _) => assert_eq!((scope.as_deref(), other), (Some("bad"), "bad")),
                        _ => panic!("the list is not complete"),
                    }
                }
                assert_eq!(resets, 1);
            }
            assert!(super::rows(quiet(), pods(), of(&["a", "bad"])).await.is_none());
        });
    }
}
