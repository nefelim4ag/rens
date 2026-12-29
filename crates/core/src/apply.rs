//! Objects from a text of the user: new ones, and changes of those that exist. The second is the server-side apply.

use kube::api::{ApiResource, GroupVersionKind, Patch, PatchParams, ValidationDirective};
use kube::core::Status;
use kube::discovery::{Scope, pinned_kind};
use kube::{Api, Client};
use serde_json::{Map, Value, json};

use crate::cluster::timed;
use crate::edit::for_apply;
use crate::json::Json;
use crate::watch::{Object, api};
use crate::{Error, Result};

/// The owner of the fields of an applied text.
const APPLIER: &str = "rens";
/// The owner of the fields of a new object. A save in the editor has the name `rens`, and an apply must not remove what it added.
const CREATOR: &str = "rens-create";
/// `kubectl apply` compares with this text.
const LAST_APPLIED: &str = "kubectl.kubernetes.io/last-applied-configuration";

/// One object of a text, and its place in the cluster.
#[derive(Clone)]
pub struct Wanted {
    client: Client,
    api: ApiResource,
    pub namespace: Option<String>,
    body: Value,
}

/// What an apply would do.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    /// `Null` for a new object.
    pub before: Value,
    pub after: Value,
    /// Fields that somebody else set to another value, with the name of the owner.
    pub taken: Vec<String>,
    /// Fields of the text before this one that are still in `after`, because the server did not say what they become.
    pub removed: Vec<String>,
    /// Why there is no `after`: a webhook of the cluster cannot make such a try.
    pub unknown: Option<String>,
}

fn is_named(status: &Status, reason: &str) -> bool {
    status.code == 409 && status.reason == reason
}

impl Wanted {
    /// Asks the cluster for the kind of `object`, so a kind that is new in the cluster is fine too.
    /// `namespace` is for an object without one.
    pub async fn find(client: &Client, namespace: &str, object: Value) -> Result<Self> {
        let (version, kind) = (object.str("/apiVersion").to_owned(), object.str("/kind").to_owned());
        if version.is_empty() || kind.is_empty() {
            return Err(Error::Invalid("The object needs an apiVersion and a kind.".into()));
        }
        let (group, number) = version.split_once('/').unwrap_or(("", &version));
        let found = timed(pinned_kind(client, &GroupVersionKind::gvk(group, number, &kind))).await;
        let (resource, abilities) = found.map_err(|e| match e {
            Error::Gone(_) => Error::Invalid(format!("The cluster has no kind {kind} in {version}.")),
            error => error,
        })?;
        let mut body = for_apply(object);
        let metadata = body.as_object_mut().map(|o| o.entry("metadata").or_insert_with(|| json!({})));
        let Some(metadata) = metadata.and_then(Value::as_object_mut) else { return Err(Error::Invalid(format!("The metadata of the {kind} is not a map."))) };
        // A copy of an object has these, and they belong to the first one.
        for field in ["uid", "creationTimestamp", "generation", "managedFields", "selfLink"] {
            metadata.shift_remove(field);
        }
        let own = metadata.shift_remove("namespace").and_then(|n| n.as_str().map(str::to_owned)).filter(|n| !n.is_empty());
        let namespace = (abilities.scope == Scope::Namespaced).then(|| own.unwrap_or_else(|| namespace.to_owned()));
        metadata.extend(namespace.iter().map(|n| ("namespace".to_owned(), n.as_str().into())));
        Ok(Self { client: client.clone(), api: resource, namespace, body })
    }

    /// `Deployment demo/web`
    pub fn title(&self) -> String {
        let name = [self.namespace.as_deref().unwrap_or_default(), self.name()];
        format!("{} {}", self.api.kind, name.into_iter().filter(|n| !n.is_empty()).collect::<Vec<_>>().join("/"))
    }

    /// Empty when the server makes the name.
    fn name(&self) -> &str {
        self.body.str("/metadata/name")
    }

