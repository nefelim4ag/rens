//! What the role of the user allows, so that the menu of an object does not offer what the cluster refuses.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use k8s_openapi::api::authorization::v1::{ResourceAttributes, SubjectAccessReviewStatus};
use kube::Client;
use kube::api::ApiResource;
use serde_json::Value;

use crate::actions::{Delete, NODE_SHELL_NAMESPACE};
use crate::cluster::{Cluster, RUNTIME, review};
use crate::json::Json;
use crate::menu::{Action, items};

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
pub struct Rights(Mutex<HashMap<Right, bool>>);

impl Rights {
    fn lock(&self) -> MutexGuard<'_, HashMap<Right, bool>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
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
        Action::Cordon(_) | Action::Drain | Action::Restart | Action::Suspend(_) | Action::DefaultIngressClass | Action::Delete(Delete::Finalize) => own("patch", ""),
        // Edit is also the only place that shows the text of an object. The server refuses to save it without the right.
        Action::StopDrain | Action::Kubeconfig | Action::Edit => return None,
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
    match review(&client, attributes).await.ok()?? {
        SubjectAccessReviewStatus { allowed: true, .. } => Some(true),
        // An authorizer that failed can be the one that allows it.
        SubjectAccessReviewStatus { evaluation_error: Some(error), .. } if !error.is_empty() => None,
        _ => Some(false),
    }
}

impl Cluster {
    fn needs(&self, object: &Value) -> HashSet<Right> {
        let Some(api) = self.api(object.str("/apiVersion"), object.str("/kind")).filter(|_| self.asks_rights) else { return HashSet::new() };
        let known = self.rights.lock();
        items(object).iter().filter_map(|item| right(&item.action, object, api)).filter(|right| !known.contains_key(right)).collect()
    }

    /// Asks for all that the menu of this object needs and that is not known. `true` when there is something new.
    pub async fn ask_rights(&self, object: &Value) -> bool {
        let needs = self.needs(object);
        let asked = !needs.is_empty();
        // Each question goes on after the wait, or a slow server would never tell anything.
        let all = futures::future::join_all(needs.into_iter().map(|right| {
            let (client, rights) = (self.client.clone(), self.rights.clone());
            RUNTIME.spawn(async move {
                if let Some(allowed) = ask(client, right.clone()).await {
                    rights.lock().insert(right, allowed);
                }
            })
        }));
        _ = tokio::time::timeout(WAIT, all).await;
        asked
    }

    /// The role can be another one now.
    pub fn forget_rights(&self) {
        self.rights.lock().clear();
    }

    /// Whether the cluster said that the user may not do this.
    pub fn is_denied(&self, action: &Action, object: &Value) -> bool {
        let right = self.api(object.str("/apiVersion"), object.str("/kind")).and_then(|api| right(action, object, api));
        right.is_some_and(|right| self.rights.lock().get(&right) == Some(&false))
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
            assert!(cluster.is_denied(&delete, &map) && !cluster.is_denied(&Action::Edit, &map));
            assert!(!cluster.ask_rights(&map).await);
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
        assert_eq!(text(Action::Edit, &pod, &pods), "");
        assert_eq!(text(Action::StopDrain, &json!({}), &api("", "nodes")), "");
    }
}
