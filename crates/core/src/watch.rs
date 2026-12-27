//! Follows lists and single objects of a cluster. A list keeps rows and drops the objects.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::channel::mpsc;
use futures::stream::BoxStream;
use futures::{FutureExt, SinkExt, StreamExt};
use kube::api::{ApiResource, ObjectMeta};
use kube::runtime::watcher::{self, Event};
use kube::runtime::{WatchStreamExt, watcher as start};
use kube::{Api, Client, Resource};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::cluster::RUNTIME;
use crate::json::Json;
use crate::kinds::Kind;
use crate::model::Row;

/// An object as it came, with the few fields that the watcher reads.
#[derive(Clone, Debug)]
pub struct Object {
    meta: ObjectMeta,
    pub value: Value,
}

impl<'de> Deserialize<'de> for Object {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut value = Value::deserialize(deserializer)?;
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

impl Serialize for Object {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.value.serialize(serializer)
    }
}

impl Resource for Object {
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
    /// The watcher tries again by itself.
    Failed(String),
}

/// The state of a list after its updates.
pub struct Items<T>(HashMap<Arc<str>, Arc<T>>);

impl<T> Default for Items<T> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<T: Item> Items<T> {
    /// A failed update changes nothing and gives its text back.
    pub fn apply(&mut self, update: Update<T>) -> Result<(), String> {
        let (rows, deleted) = match update {
            Update::Reset(scope, rows) => {
                self.0.retain(|_, row| scope.is_some() && row.namespace() != scope.as_ref());
                (rows, Vec::new())
            }
            Update::Change(rows, deleted) => (rows, deleted),
            Update::Failed(text) => return Err(text),
        };
        for uid in deleted {
            self.0.remove(&uid);
        }
        self.0.extend(rows.into_iter().map(|row| (row.uid().clone(), row)));
        Ok(())
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<T>> {
        self.0.values()
    }

    pub fn get(&self, uid: &str) -> Option<&Arc<T>> {
        self.0.get(uid)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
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
type Events = BoxStream<'static, (Scope, Result<Event<Object>, watcher::Error>)>;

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
    start(api(client, &kind.api, namespace), config).default_backoff().map(move |e| (scope.clone(), e)).boxed()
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
    let namespaces = if query.namespaces.is_empty() { query.fallback.len() } else { query.namespaces.len() };
    let mut list = list(client, kind, query);
    let all = async {
        let (mut items, mut lists) = (Items::default(), 0);
        while let Some(update) = list.updates.next().await {
            lists += match &update {
                Update::Reset(None, _) => namespaces.max(1),
                Update::Reset(..) => 1,
                _ => 0,
            };
            items.apply(update).ok()?;
            if lists >= namespaces.max(1) {
                return Some(items.0.into_values().collect());
            }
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

    /// `None` when the kept list does not have all of `namespaces`.
    pub fn get(&self, table: &str, namespaces: &[String]) -> Option<Vec<Arc<Row>>> {
        let list = self.0.iter().find(|list| list.table == table)?;
        let complete = list.namespaces.is_empty() || !namespaces.is_empty() && namespaces.iter().all(|n| list.namespaces.contains(n));
        let wanted = |row: &&Arc<Row>| namespaces.is_empty() || row.namespace.as_deref().is_some_and(|own| namespaces.iter().any(|n| n == own));
        complete.then(|| list.rows.iter().filter(wanted).cloned().collect())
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
        // Rows of a namespace whose list is not complete yet.
        let mut lists: Vec<(Scope, Vec<Arc<T>>)> = Vec::new();
        let (mut changed, mut deleted) = (Vec::<Arc<T>>::new(), Vec::<Arc<str>>::new());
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
                match tokio::time::timeout(BATCH, stream.next()).await {
                    Ok(next) if changed.len() + deleted.len() < 1000 => next,
                    // The time is over, or there is enough for one update.
                    result => {
                        let update = Update::Change(std::mem::take(&mut changed), std::mem::take(&mut deleted));
                        if out.send(update).await.is_err() {
                            return;
                        }
                        match result {
                            Ok(next) => next,
                            Err(_) => continue,
                        }
                    }
                }
            };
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
                    page.retain(|row| scope.is_some() && row.namespace() != scope.as_ref());
                    let rows = lists.iter().position(|(s, _)| *s == scope).map(|i| lists.swap_remove(i).1).unwrap_or_default();
                    Update::Reset(scope, rows)
                }
                Ok(Event::Apply(object)) => {
                    let row = Arc::new(project(&object.value));
                    changed.retain(|r| r.uid() != row.uid());
                    deleted.retain(|uid| uid != row.uid());
                    changed.push(row);
                    continue;
                }
                Ok(Event::Delete(object)) => {
                    let uid: Arc<str> = object.value.str("/metadata/uid").into();
                    changed.retain(|r| *r.uid() != uid);
                    deleted.push(uid);
                    continue;
                }
                Err(error) if first && whole && kind.namespaced && !query.fallback.is_empty() && forbidden(&error) => {
                    stream = per_namespace(&query.fallback);
                    first = false;
                    continue;
                }
                // The app says itself that the connection is lost. The rows stay, and the watcher goes on later.
                Err(error) if !first && lost(&error) => continue,
                Err(error) => Update::Failed(describe(error)),
            };
            first = false;
            if out.send(update).await.is_err() {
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
        // The oldest list goes first, and the newest one stays at any size.
        kept.put("jobs".into(), Vec::new(), rows(KEPT_ROWS - 1, "a"));
        assert!(!kept.has("pods") && kept.has("jobs"));
        kept.put("events".into(), Vec::new(), rows(KEPT_ROWS + 1, "a"));
        assert!(!kept.has("jobs") && kept.has("events"));
    }
}
