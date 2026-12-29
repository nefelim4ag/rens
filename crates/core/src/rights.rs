//! What the role of the user allows, so that the menu of an object does not offer what the cluster refuses.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::StreamExt;
use k8s_openapi::api::authorization::v1::ResourceAttributes;
use kube::Client;
use kube::api::ApiResource;
use serde_json::Value;

use crate::access::may;
use crate::actions::{Delete, NODE_SHELL_NAMESPACE, Target};
use crate::cluster::{Cluster, RUNTIME};
use crate::helm::Release;
use crate::json::Json;
use crate::kinds::Kind;
use crate::menu::{Action, Item, items};

/// The menu does not wait longer. An answer that comes later is for the next menu.
const WAIT: Duration = Duration::from_millis(500);

/// One question to the API server.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Right {
    verb: &'static str,
    group: String,
    resource: String,
    subresource: &'static str,
    namespace: String,
    /// A role can allow only some names. A new object has none.
    name: String,
}

/// The answers. They live as long as the `Cluster`, which is read again from time to time.
#[derive(Default)]
pub struct Rights {
    known: Mutex<HashMap<Right, bool>>,
    /// The answers before the cluster was read again. They count until the new ones come, or a button would blink.
    before: HashMap<Right, bool>,
}

impl Rights {
    fn lock(&self) -> MutexGuard<'_, HashMap<Right, bool>> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Asks all questions again.
    pub(crate) fn renewed(&self) -> Self {
        Self { known: Mutex::default(), before: self.lock().clone() }
    }

    fn answer(&self, right: &Right) -> Option<bool> {
        self.lock().get(right).or_else(|| self.before.get(right)).copied()
    }

    fn is_denied(&self, right: &Right) -> bool {
        self.answer(right) == Some(false)
    }
}

/// What the user does with a release of Helm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseChange {
    /// Also a rollback.
    Upgrade,
    Uninstall,
}

/// A right for the objects in which Helm keeps the release.
fn storage(verb: &'static str, release: &Release, name: &str) -> Right {
    Right {
        verb,
        group: String::new(),
        resource: if &*release.kind == "ConfigMap" { "configmaps" } else { "secrets" }.into(),
        subresource: "",
        namespace: release.namespace.as_deref().unwrap_or_default().into(),
        name: name.into(),
    }
}

/// What Helm needs to keep the release. The rights for the objects of its chart are not known here.
fn release_rights(change: ReleaseChange, release: &Release) -> Vec<Right> {
    match change {
        // Each revision is a new object, and the old one gets another status.
        ReleaseChange::Upgrade => vec![storage("create", release, ""), storage("update", release, &release.object)],
        ReleaseChange::Uninstall => vec![storage("delete", release, &release.object)],
    }
}

fn deletion(target: &Target) -> Right {
    Right {
        verb: "delete",
        group: target.api.group.clone(),
        resource: target.api.plural.clone(),
        subresource: "",
        namespace: target.namespace.clone().unwrap_or_default(),
        name: target.name.clone(),
    }
}

/// What `action` needs. `None` when no single request can tell.
fn right(action: &Action, object: &Value, api: &ApiResource) -> Option<Right> {
    let own = |verb, subresource| Right {
        verb,
        group: api.group.clone(),
        resource: api.plural.clone(),
        subresource,
        namespace: object.str("/metadata/namespace").to_owned(),
        name: object.str("/metadata/name").to_owned(),
    };
    let new = |group: &str, resource: &str, namespace: &str| Right { verb: "create", group: group.into(), resource: resource.into(), subresource: "", namespace: namespace.into(), name: String::new() };
    Some(match action {
        Action::Attach(_) => own("create", "attach"),
        Action::Shell(_) | Action::StopDebug(_) => own("create", "exec"),
        // The logs of a workload belong to its pods, and these have other names.
        Action::Logs(None) => Right { verb: "get", group: String::new(), resource: "pods".into(), subresource: "log", namespace: object.str("/metadata/namespace").into(), name: String::new() },
        Action::Logs(Some(_)) => own("get", "log"),
        Action::Debug => own("patch", "ephemeralcontainers"),
        Action::NodeShell => new("", "pods", NODE_SHELL_NAMESPACE),
        Action::Scale => own("patch", "scale"),
        Action::Trigger => new("batch", "jobs", object.str("/metadata/namespace")),
        Action::Delete(Delete::Normal | Delete::Force) => own("delete", ""),
        Action::Cordon(_) | Action::Drain | Action::Restart | Action::Suspend(_) | Action::DefaultIngressClass | Action::Delete(Delete::Finalize) | Action::Edit => own("patch", ""),
        Action::StopDrain | Action::Kubeconfig => return None,
    })
}