    fn objects(&self) -> Api<Object> {
        api(&self.client, &self.api, self.namespace.as_deref())
    }

    /// Makes a new object. It is a conflict when the object exists already.
    pub async fn create(&self) -> Result<Value> {
        self.post(&self.body, false).await
    }

    async fn post(&self, body: &Value, dry_run: bool) -> Result<Value> {
        let url = format!("{}?fieldManager={CREATOR}&fieldValidation=Strict{}", self.objects().resource_url(), if dry_run { "&dryRun=All" } else { "" });
        let body = serde_json::to_vec(body).map_err(|e| Error::Invalid(e.to_string()))?;
        let request = http::Request::post(url).header(http::header::CONTENT_TYPE, "application/json").body(body);
        let request = request.map_err(|e| Error::Invalid(e.to_string()))?;
        let answer = async {
            match self.client.request::<Value>(request).await {
                Err(kube::Error::Api(status)) if is_named(&status, "AlreadyExists") => Ok(Err(Error::Conflict(status.message.clone()))),
                answer => answer.map(Ok),
            }
        };
        timed(answer).await?
    }

    async fn now(&self) -> Result<Option<Value>> {
        if self.name().is_empty() {
            return Ok(None);
        }
        Ok(timed(self.objects().get_opt(self.name())).await?.map(|object| object.value))
    }

    /// The server makes all its checks and says what comes out, but it keeps nothing.
    pub async fn plan(&self) -> Result<Plan> {
        let Some(before) = self.now().await? else {
            return Ok(Plan { after: self.post(&self.body, true).await?, ..Plan::default() });
        };
        let body = body_for(&self.body, &before);
        let tried = async {
            Ok::<_, Error>(match self.patch(&body, true, false).await? {
                Ok(after) => (after, Vec::new()),
                Err(causes) => (self.patch(&body, true, true).await?.map_err(|_| Error::Conflict("The object changes at this moment.".into()))?, causes),
            })
        };
        let (mut after, causes) = match tried.await {
            Err(error) if error.to_string().contains("does not support dry run") => return Ok(Plan { before, unknown: Some(error.to_string()), ..Plan::default() }),
            answer => answer?,
        };
        // Nobody else uses these names. They come from the text before this one.
        let old: Vec<_> = adopted(&before).iter().map(|e| format!("\"{}\"", e.str("/manager"))).collect();
        let taken = causes.into_iter().filter(|cause| !old.iter().any(|name| cause.contains(name))).collect();
        // A try cannot remove the fields of the older text, because Rens does not own them yet.
        let mut removed = removed(&before, &after);
        if !removed.is_empty()
            && let Ok(new) = self.post(&self.with_other_name(), true).await
        {
            std::mem::take(&mut removed).iter().for_each(|place| settle(&mut after, &new, place));
        }
        let removed = removed.iter().map(|place| place.iter().map(|key| name_of(key)).collect::<Vec<_>>().join(".")).collect();
        Ok(Plan { taken, removed, before, after, unknown: None })
    }

    /// For a try that shows which values the server itself gives to fields that the text does not have.
    fn with_other_name(&self) -> Value {
        let mut body = self.body.clone();
        if let Some(metadata) = body.get_mut("metadata").and_then(Value::as_object_mut) {
            metadata.shift_remove("name");
            metadata.insert("generateName".into(), "rens-".into());
        }
        body
    }

