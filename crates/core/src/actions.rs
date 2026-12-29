//! Changes to objects of a cluster. Each one is what Freelens sends for the same menu item.

use std::time::Duration;

use kube::api::{ApiResource, PartialObjectMeta, DeleteParams, ListParams, Patch, PatchParams, PostParams, Preconditions, ValidationDirective};
use kube::{Api, Client};
use serde_json::{Value, json};
use tracing::warn;

use crate::cluster::{RUNTIME, timed};
use crate::edit::{self, Save};
use crate::json::Json;
use crate::watch::{Object, Query, api, with_name};
use crate::{Error, Result};

/// One object of the cluster.
#[derive(Clone)]
pub struct Target {
    pub client: Client,
    pub api: ApiResource,
    pub namespace: Option<String>,
    pub name: String,
    /// The object that the user saw. Another object can have its name now. `None` means any object with the name.
    pub uid: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delete {
    Normal,
    /// Without a grace period.
    Force,
    /// Removes the finalizers of an object that already waits for them.
    Finalize,
}

impl Delete {
    pub fn title(self) -> &'static str {
        match self {
            Self::Normal => "Delete",
            Self::Force => "Force Delete",
            Self::Finalize => "Force Finalize",
        }
    }

    /// The ways to delete an object in its present state.
    pub fn modes(object: &Value) -> &'static [Self] {
        let deleting = object.has("/metadata/deletionTimestamp");
        if deleting && !object.list("/metadata/finalizers").is_empty() {
            return &[Self::Finalize];
        }
        let phase = object.str("/status/phase");
        if object.str("/kind") != "Pod" || ["Succeeded", "Failed", "Unknown"].contains(&phase) {
            return &[Self::Normal];
        }
        if !deleting {
            let grace = object.at("/spec/terminationGracePeriodSeconds").as_i64().unwrap_or(30);
            return if grace > 0 { &[Self::Normal, Self::Force] } else { &[Self::Normal] };
        }
        let alive = |s: &Value| s.has("/state/running") || s.has("/state/waiting");
        if phase == "Running" || object.list("/status/containerStatuses").iter().any(alive) { &[Self::Force] } else { &[Self::Normal] }
    }
}

impl Target {
    fn api(&self) -> Api<Object> {
        api(&self.client, &self.api, self.namespace.as_deref())
    }

    async fn find(&self) -> Option<Value> {
        let list = timed(self.api().list(&ListParams::default().fields(&with_name(&self.name)))).await.ok()?;
        let mut object = list.items.into_iter().next()?.value;
        // Items of a list come without these two.
        let fields = object.as_object_mut()?;
        fields.insert("apiVersion".into(), self.api.api_version.clone().into());
        fields.insert("kind".into(), self.api.kind.clone().into());
        Some(object)
    }

    pub async fn get(&self) -> Result<Value> {
        let object = match timed(self.api().get(&self.name)).await {
            // A role can allow only the list.
            Err(error @ Error::Forbidden(_)) => self.find().await.ok_or(error)?,
            object => object?.value,
        };
        if self.uid.as_deref().is_some_and(|uid| uid != object.str("/metadata/uid")) {
            return Err(Error::Conflict(format!("{} {} is another object now. The one that you chose was deleted.", self.api.kind, self.name)));
        }
        Ok(object)
    }

    /// The object without the values of a secret. Their names stay.
    pub async fn get_without_secrets(&self) -> Result<Value> {
        let mut object = self.get().await?;
        if self.api.kind == "Secret" {
            for field in ["data", "stringData"] {
                if let Some(values) = object.get_mut(field).and_then(Value::as_object_mut) {
                    values.values_mut().for_each(|v| *v = Value::Null);
                }
            }
            // `kubectl apply` keeps a copy of the values here.
            if let Some(metadata) = object.get_mut("metadata").and_then(Value::as_object_mut) {
                metadata.remove("annotations");
            }
        }
        Ok(object)
    }

    /// `body` with the uid of the object. A uid cannot change, so the API server refuses the patch for another object with the same name.
    fn own(&self, mut body: Value) -> Value {
        if let (Some(uid), Some(fields)) = (&self.uid, body.as_object_mut())
            && let Some(metadata) = fields.entry("metadata").or_insert_with(|| json!({})).as_object_mut()
        {
            metadata.insert("uid".into(), uid.as_str().into());
        }
        body
    }

    async fn patch(&self, patch: Patch<Value>) -> Result<()> {
        let patch = match patch {
            Patch::Merge(body) => Patch::Merge(self.own(body)),
            Patch::Strategic(body) => Patch::Strategic(self.own(body)),
            other => other,
        };
        timed(self.api().patch(&self.name, &PatchParams::default(), &patch)).await.map(drop)
    }

    pub async fn delete(&self, how: Delete) -> Result<()> {
        let mut params = DeleteParams { preconditions: self.uid.clone().map(|uid| Preconditions { uid: Some(uid), resource_version: None }), ..DeleteParams::background() };
        match how {
            Delete::Normal => {}
            Delete::Force => params.grace_period_seconds = Some(0),
            Delete::Finalize => return self.patch(Patch::Merge(json!({"metadata": {"finalizers": []}}))).await,
        }
        timed(self.api().delete(&self.name, &params)).await.map(drop)
    }