/// `None` when the server cannot tell. A user without this answer still has the action.
async fn ask(client: Client, right: Right) -> Option<bool> {
    let text = |text: &str| Some(text.to_owned()).filter(|t| !t.is_empty());
    let attributes = ResourceAttributes {
        verb: text(right.verb),
        group: text(&right.group),
        resource: text(&right.resource),
        subresource: text(right.subresource),
        namespace: text(&right.namespace),
        name: text(&right.name),
        ..Default::default()
    };
    may(&client, attributes).await.ok()?
}

impl Cluster {
    fn needs(&self, object: &Value) -> HashSet<Right> {
        let Some(api) = self.api(object.str("/apiVersion"), object.str("/kind")) else { return HashSet::new() };
        items(object).iter().filter_map(|item| right(&item.action, object, api)).collect()
    }

    /// Asks for all that the menu of this object needs and that is not known. `true` when there is something new.
    pub async fn ask_rights(&self, object: &Value) -> bool {
        self.ask_all(self.needs(object)).await
    }

    /// Asks for all that the menu of this release needs. `true` when there is something new.
    pub async fn ask_release_rights(&self, release: &Release) -> bool {
        self.ask_all([ReleaseChange::Upgrade, ReleaseChange::Uninstall].into_iter().flat_map(|change| release_rights(change, release)).collect()).await
    }

    async fn ask_all(&self, mut needs: HashSet<Right>) -> bool {
        if !self.asks_rights {
            return false;
        }
        {
            let known = self.rights.lock();
            needs.retain(|right| !known.contains_key(right));
        }
        if needs.is_empty() {
            return false;
        }
        let one = |right: Right| {
            let (client, rights) = (self.client.clone(), self.rights.clone());
            async move {
                if let Some(allowed) = ask(client, right.clone()).await {
                    rights.lock().insert(right, allowed);
                }
            }
        };
        // The questions go on after the wait, or a slow server would never tell anything.
        let all: Vec<_> = needs.into_iter().map(one).collect();
        let all = RUNTIME.spawn(futures::stream::iter(all).buffer_unordered(16).collect::<()>());
        _ = tokio::time::timeout(WAIT, all).await;
        true
    }

    /// The things that the user may delete, or whose answer is not known, and those that the role does not allow.
    async fn split<T: Send>(&self, all: Vec<T>, right: impl Fn(&T) -> Right + Send) -> (Vec<T>, Vec<T>) {
        // Most roles allow all names of a namespace, so this is one question for each namespace.
        let any = |one: &T| Right { name: String::new(), ..right(one) };
        self.ask_all(all.iter().map(any).collect()).await;
        // A role can still allow single names. After a no for the namespace, a name needs a clear yes.
        // shortcut: the names after the first 100 stay out, use the rules of the namespace if a role allows more of them.
        let named = all.iter().filter(|one| self.rights.is_denied(&any(one))).take(100).map(&right).collect();
        self.ask_all(named).await;
        all.into_iter().partition(|one| !self.rights.is_denied(&any(one)) || self.rights.answer(&right(one)) == Some(true))
    }

    /// The objects that the user may delete, and the others.
    pub async fn split_deletable(&self, targets: Vec<Target>) -> (Vec<Target>, Vec<Target>) {
        self.split(targets, deletion).await
    }

    /// The releases that the user may uninstall, and the others.
    pub async fn split_releases(&self, releases: Vec<Arc<Release>>) -> (Vec<Arc<Release>>, Vec<Arc<Release>>) {
        self.split(releases, |release| storage("delete", release, &release.object)).await
    }

    /// The role can be another one now.
    pub fn forget_rights(&self) {
        self.rights.lock().clear();
    }

