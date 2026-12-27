//! Follows lists and single objects of a cluster. A list keeps rows and drops the objects.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::channel::mpsc;
use futures::stream::BoxStream;
use futures::{SinkExt, StreamExt};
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

/// A list that keeps what `project` makes of each object.
pub fn follow<T: Item>(client: Client, kind: Arc<Kind>, query: Query, project: impl Fn(&Value) -> T + Send + 'static) -> Subscription<Update<T>> {
    subscribe(|mut out| async move {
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
        loop {
            let next = if changed.is_empty() && deleted.is_empty() {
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
                        rows.push(Arc::new(project(&object.value)));
                    }
                    continue;
                }
                Ok(Event::InitDone) => {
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
                Err(error) => Update::Failed(describe(error)),
            };
            first = false;
            if out.send(update).await.is_err() {
                return;
            }
        }
    })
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