    pub async fn replicas(&self) -> Result<i32> {
        Ok(timed(self.api().get_scale(&self.name)).await?.spec.and_then(|s| s.replicas).unwrap_or_default())
    }

    pub async fn scale(&self, replicas: i32) -> Result<()> {
        let patch = Patch::Merge(self.own(json!({"spec": {"replicas": replicas}})));
        timed(self.api().patch_scale(&self.name, &PatchParams::default(), &patch)).await.map(drop)
    }

    pub async fn restart(&self) -> Result<()> {
        let now = jiff::Timestamp::now().to_string();
        self.patch(Patch::Strategic(json!({"spec": {"template": {"metadata": {"annotations": {"kubectl.kubernetes.io/restartedAt": now}}}}}))).await
    }

    pub async fn suspend(&self, suspend: bool) -> Result<()> {
        self.patch(Patch::Strategic(json!({"spec": {"suspend": suspend}}))).await
    }

    /// Only one ingress class can be the default one. The new one comes first, because a failure must not leave the cluster without any.
    pub async fn make_default_ingress_class(&self) -> Result<()> {
        const DEFAULT: &str = "ingressclass.kubernetes.io/is-default-class";
        let mark = |on: bool| Patch::Merge(json!({"metadata": {"annotations": {DEFAULT: on.to_string()}}}));
        self.patch(mark(true)).await?;
        for class in timed(self.api().list(&ListParams::default())).await?.items {
            let (name, annotations) = (class.value.str("/metadata/name"), class.value.at("/metadata/annotations"));
            if name != self.name && annotations.get(DEFAULT).and_then(Value::as_str) == Some("true") {
                let uid = Some(class.value.str("/metadata/uid").to_owned()).filter(|uid| !uid.is_empty());
                Self { name: name.to_owned(), uid, ..self.clone() }.patch(mark(false)).await?;
            }
        }
        Ok(())
    }

    /// A kubeconfig that signs in as this service account. It needs a token secret, which new clusters do not make on their own.
    pub async fn kubeconfig(&self, context: &str, server: &str) -> Result<String> {
        let resource = ApiResource { group: String::new(), version: "v1".into(), api_version: "v1".into(), kind: "Secret".into(), plural: "secrets".into() };
        let secrets = timed(api(&self.client, &resource, self.namespace.as_deref()).list(&ListParams::default().fields("type=kubernetes.io/service-account-token"))).await?;
        let own = |s: &&Object| s.value.str("/metadata/annotations/kubernetes.io~1service-account.name") == self.name;
        let secret = secrets.items.iter().find(own).ok_or_else(|| Error::Invalid(format!("The service account {} has no secret with a token.", self.name)))?;
        account_config(&secret.value, &self.name, context, server)
    }

    pub async fn cordon(&self, unschedulable: bool) -> Result<()> {
        self.patch(Patch::Merge(json!({"spec": {"unschedulable": unschedulable}}))).await
    }

    /// Makes a job of a cron job now.
    pub async fn trigger(&self, job: &str) -> Result<()> {
        let object = job_of(&self.get().await?, job)?;
        let resource = ApiResource { group: "batch".into(), version: "v1".into(), api_version: "batch/v1".into(), kind: "Job".into(), plural: "jobs".into() };
        create(&api(&self.client, &resource, self.namespace.as_deref()), object).await
    }

    /// The object in the version that its annotation asks for, and the target to save it to.
    pub async fn for_edit(mut self) -> Result<(Self, Value)> {
        let object = self.get().await?;
        let wanted = object.str(&format!("/metadata/annotations/{}", crate::edit::VERSION_ANNOTATION.replace('/', "~1"))).to_owned();
        if wanted.is_empty() || wanted == self.api.version {
            return Ok((self, object));
        }
        self.api.api_version = if self.api.group.is_empty() { wanted.clone() } else { format!("{}/{wanted}", self.api.group) };
        self.api.version = wanted;
        let object = self.get().await?;
        Ok((self, object))
    }

    /// Changes values of a secret or of a config map: the key, the value that the user saw and the new one. `None` is a key that was not there. The other keys stay as they are.
    pub async fn set_data(&self, values: &[(String, Option<String>, String)]) -> Result<()> {
        let is_secret = self.api.kind == "Secret";
        let data: serde_json::Map<_, _> = values.iter().map(|(k, _, v)| (k.clone(), Value::from(v.as_str()))).collect();
        let value_of = |now: &Value, key: &str| {
            let value = now.at("/data").get(key).and_then(Value::as_str)?;
            Some(if is_secret { crate::details::decode(value).unwrap_or_else(|| value.to_owned()) } else { value.to_owned() })
        };
        let make = |now: &Value| {
            let other = values.iter().find(|(key, seen, _)| value_of(now, key) != *seen);
            if let Some((key, ..)) = other {
                return Err(Error::Conflict(format!("The value {key} changed in the cluster after you opened it. Rens did not save your text.")));
            }
            Ok((None, Patch::Merge(json!({"metadata": {"resourceVersion": now.at("/metadata/resourceVersion")}, if is_secret { "stringData" } else { "data" }: data}))))
        };
        self.change(make, |now| values.iter().all(|(key, _, new)| value_of(now, key).as_ref() == Some(new))).await.map(drop)
    }