    /// Changes the object to the text. The text also wins where somebody else owns a field, so show the plan first.
    /// `seen` is the object `before` in that plan. It is a conflict when the object is different now, because the user did not see that.
    pub async fn apply(&self, seen: &Value) -> Result<Value> {
        if seen.is_null() {
            return self.create().await;
        }
        for _ in 0..5 {
            let Some(mut now) = self.now().await? else { return Err(Error::Gone(format!("{} was deleted.", self.title()))) };
            if now.str("/metadata/uid") != seen.str("/metadata/uid") {
                return Err(Error::Conflict(format!("{} is another object now. The one that you saw was deleted.", self.title())));
            }
            if content(&now) != content(seen) {
                return Err(Error::Conflict(format!("{} is not as you saw it any more.", self.title())));
            }
            if let Some(patch) = adopt(&now) {
                let patch = Patch::<Value>::Json(serde_json::from_value(patch).map_err(|e| Error::Invalid(e.to_string()))?);
                let params = PatchParams { field_manager: Some(APPLIER.into()), ..PatchParams::default() };
                let objects = self.objects();
                let request = async {
                    match objects.patch(self.name(), &params, &patch).await {
                        // The object is newer now.
                        Err(kube::Error::Api(status)) if status.code == 409 => Ok(None),
                        answer => answer.map(Some),
                    }
                };
                let Some(adopted) = timed(request).await? else { continue };
                now = adopted.value;
            }
            let mut body = body_for(&self.body, &now);
            if let Some(metadata) = body.get_mut("metadata").and_then(Value::as_object_mut) {
                // The server refuses this when the object is newer. Then the next round compares again.
                metadata.insert("resourceVersion".into(), now.at("/metadata/resourceVersion").clone());
            }
            if let Ok(after) = self.patch(&body, false, true).await? {
                return Ok(after);
            }
        }
        Err(Error::Conflict(format!("{} changes all the time, so Rens could not apply the text.", self.title())))
    }

    /// The inner error has the fields that belong to somebody else.
    async fn patch(&self, body: &Value, dry_run: bool, force: bool) -> Result<std::result::Result<Value, Vec<String>>> {
        let params = PatchParams { dry_run, force, field_manager: Some(APPLIER.into()), field_validation: Some(ValidationDirective::Strict) };
        let (objects, patch) = (self.objects(), Patch::Apply(body));
        let request = async {
            match objects.patch(self.name(), &params, &patch).await {
                Err(kube::Error::Api(status)) if is_named(&status, "Conflict") => {
                    let causes = status.details.iter().flat_map(|d| &d.causes);
                    Ok(Err(causes.map(|c| format!("{} ({})", c.field.trim_start_matches('.'), c.message)).collect()))
                }
                answer => answer.map(|object| Ok(object.value)),
            }
        };
        timed(request).await
    }
}

/// The object without what the cluster itself changes all the time.
fn content(object: &Value) -> Value {
    let mut object = object.clone();
    if let Some(fields) = object.as_object_mut() {
        fields.shift_remove("status");
    }
    if let Some(metadata) = object.get_mut("metadata").and_then(Value::as_object_mut) {
        for field in ["managedFields", "resourceVersion", "generation"] {
            metadata.shift_remove(field);
        }
    }
    object
}

/// The text for the object of now.
fn body_for(text: &Value, now: &Value) -> Value {
    let mut body = text.clone();
    // Without its last text, `kubectl apply` would later keep fields that the user removed.
    let last = now.at("/metadata/annotations").get(LAST_APPLIED).map(|_| format!("{text}\n"));
    if let Some(metadata) = body.get_mut("metadata").and_then(Value::as_object_mut) {
        // The server refuses this for another object with the same name.
        metadata.insert("uid".into(), now.at("/metadata/uid").clone());
        if let Some(last) = last {
            let annotations = metadata.entry("annotations").or_insert_with(|| json!({}));
            if annotations.is_null() {
                *annotations = json!({});
            }
            if let Some(annotations) = annotations.as_object_mut() {
                annotations.insert(LAST_APPLIED.into(), last.into());
            }
        }
    }
    body
}