    /// Whether the cluster said that the user may not do this.
    pub fn is_denied(&self, action: &Action, object: &Value) -> bool {
        let right = self.api(object.str("/apiVersion"), object.str("/kind")).and_then(|api| right(action, object, api));
        right.is_some_and(|right| self.rights.is_denied(&right))
    }

    pub fn is_release_denied(&self, change: ReleaseChange, release: &Release) -> bool {
        release_rights(change, release).iter().any(|right| self.rights.is_denied(right))
    }

    /// Removes what the user may not do. Edit stays as a view, because it is also the only place that shows the text of an object.
    pub fn deny(&self, items: &mut Vec<Item>, object: &Value) {
        items.retain(|item| item.action == Action::Edit || !self.is_denied(&item.action, object));
        if self.is_denied(&Action::Edit, object) {
            items.iter_mut().filter(|item| item.action == Action::Edit).for_each(|item| (item.icon, item.title) = ("visibility", "View YAML"));
        }
    }

    /// Whether the user may make an object of this kind in the whole cluster or in one of the `namespaces`. Also `true` when the server does not tell in time.
    pub async fn may_create(&self, kind: &Kind, namespaces: &[String]) -> bool {
        let new = |namespace: &str| Right { verb: "create", group: kind.api.group.clone(), resource: kind.api.plural.clone(), subresource: "", namespace: namespace.into(), name: String::new() };
        // shortcut: only the first 100 namespaces count, use the rules of `Access` if a role has more of them.
        let single = namespaces.iter().filter(|_| kind.namespaced).take(100).map(|n| new(n));
        for rights in [vec![new("")], single.collect()] {
            self.ask_all(rights.iter().cloned().collect()).await;
            if rights.iter().any(|right| !self.rights.is_denied(right)) {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_late_answer_is_for_the_next_menu() {
        RUNTIME.block_on(async {
            let service = tower::service_fn(|_: http::Request<kube::client::Body>| async {
                tokio::time::sleep(WAIT + Duration::from_millis(300)).await;
                let answer = json!({"apiVersion": "authorization.k8s.io/v1", "kind": "SelfSubjectAccessReview", "spec": {}, "status": {"allowed": false}});
                Ok::<_, std::convert::Infallible>(http::Response::new(kube::client::Body::from(answer.to_string().into_bytes())))
            });
            let cluster = crate::cluster::tests::cluster(Client::new(service, "default"));
            let map = json!({"kind": "ConfigMap", "apiVersion": "v1", "metadata": {"name": "m", "namespace": "n"}});
            let delete = Action::Delete(Delete::Normal);
            assert!(cluster.ask_rights(&map).await && !cluster.is_denied(&delete, &map));
            tokio::time::sleep(Duration::from_millis(600)).await;
            assert!(cluster.is_denied(&delete, &map) && cluster.is_denied(&Action::Edit, &map));
            assert!(!cluster.ask_rights(&map).await);
            // The menu keeps Edit, and it does not change while a new cluster asks again.
            let new = Cluster { rights: Arc::new(cluster.rights.renewed()), ..cluster.clone() };
            let mut all = items(&map);
            new.deny(&mut all, &map);
            assert_eq!(all.iter().map(|item| item.title).collect::<Vec<_>>(), ["View YAML"]);
            assert!(!new.needs(&map).is_empty() && new.ask_rights(&map).await);
        });
    }

    #[test]
    fn a_role_can_allow_some_names_and_some_namespaces() {
        RUNTIME.block_on(async {
            let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let asked = count.clone();
            // Everything in `open`, and in `half` only the name `mine`.
            let service = tower::service_fn(move |request: http::Request<kube::client::Body>| {
                asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                async move {
                    let body: Value = serde_json::from_slice(&request.into_body().collect_bytes().await.unwrap()).unwrap();
                    let wanted = body.at("/spec/resourceAttributes");
                    let allowed = wanted.str("/namespace") == "open" || wanted.str("/name") == "mine";
                    let answer = json!({"apiVersion": "authorization.k8s.io/v1", "kind": "SelfSubjectAccessReview", "spec": {}, "status": {"allowed": allowed}});
                    Ok::<_, std::convert::Infallible>(http::Response::new(kube::client::Body::from(answer.to_string().into_bytes())))
                }
            });
            let cluster = crate::cluster::tests::cluster(Client::new(service, "default"));
            let api = cluster.api("v1", "ConfigMap").unwrap().clone();
            let target = |namespace: &str, name: &str| Target { client: cluster.client.clone(), api: api.clone(), namespace: Some(namespace.into()), name: name.into(), uid: None };
            let all = vec![target("open", "a"), target("open", "b"), target("half", "mine"), target("half", "other")];
            let names = |list: &[Target]| list.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
            let (yes, no) = cluster.split_deletable(all).await;
            assert_eq!((names(&yes), names(&no)), (vec!["a".into(), "b".into(), "mine".into()], vec!["other".into()]));
            // Two namespaces, then the two names of `half`.
            assert_eq!(count.load(std::sync::atomic::Ordering::Relaxed), 4);

            let maps = cluster.kind("", "ConfigMap").unwrap();
            assert!(cluster.may_create(maps, &["half".into(), "open".into()]).await && !cluster.may_create(maps, &["half".into()]).await);
            // A role in a namespace does not make a kind of the cluster.
            assert!(!cluster.may_create(cluster.kind("", "Namespace").unwrap(), &["open".into()]).await);

            // No name slips through because there are too many to ask for.
            let many = (0..150).map(|ix| target("half", &format!("many-{ix}"))).collect();
            let (yes, no) = cluster.split_deletable(many).await;
            assert_eq!((yes.len(), no.len()), (0, 150));

            let release = |namespace: &str| Release { kind: "Secret".into(), object: "sh.helm.release.v1.web.v2".into(), namespace: Some(namespace.into()), ..Release::default() };
            for name in ["open", "half"] {
                assert!(cluster.ask_release_rights(&release(name)).await);
            }
            let denied = |change, namespace: &str| cluster.is_release_denied(change, &release(namespace));
            assert!(!denied(ReleaseChange::Upgrade, "open") && !denied(ReleaseChange::Uninstall, "open"));
            assert!(denied(ReleaseChange::Upgrade, "half") && denied(ReleaseChange::Uninstall, "half"));
            let (yes, no) = cluster.split_releases(vec![Arc::new(release("open")), Arc::new(release("half"))]).await;
            assert_eq!((yes.len(), no.len()), (1, 1));

            // The user does not want such questions, so nothing is denied.
            let silent = Cluster { asks_rights: false, rights: Arc::default(), ..cluster.clone() };
            assert_eq!(silent.split_deletable(vec![target("half", "other")]).await.1.len(), 0);
        });
    }

    #[test]
    fn rights_of_actions() {
        let api = |group: &str, plural: &str| ApiResource { group: group.into(), version: "v1".into(), api_version: String::new(), kind: String::new(), plural: plural.into() };
        let pod = json!({"kind": "Pod", "apiVersion": "v1", "metadata": {"name": "p", "namespace": "n"}});
        let text = |action, object: &Value, api: &ApiResource| right(&action, object, api).map(|r| format!("{} {}/{}/{} {}/{}", r.verb, r.group, r.resource, r.subresource, r.namespace, r.name)).unwrap_or_default();
        let pods = api("", "pods");
        assert_eq!(text(Action::Shell("c".into()), &pod, &pods), "create /pods/exec n/p");
        assert_eq!(text(Action::Logs(Some("c".into())), &pod, &pods), "get /pods/log n/p");
        assert_eq!(text(Action::Delete(Delete::Force), &pod, &pods), "delete /pods/ n/p");
        assert_eq!(text(Action::Delete(Delete::Finalize), &pod, &pods), "patch /pods/ n/p");
        let (job, jobs) = (json!({"kind": "CronJob", "metadata": {"name": "c", "namespace": "n"}}), api("batch", "cronjobs"));
        assert_eq!(text(Action::Trigger, &job, &jobs), "create batch/jobs/ n/");
        assert_eq!(text(Action::Logs(None), &job, &jobs), "get /pods/log n/");
        assert_eq!(text(Action::Scale, &json!({"metadata": {"name": "d", "namespace": "n"}}), &api("apps", "deployments")), "patch apps/deployments/scale n/d");
        assert_eq!(text(Action::Edit, &pod, &pods), "patch /pods/ n/p");
        assert_eq!(text(Action::StopDrain, &json!({}), &api("", "nodes")), "");
    }
}