    /// Sends the patch that `make` gives for the object of now. The patch must have the version of that object.
    /// The status of an object changes often, so a patch for an old version goes out again with the newer one. No other error has a second try.
    /// Returns the object after the change.
    async fn change(&self, make: impl Fn(&Value) -> Result<(Option<&'static str>, Patch<Value>)>, is_done: impl Fn(&Value) -> bool) -> Result<Value> {
        let mut refused = String::new();
        for _ in 0..10 {
            let now = self.get().await?;
            // The answer to an earlier try of the user can be lost.
            if is_done(&now) {
                return Ok(now);
            }
            let (part, patch) = make(&now)?;
            let lost = match tokio::time::timeout(Duration::from_secs(30), self.send(part, &patch, false)).await {
                Ok(Ok(object)) => return Ok(object.value),
                Ok(Err(kube::Error::Api(status))) if status.code == 409 => {
                    refused = status.message;
                    // Two writers with the same rhythm would meet again.
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    continue;
                }
                Ok(Err(kube::Error::Api(status))) if (400..500).contains(&status.code) => return Err(kube::Error::Api(status).into()),
                Ok(Err(error @ kube::Error::Api(_))) => format!("the API server had an error: {}", Error::from(error)),
                Ok(Err(error)) => format!("the answer was lost: {}", Error::from(error)),
                Err(_) => "the API server did not answer in 30 s".to_owned(),
            };
            // The server can have done its work before the answer was lost.
            if let Ok(now) = self.get().await
                && is_done(&now)
            {
                return Ok(now);
            }
            return Err(Error::Kube(format!("Rens does not know if the change is saved, because {lost}. Your text is still here. Save again to check it.")));
        }
        Err(Error::Kube(format!("The object changes all the time, so Rens could not save. {refused}")))
    }

    /// Makes a new object: `body` has the fields that its kind needs.
    pub async fn create(&self, body: Value) -> Result<()> {
        create(&self.api(), new_object(self, body)).await
    }

    /// Replaces the subjects of a binding. A change that somebody made after `binding` was read is an error.
    pub async fn set_subjects(&self, binding: &Value, subjects: &[Value]) -> Result<()> {
        self.patch(Patch::Merge(json!({"metadata": {"resourceVersion": binding.at("/metadata/resourceVersion")}, "subjects": subjects}))).await
    }

    /// `save` is what the user changed in `first`. A change of the same places by somebody else is a conflict.
    pub async fn save(&self, first: &Value, save: &Save) -> Result<()> {
        let answer = self.change(|now| request(first, now, save), |now| edit::is_saved(first, now, save)).await?;
        let kept = edit::not_removed(first, &answer, save);
        if kept.is_empty() { Ok(()) } else { Err(Error::Invalid(format!("The cluster accepted the request, but it did not remove {}.", kept.join(", ")))) }
    }

    /// The object of now, and what a save would make of it. The server makes all its checks and keeps nothing.
    pub async fn preview(&self, first: &Value, save: &Save) -> Result<(Value, Value)> {
        let now = self.get().await?;
        let (part, patch) = request(first, &now, save)?;
        let after = timed(self.send(part, &patch, true)).await?;
        Ok((now, after.value))
    }

    async fn send(&self, part: Option<&str>, patch: &Patch<Value>, dry_run: bool) -> kube::Result<Object> {
        // Without this the server drops a field that it does not know, and says that all is well.
        let params = PatchParams { dry_run, field_validation: Some(ValidationDirective::Strict), ..PatchParams::default() };
        match part {
            Some(part) => self.api().patch_subresource(part, &self.name, &params, patch).await,
            None => self.api().patch(&self.name, &params, patch).await,
        }
    }
}

/// The patch that makes the change of the user in the object of now.
fn request(first: &Value, now: &Value, save: &Save) -> Result<(Option<&'static str>, Patch<Value>)> {
    let places = edit::conflicts(first, now, save);
    if !places.is_empty() {
        return Err(Error::Conflict(format!("The cluster has other changes in {} since you opened the object. Rens did not save your text.", places.iter().map(|keys| keys.join(".")).collect::<Vec<_>>().join(", "))));
    }
    let version = now.at("/metadata/resourceVersion").clone();
    Ok(match save.clone() {
        Save::Patch(patch) => {
            let mut patch = edit::patch_for(now, &patch)?;
            // With an old version the server answers 409. A `test` operation would give the code of any wrong patch.
            let path = json_patch::jsonptr::PointerBuf::from_tokens(["metadata", "resourceVersion"]);
            patch.0.push(json_patch::PatchOperation::Add(json_patch::AddOperation { path, value: version }));
            (None, Patch::Json(patch))
        }
        Save::Resize(mut value) => {
            if let Some(fields) = value.as_object_mut() {
                fields.insert("metadata".into(), json!({ "resourceVersion": version }));
            }
            (Some("resize"), Patch::Strategic(value))
        }
    })
}

fn new_object(target: &Target, mut body: Value) -> Value {
    if let Some(fields) = body.as_object_mut() {
        fields.insert("apiVersion".into(), target.api.api_version.as_str().into());
        fields.insert("kind".into(), target.api.kind.as_str().into());
        let metadata = fields.entry("metadata").or_insert_with(|| json!({}));
        if let Some(metadata) = metadata.as_object_mut() {
            metadata.insert("name".into(), target.name.as_str().into());
            metadata.extend(target.namespace.iter().map(|n| ("namespace".to_owned(), n.as_str().into())));
        }
    }
    body
}

/// The namespace and the name of all objects of a kind in the namespaces of `query`.
pub async fn names(client: &Client, resource: &ApiResource, query: &Query) -> Result<Vec<(Option<String>, String)>> {
    let list = async |namespace: Option<&str>| timed(api(client, resource, namespace).list_metadata(&Default::default())).await;
    let whole = if query.namespaces.is_empty() { Some(list(None).await) } else { None };
    let found = match whole {
        Some(Ok(all)) => all.items,
        Some(Err(error)) if query.fallback.is_empty() => return Err(error),
        whole => {
            let mut all = Vec::new();
            for namespace in if whole.is_some() { &query.fallback } else { &query.namespaces } {
                all.extend(list(Some(namespace)).await?.items);
            }
            all
        }
    };
    let mut names: Vec<_> = found.into_iter().filter_map(|o| Some((o.metadata.namespace, o.metadata.name?))).collect();
    names.sort_by(|a, b| crate::model::natural(&a.1, &b.1).then_with(|| a.0.cmp(&b.0)));
    Ok(names)
}

/// The names of the secrets with the tokens of a service account.
pub async fn token_secrets(client: &Client, secrets: &ApiResource, namespace: &str, account: &str) -> Result<Vec<String>> {
    let params = ListParams::default().fields("type=kubernetes.io/service-account-token");
    let list = timed(api(client, secrets, Some(namespace)).list_metadata(&params)).await?;
    let is_own = |o: &PartialObjectMeta<Object>| o.metadata.annotations.as_ref().and_then(|a| a.get("kubernetes.io/service-account.name")).is_some_and(|n| n == account);
    Ok(list.items.into_iter().filter(is_own).filter_map(|o| o.metadata.name).collect())
}

async fn create(api: &Api<Object>, object: Value) -> Result<()> {
    let object = serde_json::from_value(object).map_err(|e| Error::Invalid(e.to_string()))?;
    timed(api.create(&PostParams::default(), &object)).await.map(drop)
}

fn job_of(cron_job: &Value, name: &str) -> Result<Value> {
    if !cron_job.has("/spec/jobTemplate/spec") {
        return Err(Error::Invalid(format!("CronJob {} has no jobTemplate", cron_job.str("/metadata/name"))));
    }
    let mut annotations = cron_job.at("/spec/jobTemplate/metadata/annotations").as_object().cloned().unwrap_or_default();
    annotations.insert("cronjob.kubernetes.io/instantiate".into(), "manual".into());
    Ok(json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "name": name,
            "namespace": cron_job.at("/metadata/namespace"),
            "labels": cron_job.at("/spec/jobTemplate/metadata/labels"),
            "annotations": annotations,
            "ownerReferences": [{
                "apiVersion": cron_job.at("/apiVersion"),
                "kind": cron_job.at("/kind"),
                "name": cron_job.at("/metadata/name"),
                "uid": cron_job.at("/metadata/uid"),
                "controller": true,
                "blockOwnerDeletion": true,
            }],
        },
        "spec": cron_job.at("/spec/jobTemplate/spec"),
    }))
}