/// Whose fields come from an older text: the ones of `kubectl apply`, of `kubectl create --save-config` and of a new object from Rens.
fn adopted(object: &Value) -> Vec<&Value> {
    let has_last = |entry: &Value| entry.at("/fieldsV1/f:metadata/f:annotations").get(format!("f:{LAST_APPLIED}")).is_some();
    let is_old = |entry: &&Value| entry.str("/operation") == "Update" && entry.str("/subresource").is_empty() && (entry.str("/manager") == CREATOR || has_last(entry));
    let entries = object.list("/metadata/managedFields");
    // The names of fields can be different in another version of the API.
    let version = own(object).or_else(|| entries.iter().find(is_old)).map(|e| e.str("/apiVersion"));
    entries.iter().filter(is_old).filter(|e| Some(e.str("/apiVersion")) == version).collect()
}

fn own(object: &Value) -> Option<&Value> {
    object.list("/metadata/managedFields").iter().find(|e| e.str("/manager") == APPLIER && e.str("/operation") == "Apply" && e.str("/subresource").is_empty())
}

/// A patch that makes Rens the owner of the fields of older texts. An apply removes only fields that its own last text had.
fn adopt(object: &Value) -> Option<Value> {
    let old = adopted(object);
    let first = *old.first()?;
    let own = own(object);
    let mut fields = Map::new();
    for entry in old.iter().copied().chain(own) {
        unite(&mut fields, entry.at("/fieldsV1"));
    }
    let mut entries: Vec<_> = object.list("/metadata/managedFields").iter().filter(|e| Some(*e) != own && !old.contains(e)).cloned().collect();
    let base = own.unwrap_or(first);
    entries.push(json!({"manager": APPLIER, "operation": "Apply", "apiVersion": base.at("/apiVersion"), "time": base.at("/time"), "fieldsType": "FieldsV1", "fieldsV1": fields}));
    Some(json!([
        {"op": "replace", "path": "/metadata/managedFields", "value": entries},
        // The server refuses this when the object is newer.
        {"op": "replace", "path": "/metadata/resourceVersion", "value": object.at("/metadata/resourceVersion")},
    ]))
}

/// Adds the names of `more`. A set of fields is a map of maps.
fn unite(fields: &mut Map<String, Value>, more: &Value) {
    for (key, value) in more.as_object().into_iter().flatten() {
        if let Some(inner) = fields.entry(key.clone()).or_insert_with(|| json!({})).as_object_mut() {
            unite(inner, value);
        }
    }
}

/// The places of older texts that nobody has in `after`.
fn removed(before: &Value, after: &Value) -> Vec<Vec<String>> {
    let old = adopted(before);
    let mut gone = Map::new();
    old.iter().for_each(|entry| unite(&mut gone, entry.at("/fieldsV1")));
    let mut kept = Map::new();
    let is_old = |entry: &Value| old.iter().any(|o| ["/manager", "/operation", "/apiVersion", "/subresource"].iter().all(|field| o.at(field) == entry.at(field)));
    after.list("/metadata/managedFields").iter().filter(|e| !is_old(e)).for_each(|e| unite(&mut kept, e.at("/fieldsV1")));
    let mut out = Vec::new();
    missing(&gone, &kept, &mut Vec::new(), &mut out);
    out
}

fn missing(old: &Map<String, Value>, kept: &Map<String, Value>, place: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
    for (key, inner) in old.iter().filter(|(key, _)| *key != ".") {
        place.push(key.clone());
        match (inner.as_object(), kept.get(key).and_then(Value::as_object)) {
            (_, None) => out.push(place.clone()),
            (Some(inner), Some(kept)) => missing(inner, kept, place, out),
            _ => {}
        }
        place.pop();
    }
}

/// `f:name` is a field, `k:{"name":"web"}` is an item of a list and `v:"text"` is a value in a set.
fn name_of(key: &str) -> &str {
    key.split_once(':').map_or(key, |(_, name)| name)
}

