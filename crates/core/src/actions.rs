//! Changes to objects of a cluster. Each one is what Freelens sends for the same menu item.

use std::time::Duration;

use kube::api::{ApiResource, PartialObjectMeta, DeleteParams, ListParams, Patch, PatchParams, PostParams};
use kube::{Api, Client};
use serde_json::{Value, json};

use crate::cluster::{RUNTIME, timed};
use crate::json::Json;
use crate::watch::{Object, api};
use crate::{Error, Result};

/// One object of the cluster.
#[derive(Clone)]
pub struct Target {
    pub client: Client,
    pub api: ApiResource,
    pub namespace: Option<String>,
    pub name: String,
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

    pub async fn get(&self) -> Result<Value> {
        Ok(timed(self.api().get(&self.name)).await?.value)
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

    async fn patch(&self, patch: Patch<Value>) -> Result<()> {
        timed(self.api().patch(&self.name, &PatchParams::default(), &patch)).await.map(drop)
    }

    pub async fn delete(&self, how: Delete) -> Result<()> {
        let mut params = DeleteParams::background();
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
        let patch = Patch::Merge(json!({"spec": {"replicas": replicas}}));
        timed(self.api().patch_scale(&self.name, &PatchParams::default(), &patch)).await.map(drop)
    }

    pub async fn restart(&self) -> Result<()> {
        let now = jiff::Timestamp::now().to_string();
        self.patch(Patch::Strategic(json!({"spec": {"template": {"metadata": {"annotations": {"kubectl.kubernetes.io/restartedAt": now}}}}}))).await
    }

    pub async fn suspend(&self, suspend: bool) -> Result<()> {
        self.patch(Patch::Strategic(json!({"spec": {"suspend": suspend}}))).await
    }

    /// Only one ingress class can be the default one.
    pub async fn make_default_ingress_class(&self) -> Result<()> {
        const DEFAULT: &str = "ingressclass.kubernetes.io/is-default-class";
        let mark = |on: bool| Patch::Merge(json!({"metadata": {"annotations": {DEFAULT: on.to_string()}}}));
        for class in timed(self.api().list(&ListParams::default())).await?.items {
            let (name, annotations) = (class.value.str("/metadata/name"), class.value.at("/metadata/annotations"));
            if name != self.name && annotations.get(DEFAULT).and_then(Value::as_str) == Some("true") {
                timed(self.api().patch(name, &PatchParams::default(), &mark(false))).await?;
            }
        }
        self.patch(mark(true)).await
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

    /// Changes values of a secret or of a config map. The other keys stay as they are.
    pub async fn set_data(&self, values: &[(String, String)]) -> Result<()> {
        let field = if self.api.kind == "Secret" { "stringData" } else { "data" };
        let data: serde_json::Map<_, _> = values.iter().map(|(k, v)| (k.clone(), Value::from(v.as_str()))).collect();
        self.patch(Patch::Merge(json!({ field: data }))).await
    }

    /// Makes a new object: `body` has the fields that its kind needs.
    pub async fn create(&self, body: Value) -> Result<()> {
        create(&self.api(), new_object(self, body)).await
    }

    /// Replaces the subjects of a binding. A change that somebody made after `binding` was read is an error.
    pub async fn set_subjects(&self, binding: &Value, subjects: &[Value]) -> Result<()> {
        self.patch(Patch::Merge(json!({"metadata": {"resourceVersion": binding.at("/metadata/resourceVersion")}, "subjects": subjects}))).await
    }

    pub async fn save(&self, save: crate::edit::Save) -> Result<()> {
        match save {
            crate::edit::Save::Patch(patch) => self.patch(Patch::Json(patch)).await,
            crate::edit::Save::Resize(value) => {
                let request = self.api();
                timed(request.patch_subresource("resize", &self.name, &PatchParams::default(), &Patch::Strategic(value))).await.map(drop)
            }
        }
    }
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

/// The namespace and the name of all objects of a kind. `fallback` is for a user who may not read the whole cluster.
pub async fn names(client: &Client, resource: &ApiResource, fallback: &[String]) -> Result<Vec<(Option<String>, String)>> {
    let list = async |namespace: Option<&str>| timed(api(client, resource, namespace).list_metadata(&Default::default())).await;
    let mut found = match list(None).await {
        Ok(all) => all.items,
        Err(error) if fallback.is_empty() => return Err(error),
        Err(_) => {
            let mut all = Vec::new();
            for namespace in fallback {
                all.extend(list(Some(namespace)).await?.items);
            }
            all
        }
    };
    let mut names: Vec<_> = found.drain(..).filter_map(|o| Some((o.metadata.namespace, o.metadata.name?))).collect();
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

/// A name for an object that k8r makes: `prefix` and five letters or digits, at most 63 characters.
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
}

pub const NODE_SHELL_NAMESPACE: &str = "kube-system";
pub const DEFAULT_IMAGE: &str = "docker.io/library/alpine";

impl NodeShell {
    /// `node` is a target of the kind Node. The images are for Linux and for Windows.
    pub async fn start(node: &Target, images: [&str; 2], pull_secret: &str) -> Result<Self> {
        let object = node.get().await?;
        let resource = ApiResource { group: String::new(), version: "v1".into(), api_version: "v1".into(), kind: "Pod".into(), plural: "pods".into() };
        let pods = api(&node.client, &resource, Some(NODE_SHELL_NAMESPACE));
        let shell = Self { pods, name: unique_name("node-shell") };
        let pod = node_shell_pod(&shell.name, &object, images, pull_secret);
        // From here a failure drops `shell`, and that deletes the pod if the request made it.
        create(&shell.pods, pod).await?;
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
        let (pods, name) = (self.pods.clone(), self.name.clone());
        crate::cli::before_quit(async move {
            if let Err(error) = timed(pods.delete(&name, &DeleteParams::default())).await {
                eprintln!("k8r: cannot delete the pod {NODE_SHELL_NAMESPACE}/{name}: {error}");
            }
        });
    }
}

fn node_shell_pod(name: &str, node: &Value, images: [&str; 2], pull_secret: &str) -> Value {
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
        "metadata": {"name": name, "namespace": NODE_SHELL_NAMESPACE},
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

/// Runs work for the UI on the network threads.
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
        let pod = node_shell_pod("s", &node("linux", "Debian"), ["", "windows"], "");
        assert_eq!((pod.str("/spec/containers/0/command/0"), pod.str("/spec/nodeName")), ("nsenter", "n1"));
        assert_eq!(pod.str("/spec/containers/0/image"), DEFAULT_IMAGE);
        assert_eq!(node_shell_pod("s", &node("linux", "Bottlerocket OS 1"), ["", "windows"], "").str("/spec/containers/0/args/8"), "apiclient");
        let pod = node_shell_pod("s", &node("windows", ""), ["linux", "own"], "secret");
        assert_eq!((pod.str("/spec/containers/0/command/0"), pod.str("/spec/containers/0/image")), ("cmd.exe", "own"));
        assert_eq!(pod.str("/spec/imagePullSecrets/0/name"), "secret");
    }
}