/// A name for an object that Rens makes: `prefix` and five letters or digits, at most 63 characters.
pub fn unique_name(prefix: &str) -> String {
    let time = jiff::Timestamp::now().as_nanosecond().unsigned_abs();
    let digit = |i: u32| char::from_digit((time / 1000 / 36u128.pow(i) % 36) as u32, 36).unwrap_or('0');
    let tail: String = (0..5).map(digit).collect();
    let prefix: String = prefix.chars().take(57).collect();
    format!("{prefix}-{tail}")
}

/// The pod behind the shell of a node. It is deleted when this value is dropped.
pub struct NodeShell {
    pods: Api<Object>,
    pub name: String,
    made: Made,
}

/// What is known about the pod of a node shell.
#[derive(Clone)]
enum Made {
    /// The API server did not make it. Another pod can have its name.
    No,
    /// The answer did not come. If the pod has this mark, it is the right one.
    Perhaps(String),
    Yes(String),
}

/// Has a value that no other pod has.
const MARK: &str = "rens/node-shell";

pub const NODE_SHELL_NAMESPACE: &str = "kube-system";
pub const DEFAULT_IMAGE: &str = "docker.io/library/alpine";

impl NodeShell {
    /// `node` is a target of the kind Node. The images are for Linux and for Windows.
    pub async fn start(node: &Target, images: [&str; 2], pull_secret: &str) -> Result<Self> {
        let object = node.get().await?;
        let resource = ApiResource { group: String::new(), version: "v1".into(), api_version: "v1".into(), kind: "Pod".into(), plural: "pods".into() };
        let pods = api(&node.client, &resource, Some(NODE_SHELL_NAMESPACE));
        let name = unique_name("node-shell");
        let mark = format!("{}-{}", std::process::id(), jiff::Timestamp::now().as_nanosecond());
        let pod = serde_json::from_value(node_shell_pod(&name, &mark, &object, images, pull_secret)).map_err(|e| Error::Invalid(e.to_string()))?;
        // From here a failure drops `shell`, and that deletes the pod if the request made it.
        let mut shell = Self { pods, name, made: Made::Perhaps(mark) };
        let made = timed(async { Ok(shell.pods.create(&PostParams::default(), &pod).await) }).await?;
        match &made {
            Ok(pod) => shell.made = Made::Yes(pod.value.str("/metadata/uid").to_owned()),
            Err(kube::Error::Api(status)) if (400..500).contains(&status.code) => shell.made = Made::No,
            Err(_) => {}
        }
        made?;
        // An image of some megabytes has to come first.
        for _ in 0..240 {
            let pod = timed(shell.pods.get(&shell.name)).await?.value;
            match pod.str("/status/phase") {
                "Running" => return Ok(shell),
                "Failed" | "Succeeded" => {
                    let reason = pod.str("/status/message");
                    let ended = pod.str("/status/containerStatuses/0/state/terminated/reason");
                    return Err(Error::Kube(format!("the pod of the node shell ended: {}", if reason.is_empty() { ended } else { reason })));
                }
                _ => tokio::time::sleep(Duration::from_millis(500)).await,
            }
        }
        Err(Error::Kube("the pod of the node shell did not start in 2 minutes".into()))
    }
}