/// The index of the item that a key of a set of fields means.
fn item(list: &[Value], key: &str) -> Option<usize> {
    let wanted: Value = serde_json::from_str(name_of(key)).ok()?;
    list.iter().position(|item| match (key.starts_with("k:"), wanted.as_object()) {
        (true, Some(wanted)) => wanted.iter().all(|(name, value)| item.get(name) == Some(value)),
        _ => *item == wanted,
    })
}

/// Gives this place in `object` the value that it has in `new`, or removes it.
fn settle(object: &mut Value, new: &Value, place: &[String]) {
    let Some((key, rest)) = place.split_first() else { return };
    let next = match new {
        Value::Array(list) => item(list, key).and_then(|ix| list.get(ix)),
        new => new.get(name_of(key)),
    };
    match object {
        Value::Object(fields) => match (rest.is_empty(), next) {
            (true, Some(value)) => _ = fields.insert(name_of(key).into(), value.clone()),
            (true, None) => _ = fields.shift_remove(name_of(key)),
            (false, next) => {
                if let Some(inner) = fields.get_mut(name_of(key)) {
                    settle(inner, next.unwrap_or(&Value::Null), rest);
                }
            }
        },
        Value::Array(list) => {
            let Some(ix) = item(list, key) else { return };
            match (rest.is_empty(), next) {
                (true, None) => _ = list.remove(ix),
                (_, next) => {
                    if let Some(inner) = list.get_mut(ix) {
                        if rest.is_empty() { next.into_iter().for_each(|value| *inner = value.clone()) } else { settle(inner, next.unwrap_or(&Value::Null), rest) }
                    }
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::cluster::RUNTIME;
    use crate::kinds::KINDS;

    /// Applies a text to the object `now` that the user saw as `seen`. Returns the answer and the bodies of the patches. The server refuses the first `refusals` patches.
    fn applied(seen: &Value, now: &Value, refusals: usize) -> (Result<Value>, Vec<Value>) {
        let patches = Arc::new(Mutex::new(Vec::new()));
        let (sent, object) = (patches.clone(), now.clone());
        let service = tower::service_fn(move |request: http::Request<kube::client::Body>| {
            let (sent, object) = (sent.clone(), object.clone());
            async move {
                let is_patch = request.method() == http::Method::PATCH;
                let body = request.into_body().collect_bytes().await.unwrap();
                let mut refused = false;
                if is_patch {
                    let mut sent = sent.lock().unwrap();
                    sent.push(serde_json::from_slice(&body).unwrap());
                    refused = sent.len() <= refusals;
                }
                let status = json!({"kind": "Status", "apiVersion": "v1", "status": "Failure", "reason": "Conflict", "message": "newer", "code": 409});
                let (code, answer) = if refused { (409, status) } else { (200, object) };
                Ok::<_, std::convert::Infallible>(http::Response::builder().status(code).body(kube::client::Body::from(answer.to_string().into_bytes())).unwrap())
            }
        });
        let _context = RUNTIME.enter();
        let api = KINDS.iter().find(|k| k.api.kind == "ConfigMap").unwrap().api.clone();
        let body = json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "a", "namespace": "demo"}, "data": {"k": "mine"}});
        let wanted = Wanted { client: Client::new(service, "demo"), api, namespace: Some("demo".into()), body };
        let answer = RUNTIME.block_on(wanted.apply(seen));
        let patches = patches.lock().unwrap().clone();
        (answer, patches)
    }

    #[test]
    fn an_apply_keeps_a_change_that_the_user_did_not_see() {
        let object = |version: &str, value: &str, status: &str| json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "a", "namespace": "demo", "uid": "u", "resourceVersion": version, "managedFields": [{"manager": version}]}, "data": {"k": value}, "status": status});
        let seen = object("1", "old", "x");
        let (answer, patches) = applied(&seen, &object("2", "theirs", "x"), 0);
        assert!(matches!(answer, Err(Error::Conflict(_))) && patches.is_empty());
        // A new status is no reason to ask again. The server gets the version that Rens compared.
        let (answer, patches) = applied(&seen, &object("2", "old", "y"), 1);
        assert!(answer.is_ok());
        assert_eq!(patches.iter().map(|body| body.str("/metadata/resourceVersion")).collect::<Vec<_>>(), ["2", "2"]);
    }

    fn entry(manager: &str, operation: &str, fields: Value) -> Value {
        json!({"manager": manager, "operation": operation, "apiVersion": "v1", "fieldsV1": fields})
    }

    #[test]
    fn older_texts_get_one_owner() {
        let last = json!({"f:metadata": {"f:annotations": {format!("f:{LAST_APPLIED}"): {}}}, "f:data": {"f:a": {}}});
        let object = |entries: Value| json!({"metadata": {"resourceVersion": "7", "managedFields": entries}});
        let edit = entry("rens", "Update", json!({"f:data": {"f:edit": {}}}));
        let mut status = entry(CREATOR, "Update", json!({}));
        status["subresource"] = "status".into();
        let before = object(json!([entry("kubectl-client-side-apply", "Update", last), edit, entry(CREATOR, "Update", json!({"f:data": {"f:b": {}}})), status, entry("rens", "Apply", json!({"f:data": {"f:c": {}}}))]));
        let patch = adopt(&before).unwrap();
        let entries = patch[0]["value"].as_array().unwrap();
        // A save in the editor and a subresource keep their owners.
        assert_eq!((entries.len(), &entries[0], &entries[1]), (3, &edit, &status));
        assert_eq!((&entries[2]["manager"], &entries[2]["operation"]), (&json!("rens"), &json!("Apply")));
        assert_eq!(entries[2]["fieldsV1"]["f:data"], json!({"f:a": {}, "f:b": {}, "f:c": {}}));
        assert_eq!(patch[1]["value"], "7");
        assert!(adopt(&object(json!([edit]))).is_none() && adopt(&json!({})).is_none());

        let after = object(json!([edit, entry(CREATOR, "Update", json!({"f:data": {"f:b": {}}})), entry("rens", "Apply", json!({"f:data": {"f:a": {}}}))]));
        assert_eq!(removed(&before, &after), [vec!["f:metadata".to_owned()], vec!["f:data".into(), "f:b".into()]]);
    }

    #[test]
    fn a_removed_field_gets_the_value_of_the_server() {
        let mut object = json!({"labels": {"old": "1"}, "policy": "Never", "list": [{"name": "a", "x": 1}, {"name": "b"}], "set": ["p", "q"]});
        let new = json!({"policy": "Always", "list": [{"name": "a", "x": 2}], "set": ["p"]});
        for place in [vec!["f:labels", "f:old"], vec!["f:policy"], vec!["f:list", "k:{\"name\":\"a\"}", "f:x"], vec!["f:list", "k:{\"name\":\"b\"}"], vec!["f:set", "v:\"q\""], vec!["f:no", "f:x"], vec!["f:list", "k:wrong"]] {
            settle(&mut object, &new, &place.into_iter().map(str::to_owned).collect::<Vec<_>>());
        }
        assert_eq!(object, json!({"labels": {}, "policy": "Always", "list": [{"name": "a", "x": 2}], "set": ["p"]}));
    }

    #[test]
    fn the_last_text_of_kubectl_stays_new() {
        let text = json!({"metadata": {"name": "a", "annotations": null}, "data": {}});
        let now = json!({"metadata": {"uid": "u", "annotations": {LAST_APPLIED: "old"}}});
        let body = body_for(&text, &now);
        assert_eq!((&body["metadata"]["uid"], &body["metadata"]["annotations"][LAST_APPLIED]), (&json!("u"), &json!(format!("{text}\n"))));
        assert_eq!(body_for(&text, &json!({"metadata": {"uid": "u"}}))["metadata"]["annotations"], Value::Null);
    }
}
