//! Follows lists and single objects of a cluster. A list keeps rows and drops the objects.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use futures::channel::mpsc;
use futures::stream::BoxStream;
use futures::{FutureExt, SinkExt, Stream, StreamExt};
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
    relisting(api_of(client, &kind.api, namespace), config).default_backoff().map(move |e| (scope.clone(), e)).boxed()
}

/// A watcher that lists again when the server does not know its version any more.
/// The one of `kube` does so only after an event in the stream. After the HTTP status 410 it asks for the same version without an end.
fn relisting<const WHOLE: bool>(api: Api<Object<WHOLE>>, config: watcher::Config) -> impl Stream<Item = Result<Event<Object<WHOLE>>, watcher::Error>> + Send {
    let new = move || start(api.clone(), config.clone()).boxed();
    futures::stream::unfold((new(), new), |(mut stream, new)| async move {
        let next = stream.next().await?;
        if next.as_ref().is_err_and(|error| code(error) == Some(410)) {
            stream = new();
        }
        Some((next, (stream, new)))
    })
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
        let mut whole = !kind.namespaced || query.namespaces.is_empty();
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
        // The changes that are not sent yet, by uid. `None` is a deleted object.
        let mut changed = HashMap::<Arc<str>, Option<Arc<T>>>::new();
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
            } else if changed.is_empty() {
                stream.next().await
            } else {
                // `timeout_at` alone does not end when each event is ready at once.
                let is_full = changed.len() >= 1000 || Instant::now() >= end;
                match if is_full { None } else { tokio::time::timeout_at(end, stream.next()).await.ok() } {
                    Some(next) => next,
                    None => {
                        let (mut rows, mut deleted) = (Vec::new(), Vec::new());
                        for (uid, row) in changed.drain() {
                            match row {
                                Some(row) => rows.push(row),
                                None => deleted.push(uid),
                            }
                        }
                        if out.send(Update::Change(rows, deleted)).await.is_err() {
                            return;
                        }
                        continue;
                    }
                }
            };
            if changed.is_empty() {
                end = Instant::now() + BATCH;
            }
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
                    changed.retain(|_, row| row.as_ref().is_none_or(is_other));
                    missing.retain(|s| *s != scope);
                    let rows = lists.iter().position(|(s, _)| *s == scope).map(|i| lists.swap_remove(i).1).unwrap_or_default();
                    Update::Reset(scope, rows)
                }
                Ok(Event::Apply(object)) => {
                    let row = Arc::new(project(&object.value));
                    changed.insert(row.uid().clone(), Some(row));
                    continue;
                }
                Ok(Event::Delete(object)) => {
                    changed.insert(object.value.str("/metadata/uid").into(), None);
                    continue;
                }
                // The right to list the whole cluster does not include the right to watch it, so this can come after the first list.
                Err(error) if whole && kind.namespaced && !query.fallback.is_empty() && code(&error) == Some(403) => {
                    stream = per_namespace(&query.fallback);
                    missing = all(&query.fallback);
                    (whole, complete) = (false, false);
                    lists.clear();
                    page.clear();
                    changed.clear();
                    // The new lists replace only the rows of their own namespaces.
                    if !std::mem::replace(&mut first, false) && out.send(Update::Reset(None, Vec::new())).await.is_err() {
                        return;
                    }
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

/// What the API server says about a request or in an event of a stream.
fn code(error: &watcher::Error) -> Option<u16> {
    use watcher::Error::{InitialListFailed, WatchError, WatchFailed, WatchStartFailed};
    match error {
        InitialListFailed(kube::Error::Api(status)) | WatchStartFailed(kube::Error::Api(status)) | WatchFailed(kube::Error::Api(status)) | WatchError(status) => Some(status.code),
        _ => None,
    }
}

fn describe(error: watcher::Error) -> String {
    use watcher::Error::{InitialListFailed, WatchFailed, WatchStartFailed};
    match error {
        InitialListFailed(e) | WatchStartFailed(e) | WatchFailed(e) => crate::Error::from(e).to_string(),
        other => other.to_string(),
    }
}

/// The open object. `None` means that it is deleted. Of several changes in a short time only the last one comes.
pub fn object(client: Client, resource: ApiResource, namespace: Option<String>, name: String) -> Subscription<Result<Option<Value>, String>> {
    subscribe(move |mut out| async move {
        let name = name.replace('\\', "\\\\").replace(',', "\\,").replace('=', "\\=");
        let config = watcher::Config::default().fields(&format!("metadata.name={name}"));
        let mut stream = relisting(api(&client, &resource, namespace.as_deref()), config).default_backoff().boxed();
        // The newest state, when it is not sent yet, and the earliest time to send it.
        let (mut newest, mut next_send) = (None, Instant::now());
        let mut is_listed = false;
        loop {
            let next = if newest.is_none() {
                stream.next().await
            } else {
                // `timeout_at` alone does not end when each event is ready at once.
                let is_due = Instant::now() >= next_send;
                match if is_due { None } else { tokio::time::timeout_at(next_send, stream.next()).await.ok() } {
                    Some(next) => next,
                    None => {
                        if let Some(state) = newest.take()
                            && out.send(Ok(state)).await.is_err()
                        {
                            return;
                        }
                        next_send = Instant::now() + BATCH;
                        continue;
                    }
                }
            };
            let state = match next {
                None => return,
                Some(Ok(Event::Init)) => {
                    is_listed = false;
                    continue;
                }
                Some(Ok(Event::InitDone)) if is_listed => continue,
                Some(Ok(Event::InitDone | Event::Delete(_))) => None,
                Some(Ok(Event::InitApply(object) | Event::Apply(object))) => {
                    is_listed = true;
                    let mut value = object.value;
                    // Items of a list come without these two.
                    if let Some(fields) = value.as_object_mut() {
                        fields.insert("apiVersion".into(), resource.api_version.clone().into());
                        fields.insert("kind".into(), resource.kind.clone().into());
                    }
                    Some(value)
                }
                Some(Err(error)) => {
                    // A state after an error would say that all is well.
                    if let Some(state) = newest.take()
                        && out.send(Ok(state)).await.is_err()
                    {
                        return;
                    }
                    if out.send(Err(describe(error))).await.is_err() {
                        return;
                    }
                    continue;
                }
            };
            newest = Some(state);
        }
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::connection::tests::server_with_status;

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

    fn refusal(code: u16) -> (u16, BoxStream<'static, kube::Result<String>>) {
        let status = json!({"kind": "Status", "apiVersion": "v1", "status": "Failure", "message": format!("no {code}"), "code": code});
        (code, futures::stream::iter([Ok(status.to_string())]).boxed())
    }

    fn answer(parts: Vec<String>) -> (u16, BoxStream<'static, kube::Result<String>>) {
        (200, futures::stream::iter(parts.into_iter().map(Ok)).chain(futures::stream::pending()).boxed())
    }

    fn pod_list(version: usize, pods: &[Value]) -> (u16, BoxStream<'static, kube::Result<String>>) {
        let list = json!({"apiVersion": "v1", "kind": "PodList", "metadata": {"resourceVersion": version.to_string()}, "items": pods});
        (200, futures::stream::iter([Ok(list.to_string())]).boxed())
    }

    #[test]
    fn a_refused_watch_goes_on_by_namespace() {
        // The user may list all pods, but may watch only the ones of `a`. The answer comes as a status or as an event.
        for as_event in [false, true] {
            RUNTIME.block_on(async {
                let client = server_with_status(move |url| match (url.contains("/namespaces/"), url.contains("watch=")) {
                    (false, false) => pod_list(1, &[pod("old", "a"), pod("old", "b")]),
                    (false, true) if as_event => answer(vec![format!("{}\n", json!({"type": "ERROR", "object": {"status": "Failure", "message": "no", "reason": "Forbidden", "code": 403}}))]),
                    (false, true) => refusal(403),
                    (true, false) => pod_list(2, &[pod("new", "a")]),
                    (true, true) => answer(Vec::new()),
                });
                let mut list = list(client, pods(), Query { fallback: vec!["a".into()], ..Query::default() });
                let (mut items, mut complete) = (Items::default(), 0);
                while let Ok(Some(update)) = tokio::time::timeout(Duration::from_secs(2), list.updates.next()).await {
                    complete += usize::from(matches!(update, Update::Complete));
                    items.apply(update).unwrap();
                    if complete == 2 {
                        break;
                    }
                }
                // The rows of `b` are gone, because nobody can keep them up to date.
                assert_eq!((complete, items.iter().map(|r| r.uid.to_string()).collect::<Vec<_>>()), (2, vec!["a-new".to_owned()]));
            });
        }
    }

    /// Refuses the version of the first list with HTTP 410.
    fn forgetful() -> Client {
        let lists = std::sync::atomic::AtomicUsize::new(0);
        server_with_status(move |url| {
            if !url.contains("watch=") {
                let n = lists.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                return pod_list(n, &[pod(&format!("p{n}"), "a")]);
            }
            if url.contains("resourceVersion=1") { refusal(410) } else { answer(Vec::new()) }
        })
    }

    #[test]
    fn an_old_version_starts_a_new_list() {
        RUNTIME.block_on(async {
            let mut list = list(forgetful(), pods(), Query::default());
            let mut items = Items::default();
            let new = async {
                while items.get("a-p2").is_none() {
                    // The text of the error is there until the new list comes.
                    let _ = items.apply(list.updates.next().await.unwrap());
                }
            };
            tokio::time::timeout(Duration::from_secs(10), new).await.unwrap();
            assert_eq!((items.len(), items.error()), (1, None));

            let mut open = object(forgetful(), pods().api.clone(), Some("a".into()), "p".into());
            let new = async { while !matches!(open.updates.next().await.unwrap(), Ok(Some(o)) if o.str("/metadata/uid") == "a-p2") {} };
            tokio::time::timeout(Duration::from_secs(10), new).await.unwrap();
        });
    }

    #[test]
    fn an_open_object_comes_at_once_and_then_not_too_often() {
        RUNTIME.block_on(async {
            // A hundred changes at once, then a deletion.
            let client = server_with_status(|url| {
                if !url.contains("watch=") {
                    return pod_list(1, &[pod("0", "a")]);
                }
                let event = |kind: &str, name: String| format!("{}\n", json!({"type": kind, "object": pod(&name, "a")}));
                answer((1..=100).map(|n| event("MODIFIED", n.to_string())).chain([event("DELETED", "100".into())]).collect())
            });
            let start = Instant::now();
            let mut open = object(client, pods().api.clone(), Some("a".into()), "0".into());
            assert!(matches!(open.updates.next().await, Some(Ok(Some(o))) if o.str("/metadata/name") == "0"));
            assert!(start.elapsed() < BATCH * 3, "{:?}", start.elapsed());
            let mut count = 0;
            while let Some(Ok(Some(_))) = open.updates.next().await {
                count += 1;
            }
            assert!(count < 10, "{count}");
        });
    }
}