impl Drop for NodeShell {
    fn drop(&mut self) {
        let (pods, name, made) = (self.pods.clone(), self.name.clone(), self.made.clone());
        crate::cli::before_quit(async move {
            let uid = match made {
                Made::No => return,
                Made::Yes(uid) => uid,
                Made::Perhaps(mark) => match timed(pods.get_opt(&name)).await {
                    Ok(Some(pod)) if pod.value.at("/metadata/annotations").get(MARK).and_then(Value::as_str) == Some(&mark) => pod.value.str("/metadata/uid").to_owned(),
                    Ok(_) => return,
                    Err(error) => return warn!(namespace = NODE_SHELL_NAMESPACE, name, %error, "perhaps the pod of the node shell is still there"),
                },
            };
            let params = DeleteParams { preconditions: Some(Preconditions { uid: Some(uid), resource_version: None }), ..DeleteParams::default() };
            if let Err(error) = timed(pods.delete(&name, &params)).await {
                warn!(namespace = NODE_SHELL_NAMESPACE, name, %error, "cannot delete the pod of the node shell");
            }
        });
    }
}

fn node_shell_pod(name: &str, mark: &str, node: &Value, images: [&str; 2], pull_secret: &str) -> Value {
    let windows = node.str("/status/nodeInfo/operatingSystem") == "windows";
    let bottlerocket = node.str("/status/nodeInfo/osImage").starts_with("Bottlerocket OS");
    let image = match images[usize::from(windows)] {
        "" if windows => "mcr.microsoft.com/powershell",
        "" => DEFAULT_IMAGE,
        own => own,
    };
    let namespaces = ["-t", "1", "-m", "-u", "-i", "-n", "-p", "--"];
    let (command, args, security) = if windows {
        let shell = "%CONTAINER_SANDBOX_MOUNT_POINT%\\Program Files\\PowerShell\\latest\\pwsh.exe";
        let user = json!({"privileged": true, "windowsOptions": {"hostProcess": true, "runAsUserName": "NT AUTHORITY\\SYSTEM"}});
        ("cmd.exe", vec!["/c", shell, "-nol", "-wd", "C:\\"], user)
    } else {
        let shell: &[&str] = if bottlerocket {
            &["apiclient", "exec", "admin", "bash", "-l"]
        } else {
            // Not every host has bash.
            &["sh", "-c", "command -v bash >/dev/null && exec bash -l || exec sh -l"]
        };
        ("nsenter", [&namespaces, shell].concat(), json!({"privileged": true}))
    };
    let secrets = if pull_secret.is_empty() { json!([]) } else { json!([{"name": pull_secret}]) };
    json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {"name": name, "namespace": NODE_SHELL_NAMESPACE, "annotations": {MARK: mark}},
        "spec": {
            "nodeName": node.at("/metadata/name"),
            "restartPolicy": "Never",
            "terminationGracePeriodSeconds": 0,
            "hostPID": true,
            "hostIPC": true,
            "hostNetwork": true,
            "tolerations": [{"operator": "Exists"}],
            "priorityClassName": "system-node-critical",
            "imagePullSecrets": secrets,
            "containers": [{
                "name": "shell", "image": image, "securityContext": security, "command": [command], "args": args,
                "stdin": true, "stdinOnce": true, "tty": true,
            }],
        },
    })
}

/// Ends a task with the value that waits for it.
struct Asked<T>(tokio::task::JoinHandle<Result<T>>);

impl<T> Drop for Asked<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Reads something for the UI on the network threads. The request ends when nobody waits for the answer any more.
pub fn ask<T: Send + 'static>(work: impl Future<Output = Result<T>> + Send + 'static) -> impl Future<Output = Result<T>> {
    let mut task = Asked(RUNTIME.spawn(work));
    async move { (&mut task.0).await.unwrap_or_else(|e| Err(Error::Kube(format!("the request stopped: {e}")))) }
}

/// Makes a change for the UI on the network threads. Once started it goes on to its end, also when the view that asked for it is closed.
pub fn run<T: Send + 'static>(work: impl Future<Output = Result<T>> + Send + 'static) -> impl Future<Output = Result<T>> {
    let task = RUNTIME.spawn(work);
    async move { task.await.unwrap_or_else(|e| Err(Error::Kube(format!("the request stopped: {e}")))) }
}

fn account_config(secret: &Value, account: &str, context: &str, server: &str) -> Result<String> {
    let token = crate::details::decode(secret.str("/data/token")).filter(|t| !t.is_empty()).ok_or_else(|| Error::Invalid(format!("The secret of {account} has no token yet.")))?;
    let name = format!("{context}-{account}");
    crate::edit::text(&json!({
        "apiVersion": "v1",
        "kind": "Config",
        "clusters": [{"name": context, "cluster": {"server": server, "certificate-authority-data": secret.str("/data/ca.crt")}}],
        "users": [{"name": account, "user": {"token": token}}],
        "contexts": [{"name": name, "context": {"user": account, "cluster": context, "namespace": secret.str("/metadata/namespace")}}],
        "current-context": name,
    }), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_goes_on_without_its_view_and_a_question_does_not() {
        RUNTIME.block_on(async {
            let (sender, mut ended) = tokio::sync::mpsc::unbounded_channel();
            let work = |name: &'static str| {
                let sender = sender.clone();
                async move {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    _ = sender.send(name);
                    Ok(name)
                }
            };
            assert_eq!(ask(work("answer")).await.unwrap(), "answer");
            drop((ask(work("question")), run(work("change"))));
            drop(sender);
            assert_eq!((ended.recv().await, ended.recv().await, ended.recv().await), (Some("answer"), Some("change"), None));
        });
    }

    #[test]
    fn kubeconfig_of_an_account() {
        let secret = json!({"metadata": {"namespace": "ns"}, "data": {"token": "dG9rZW4=", "ca.crt": "Q0E="}});
        let text = account_config(&secret, "robot", "prod", "https://h:6443").unwrap();
        assert_eq!(crate::kubeconfig::contexts(&text).unwrap(), ["prod-robot"]);
        let config = crate::edit::parse(&text).unwrap();
        assert_eq!((config.str("/users/0/user/token"), config.str("/current-context")), ("token", "prod-robot"));
        assert!(account_config(&json!({"data": {}}), "robot", "prod", "https://h").is_err());
    }

    #[test]
    fn ways_to_delete() {
        let pod = |phase: &str, meta: Value, spec: Value| json!({"kind": "Pod", "metadata": meta, "spec": spec, "status": {"phase": phase}});
        let ending = json!({"deletionTimestamp": "2026-01-01T00:00:00Z"});
        assert_eq!(Delete::modes(&pod("Running", json!({}), json!({}))), [Delete::Normal, Delete::Force]);
        assert_eq!(Delete::modes(&pod("Running", json!({}), json!({"terminationGracePeriodSeconds": 0}))), [Delete::Normal]);
        assert_eq!(Delete::modes(&pod("Succeeded", json!({}), json!({}))), [Delete::Normal]);
        assert_eq!(Delete::modes(&pod("Running", ending.clone(), json!({}))), [Delete::Force]);
        assert_eq!(Delete::modes(&pod("Pending", ending, json!({}))), [Delete::Normal]);
        let stuck = json!({"kind": "Job", "metadata": {"deletionTimestamp": "2026-01-01T00:00:00Z", "finalizers": ["x"]}});
        assert_eq!(Delete::modes(&stuck), [Delete::Finalize]);
        assert_eq!(Delete::modes(&Value::Null), [Delete::Normal]);
    }

    #[test]
    fn a_job_of_a_cron_job() {
        let cron = json!({"apiVersion": "batch/v1", "kind": "CronJob", "metadata": {"name": "c", "namespace": "n", "uid": "u"},
            "spec": {"jobTemplate": {"metadata": {"labels": {"a": "b"}}, "spec": {"x": 1}}}});
        let job = job_of(&cron, "c-1").unwrap();
        assert_eq!((job.str("/metadata/ownerReferences/0/uid"), job.str("/metadata/labels/a"), job.int("/spec/x")), ("u", "b", 1));
        assert!(job_of(&json!({"metadata": {"name": "c"}}), "c-1").is_err());
        let name = unique_name(&"a".repeat(80));
        assert_eq!(name.len(), 63);
    }

    #[test]
    fn the_pod_of_a_node_shell() {
        let node = |os: &str, image: &str| json!({"metadata": {"name": "n1"}, "status": {"nodeInfo": {"operatingSystem": os, "osImage": image}}});
        let pod = node_shell_pod("s", "m", &node("linux", "Debian"), ["", "windows"], "");
        assert_eq!((pod.str("/spec/containers/0/command/0"), pod.str("/spec/nodeName")), ("nsenter", "n1"));
        assert_eq!(pod.str("/spec/containers/0/image"), DEFAULT_IMAGE);
        assert_eq!(node_shell_pod("s", "m", &node("linux", "Bottlerocket OS 1"), ["", "windows"], "").str("/spec/containers/0/args/8"), "apiclient");
        let pod = node_shell_pod("s", "m", &node("windows", ""), ["linux", "own"], "secret");
        assert_eq!((pod.str("/spec/containers/0/command/0"), pod.str("/spec/containers/0/image")), ("cmd.exe", "own"));
        assert_eq!(pod.str("/spec/imagePullSecrets/0/name"), "secret");
    }

    /// Starts a node shell against a server that answers the creation with `code`. Gives the requests.
    fn node_shell_requests(code: u16) -> Vec<String> {
        use kube::client::Body;
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        let service = tower::service_fn(move |request: http::Request<Body>| {
            let (method, path) = (request.method().to_string(), request.uri().path().to_owned());
            log.lock().unwrap().push(method.clone());
            let log = log.clone();
            async move {
                let (code, body) = match &*method {
                    "GET" if path.contains("/nodes/") => (200, json!({"apiVersion": "v1", "kind": "Node", "metadata": {"name": "n"}})),
                    "POST" => {
                        let sent: Value = serde_json::from_slice(&request.into_body().collect_bytes().await?).unwrap();
                        log.lock().unwrap().push(sent.at("/metadata/annotations").get(MARK).unwrap().as_str().unwrap().to_owned());
                        (code, json!({"kind": "Status", "status": "Failure", "message": "no", "reason": "AlreadyExists", "code": code}))
                    }
                    "GET" => {
                        let mark = log.lock().unwrap()[2].clone();
                        (200, json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": "p", "uid": "own", "annotations": {MARK: mark}}}))
                    }
                    _ => {
                        let sent: Value = serde_json::from_slice(&request.into_body().collect_bytes().await?).unwrap();
                        log.lock().unwrap().push(sent.str("/preconditions/uid").to_owned());
                        (200, json!({"kind": "Status", "status": "Success"}))
                    }
                };
                Ok::<_, kube::Error>(http::Response::builder().status(code).body(Body::from(body.to_string().into_bytes())).unwrap())
            }
        });
        RUNTIME.block_on(async {
            let api = ApiResource { group: String::new(), version: "v1".into(), api_version: "v1".into(), kind: "Node".into(), plural: "nodes".into() };
            let node = Target { client: Client::new(service, "default"), api, namespace: None, name: "n".into(), uid: None };
            assert!(NodeShell::start(&node, ["", ""], "").await.is_err());
        });
        crate::cli::finish();
        let mut seen = seen.lock().unwrap().clone();
        if seen.len() > 2 {
            seen.remove(2);
        }
        seen
    }

    #[test]
    fn a_node_shell_deletes_only_its_own_pod() {
        assert_eq!(node_shell_requests(409), ["GET", "POST"]);
        // The server can have made the pod before this error.
        assert_eq!(node_shell_requests(500), ["GET", "POST", "GET", "DELETE", "own"]);
    }

    #[test]
    fn a_change_names_the_object_that_the_user_saw() {
        use kube::client::Body;
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        let service = tower::service_fn(move |request: http::Request<Body>| {
            let log = log.clone();
            async move {
                let path = request.uri().path().to_owned();
                let answer = if request.method() == "GET" {
                    let class = |name: &str, on: &str| json!({"metadata": {"name": name, "uid": format!("uid-{name}"), "annotations": {"ingressclass.kubernetes.io/is-default-class": on}}});
                    json!({"apiVersion": "v1", "kind": "List", "metadata": {}, "items": [class("x", "true"), class("old", "true"), class("other", "false")]})
                } else {
                    let sent: Value = serde_json::from_slice(&request.into_body().collect_bytes().await?).unwrap();
                    log.lock().unwrap().push((path.rsplit("/kinds/").next().unwrap().to_owned(), sent.str("/metadata/uid").to_owned()));
                    let (version, kind) = if path.ends_with("/scale") { ("autoscaling/v1", "Scale") } else { ("v1", "Kind") };
                    json!({"apiVersion": version, "kind": kind, "metadata": {"name": "x"}})
                };
                Ok::<_, kube::Error>(http::Response::new(Body::from(answer.to_string().into_bytes())))
            }
        });
        RUNTIME.block_on(async {
            let api = ApiResource { group: String::new(), version: "v1".into(), api_version: "v1".into(), kind: "Kind".into(), plural: "kinds".into() };
            let target = Target { client: Client::new(service, "default"), api, namespace: None, name: "x".into(), uid: Some("uid-x".into()) };
            target.scale(2).await.unwrap();
            target.restart().await.unwrap();
            target.suspend(true).await.unwrap();
            target.cordon(true).await.unwrap();
            target.set_subjects(&json!({}), &[]).await.unwrap();
            target.delete(Delete::Finalize).await.unwrap();
            target.make_default_ingress_class().await.unwrap();
        });
        let mut wanted = vec![("x/scale", "uid-x")];
        wanted.extend([("x", "uid-x"); 6]);
        wanted.push(("old", "uid-old"));
        assert_eq!(seen.lock().unwrap().iter().map(|(path, uid)| (path.as_str(), uid.as_str())).collect::<Vec<_>>(), wanted);
    }

    /// What the server does with a patch.
    #[derive(Clone, Copy, PartialEq)]
    enum Answer {
        Saves,
        SavesAndIsLost,
        IsLost,
        /// The object also gets a new version.
        Refuses(u16),
    }

    /// Changes the value `a` of a config map from 1 to 2, once with the editor and once with a field. The last answer comes again for each later patch.
    fn save_requests(answers: &'static [Answer]) -> [(usize, Result<()>); 2] {
        use kube::client::Body;
        [true, false].map(|with_editor| {
            let first = json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "c", "uid": "u", "resourceVersion": "1"}, "data": {"a": "1"}});
            let state = std::sync::Arc::new(std::sync::Mutex::new((first.clone(), 0)));
            let server = state.clone();
            let service = tower::service_fn(move |request: http::Request<Body>| {
                let mut state = server.lock().unwrap();
                let (object, patches) = &mut *state;
                let mut code = 200;
                let mut lost = false;
                if request.method() == "PATCH" {
                    let answer = answers[(*patches).min(answers.len() - 1)];
                    *patches += 1;
                    object["metadata"]["resourceVersion"] = (*patches + 1).to_string().into();
                    match answer {
                        Answer::Saves | Answer::SavesAndIsLost => object["data"]["a"] = "2".into(),
                        Answer::IsLost => {}
                        Answer::Refuses(refusal) => code = refusal,
                    }
                    lost = matches!(answer, Answer::SavesAndIsLost | Answer::IsLost);
                }
                let body = if code == 200 { object.clone() } else { json!({"kind": "Status", "status": "Failure", "message": "no", "reason": "x", "code": code}) };
                async move {
                    if lost {
                        return Err(kube::Error::Service("lost".into()));
                    }
                    Ok(http::Response::builder().status(code).body(Body::from(body.to_string().into_bytes())).unwrap())
                }
            });
            let result = RUNTIME.block_on(async {
                let api = ApiResource { group: String::new(), version: "v1".into(), api_version: "v1".into(), kind: "ConfigMap".into(), plural: "configmaps".into() };
                let map = Target { client: Client::new(service, "default"), api, namespace: Some("n".into()), name: "c".into(), uid: Some("u".into()) };
                if with_editor {
                    let mut mine = first.clone();
                    mine["data"]["a"] = "2".into();
                    map.save(&first, &edit::changes(&first, &mine).unwrap().unwrap()).await
                } else {
                    map.set_data(&[("a".into(), Some("1".into()), "2".into())]).await
                }
            });
            let patches = state.lock().unwrap().1;
            (patches, result)
        })
    }

    #[test]
    fn only_an_old_version_is_sent_again() {
        use Answer::*;
        for (patches, result) in save_requests(&[Saves]).into_iter().chain(save_requests(&[SavesAndIsLost])) {
            assert!(patches == 1 && result.is_ok(), "{patches} {result:?}");
        }
        for (patches, result) in save_requests(&[Refuses(409), Refuses(409), Saves]) {
            assert!(patches == 3 && result.is_ok(), "{patches} {result:?}");
        }
        for (patches, result) in save_requests(&[Refuses(403)]) {
            assert!(patches == 1 && matches!(result, Err(Error::Forbidden(_))), "{patches} {result:?}");
        }
        for (patches, result) in save_requests(&[Refuses(409)]) {
            assert!(patches == 10 && matches!(result, Err(Error::Kube(_))), "{patches} {result:?}");
        }
        for (patches, result) in save_requests(&[IsLost]).into_iter().chain(save_requests(&[Refuses(500)])) {
            assert!(patches == 1 && result.as_ref().unwrap_err().to_string().contains("does not know"), "{patches} {result:?}");
        }
    }
}
