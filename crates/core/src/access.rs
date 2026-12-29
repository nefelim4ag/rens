//! Where the role of the user allows to read lists. Kinds and namespaces that it does not allow stay hidden.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

use futures::StreamExt;
use k8s_openapi::api::authorization::v1::{
    ResourceAttributes, ResourceRule, SelfSubjectAccessReview, SelfSubjectAccessReviewSpec, SelfSubjectRulesReview, SelfSubjectRulesReviewSpec, SubjectAccessReviewStatus,
};
use kube::api::{ApiResource, PostParams};
use kube::{Api, Client};
use tokio::time::Instant;

use crate::Result;
use crate::cluster::{BUILT_IN, optional, timed};

/// How many requests run at the same time.
const AT_ONCE: usize = 16;

/// The most questions about single kinds, and the time for all of them. The user waits for this.
const QUESTIONS: usize = 1000;
const TIME: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 5 });

/// The group and the plural name of a kind.
type Name = (String, String);

fn name(api: &ApiResource) -> Name {
    (api.group.clone(), api.plural.clone())
}

/// Where the user may list a kind. A kind without a place is not allowed.
#[derive(Clone, Debug, PartialEq)]
enum Place {
    Everywhere,
    In(BTreeSet<String>),
}

#[derive(Clone, Debug, Default)]
struct Known {
    lists: HashMap<Name, Place>,
    /// The kinds of which the user may read single objects.
    gets: HashSet<Name>,
    /// The namespaces with something to see. `None` when a kind can be read in all of them.
    shown: Option<BTreeSet<String>>,
}

/// Without `Known` the user may read all, or nobody asked. Then a list shows the error of the server.
#[derive(Clone, Debug, Default)]
pub struct Access(Option<Known>);

/// The rules of the user in one namespace.
#[derive(Default)]
struct Rules {
    rules: Vec<ResourceRule>,
    /// `false` when an authorizer could not tell its rules. A webhook never can.
    complete: bool,
}

impl Rules {
    fn allow(&self, verb: &str, (group, resource): &Name) -> bool {
        let has = |list: &Option<Vec<String>>, item: &str| list.as_ref().is_none_or(|l| l.iter().any(|x| x == "*" || x == item));
        // A rule for some names does not allow a whole list.
        let whole = |rule: &ResourceRule| verb != "list" || rule.resource_names.as_ref().is_none_or(Vec::is_empty);
        self.rules.iter().any(|rule| has(&rule.api_groups, group) && has(&rule.resources, resource) && rule.verbs.iter().any(|v| v == "*" || v == verb) && whole(rule))
    }
}

/// Asks the API server about one right. `None` when it cannot tell.
pub(crate) async fn may(client: &Client, right: ResourceAttributes) -> Result<Option<bool>> {
    let spec = SelfSubjectAccessReviewSpec { resource_attributes: Some(right), ..Default::default() };
    let review = SelfSubjectAccessReview { spec, ..Default::default() };
    let answer = timed(Api::<SelfSubjectAccessReview>::all(client.clone()).create(&PostParams::default(), &review)).await?;
    Ok(match answer.status {
        Some(SubjectAccessReviewStatus { allowed: true, .. }) => Some(true),
        // An authorizer that failed can be the one that allows it.
        Some(SubjectAccessReviewStatus { evaluation_error: Some(error), .. }) if !error.is_empty() => None,
        Some(_) => Some(false),
        None => None,
    })
}

fn listing((group, resource): &Name, namespace: Option<&str>) -> ResourceAttributes {
    ResourceAttributes {
        verb: Some("list".into()),
        group: Some(group.clone()).filter(|g| !g.is_empty()),
        resource: Some(resource.clone()),
        namespace: namespace.map(Into::into),
        ..Default::default()
    }
}

async fn rules(client: &Client, namespace: String, strict: bool) -> Result<(String, Rules)> {
    let spec = SelfSubjectRulesReviewSpec { namespace: Some(namespace.clone()) };
    let review = SelfSubjectRulesReview { spec, ..Default::default() };
    let answer = timed(Api::<SelfSubjectRulesReview>::all(client.clone()).create(&PostParams::default(), &review)).await;
    let status = optional(answer, strict)?.and_then(|review| review.status);
    Ok((namespace, status.map(|s| Rules { rules: s.resource_rules, complete: !s.incomplete }).unwrap_or_default()))
}

/// The answers for each kind, in the whole cluster or in a namespace. What has no answer in time is not in the map.
async fn answers(client: &Client, questions: Vec<(Name, Option<String>)>, end: Instant, strict: bool) -> Result<HashMap<(Name, Option<String>), bool>> {
    // shortcut: questions after the first 1000 stay open, and such a kind is shown. Ask by group if a role needs more of them.
    let one = |question: (Name, Option<String>)| async move {
        let answer = may(client, listing(&question.0, question.1.as_deref())).await;
        optional(answer, strict).map(|answer| answer.flatten().map(|answer| (question, answer)))
    };
    let mut all = futures::stream::iter(questions.into_iter().take(QUESTIONS)).map(one).buffer_unordered(AT_ONCE);
    let mut found = HashMap::new();
    while let Ok(Some(answer)) = tokio::time::timeout_at(end, all.next()).await {
        found.extend(answer?);
    }
    Ok(found)
}

impl Access {
    /// Finds where the user may list `kinds`, of which each says whether it is in namespaces. The first ones are the most important.
    /// With `strict` a request that fails is an error. Without it the kind stays visible.
    pub(crate) async fn load(client: &Client, namespaces: &[String], kinds: &[(ApiResource, bool)], strict: bool) -> Result<Self> {
        if optional(may(client, listing(&("*".into(), "*".into()), None)).await, strict)?.flatten() == Some(true) {
            return Ok(Self::default());
        }
        let mut reviews = futures::stream::iter(namespaces.to_vec()).map(|n| rules(client, n, strict)).buffer_unordered(AT_ONCE);
        let mut by_namespace = Vec::new();
        while let Some(review) = reviews.next().await {
            by_namespace.push(review?);
        }
        let end = Instant::now() + TIME;
        // The rules of a namespace contain those for the whole cluster. So a kind that a namespace surely refuses is not open everywhere.
        let mut kinds: Vec<_> = kinds.iter().map(|(api, namespaced)| (name(api), *namespaced)).collect();
        let mut seen = HashSet::new();
        kinds.retain(|(kind, _)| seen.insert(kind.clone()));
        let gets = kinds.iter().filter(|(kind, _)| by_namespace.iter().any(|(_, rules)| rules.allow("get", kind))).map(|(kind, _)| kind.clone()).collect();
        let is_possible = |kind: &Name| by_namespace.iter().all(|(_, rules)| !rules.complete || rules.allow("list", kind));
        let whole = kinds.iter().filter(|(kind, _)| is_possible(kind)).map(|(kind, _)| (kind.clone(), None)).collect();
        let whole = answers(client, whole, end, strict).await?;
        // `None` here: the server did not tell, so the list itself will.
        let everywhere = |kind: &Name| if is_possible(kind) { whole.get(&(kind.clone(), None)).copied() } else { Some(false) };

        let is_open = |rules: &Rules, kind: &Name| !rules.complete && !rules.allow("list", kind);
        let parts = kinds.iter().filter(|(kind, namespaced)| *namespaced && everywhere(kind) == Some(false));
        let single = parts.flat_map(|(kind, _)| by_namespace.iter().filter(|(_, rules)| is_open(rules, kind)).map(|(n, _)| (kind.clone(), Some(n.clone())))).collect();
        let single = answers(client, single, end, strict).await?;

        let mut lists = HashMap::new();
        for (kind, namespaced) in &kinds {
            let place = match everywhere(kind) {
                Some(true) | None => Place::Everywhere,
                Some(false) if !namespaced => continue,
                Some(false) => Place::In(by_namespace.iter().filter(|(n, rules)| rules.allow("list", kind) || is_open(rules, kind) && single.get(&(kind.clone(), Some(n.clone()))) != Some(&false)).map(|(n, _)| n.clone()).collect()),
            };
            if place != Place::In(BTreeSet::new()) {
                lists.insert(kind.clone(), place);
            }
        }
        let all_shown = kinds.iter().any(|(kind, namespaced)| *namespaced && everywhere(kind) == Some(true));
        // A usual kind without an answer keeps its namespace. There can be hundreds of custom kinds, so only a clear yes counts for them.
        let is_shown = |namespace: &String, rules: &Rules| {
            kinds.iter().filter(|(_, namespaced)| *namespaced).any(|(kind, _)| {
                rules.allow("list", kind) || !rules.complete && single.get(&(kind.clone(), Some(namespace.clone()))).copied().unwrap_or(BUILT_IN.contains(&&*kind.0))
            })
        };
        let shown = (!all_shown).then(|| by_namespace.iter().filter(|(n, rules)| is_shown(n, rules)).map(|(n, _)| n.clone()).collect());
        Ok(Self(Some(Known { lists, gets, shown })))
    }

    /// Whether each kind is only in some namespaces, so that Rens has to know their names.
    pub(crate) fn is_by_namespace(&self) -> bool {
        self.0.as_ref().is_some_and(|known| known.shown.is_some())
    }

    pub(crate) fn may_list(&self, api: &ApiResource) -> bool {
        self.0.as_ref().is_none_or(|known| known.lists.contains_key(&name(api)))
    }

    /// Whether the user may read single objects of this kind in some place.
    pub(crate) fn may_get(&self, api: &ApiResource) -> bool {
        self.0.as_ref().is_none_or(|known| known.gets.contains(&name(api)))
    }

    /// Whether the user can see something in this namespace. A namespace that is new here is for the next check.
    pub(crate) fn shows(&self, namespace: &str) -> bool {
        self.0.as_ref().and_then(|known| known.shown.as_ref()).is_none_or(|shown| shown.contains(namespace))
    }

    /// Those of `selected` where the user may list the kind. An empty list means the whole cluster, and `None` means nowhere.
    pub(crate) fn narrow(&self, api: &ApiResource, selected: &[String]) -> Option<Vec<String>> {
        let Some(known) = &self.0 else { return Some(selected.to_vec()) };
        match known.lists.get(&name(api))? {
            Place::Everywhere => Some(selected.to_vec()),
            Place::In(names) if selected.is_empty() => Some(names.iter().cloned().collect()),
            Place::In(names) => Some(selected.iter().filter(|n| names.contains(*n)).cloned().collect()).filter(|left: &Vec<_>| !left.is_empty()),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::{Value, json};

    use super::*;
    use crate::cluster::RUNTIME;
    use crate::json::Json;
    use crate::kinds::KINDS;

    /// A server that answers only questions about rights. `rules` gets a namespace. `may` gets a verb, a resource and a namespace.
    fn server(rules: impl Fn(&str) -> Value + Clone + Send + Sync + 'static, may: impl Fn(&str, &str, &str) -> Option<bool> + Clone + Send + Sync + 'static) -> (Client, Arc<AtomicUsize>) {
        let count = Arc::new(AtomicUsize::new(0));
        let asked = count.clone();
        let service = tower::service_fn(move |request: http::Request<kube::client::Body>| {
            let (rules, may, asked) = (rules.clone(), may.clone(), asked.clone());
            async move {
                let is_rules = request.uri().path().ends_with("selfsubjectrulesreviews");
                let body: Value = serde_json::from_slice(&request.into_body().collect_bytes().await.unwrap()).unwrap();
                let status = if is_rules {
                    rules(body.str("/spec/namespace"))
                } else {
                    asked.fetch_add(1, Ordering::Relaxed);
                    let of = |field| body.str(&format!("/spec/resourceAttributes/{field}"));
                    match may(of("verb"), of("resource"), of("namespace")) {
                        Some(allowed) => json!({"allowed": allowed}),
                        None => std::future::pending().await,
                    }
                };
                let kind = if is_rules { "SelfSubjectRulesReview" } else { "SelfSubjectAccessReview" };
                let answer = json!({"apiVersion": "authorization.k8s.io/v1", "kind": kind, "spec": {}, "status": status});
                Ok::<_, std::convert::Infallible>(http::Response::new(kube::client::Body::from(answer.to_string().into_bytes())))
            }
        });
        let _context = RUNTIME.enter();
        (Client::new(service, "default"), count)
    }

    fn rule(resources: &[&str], verbs: &[&str]) -> Value {
        json!({"apiGroups": ["*"], "resources": resources, "verbs": verbs})
    }

    fn told(rules: &[Value], incomplete: bool) -> Value {
        json!({"resourceRules": rules, "nonResourceRules": [], "incomplete": incomplete})
    }

    fn api(kind: &str) -> ApiResource {
        KINDS.iter().find(|k| k.api.kind == kind).unwrap().api.clone()
    }

    fn load(client: &Client, namespaces: &[&str]) -> Access {
        let kinds: Vec<_> = ["Pod", "Secret", "Node", "ConfigMap"].iter().map(|kind| KINDS.iter().find(|k| k.api.kind == **kind).unwrap()).map(|k| (k.api.clone(), k.namespaced)).collect();
        let namespaces: Vec<_> = namespaces.iter().map(|n| (*n).to_owned()).collect();
        RUNTIME.block_on(Access::load(client, &namespaces, &kinds, false)).unwrap()
    }

    fn places(access: &Access, kind: &str, selected: &[&str]) -> Option<Vec<String>> {
        access.narrow(&api(kind), &selected.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn a_user_who_may_read_all_gets_one_question() {
        let (client, count) = server(|_| panic!("no need to ask for rules"), |_, resource, _| Some(resource == "*"));
        let access = load(&client, &["a"]);
        assert_eq!(count.load(Ordering::Relaxed), 1);
        assert!(access.may_list(&api("Node")) && access.shows("new"));
        assert_eq!(places(&access, "Pod", &[]), Some(Vec::new()));
    }

    #[test]
    fn a_role_opens_only_its_own_namespaces() {
        // All in `a`, the pods in `b`, one secret by its name in `c`, and nothing in `d`.
        let rules = |namespace: &str| match namespace {
            "a" => told(&[rule(&["*"], &["*"])], false),
            "b" => told(&[rule(&["pods"], &["get", "list"])], false),
            "c" => told(&[json!({"apiGroups": [""], "resources": ["secrets"], "verbs": ["get", "list"], "resourceNames": ["one"]})], false),
            _ => told(&[], false),
        };
        let (client, count) = server(rules, |_, _, _| Some(false));
        let access = load(&client, &["a", "b", "c", "d"]);
        // The rules told all.
        assert_eq!(count.load(Ordering::Relaxed), 1);
        assert_eq!(places(&access, "Pod", &[]), Some(vec!["a".into(), "b".into()]));
        assert_eq!(places(&access, "Pod", &["b", "d"]), Some(vec!["b".into()]));
        // Never an empty list here, because that is the whole cluster.
        assert_eq!(places(&access, "Pod", &["c", "d"]), None);
        assert_eq!(places(&access, "Secret", &[]), Some(vec!["a".into()]));
        // A role in a namespace does not open the kinds of the cluster.
        assert!(!access.may_list(&api("Node")) && access.may_get(&api("Secret")));
        assert_eq!(["a", "b", "c", "d"].map(|n| access.shows(n)), [true, true, false, false]);
        // With `a` alone the rules look like those of an administrator, so the server must tell.
        let access = load(&client, &["a"]);
        assert!(!access.may_list(&api("Node")));
        assert_eq!(places(&access, "Pod", &[]), Some(vec!["a".into()]));
    }

    #[test]
    fn a_kind_of_the_whole_cluster_shows_all_namespaces() {
        let (client, _) = server(|_| told(&[rule(&["pods", "nodes"], &["list"])], false), |_, resource, _| Some(resource == "pods"));
        let access = load(&client, &["a", "b"]);
        assert_eq!(places(&access, "Pod", &[]), Some(Vec::new()));
        assert!(access.shows("a") && access.shows("new") && !access.may_list(&api("Node")) && !access.may_list(&api("Secret")));
        // The right to read the nodes shows no namespace.
        let (client, _) = server(|_| told(&[rule(&["nodes"], &["list"])], false), |_, resource, _| Some(resource == "nodes"));
        let access = load(&client, &["a"]);
        assert!(access.may_list(&api("Node")) && !access.shows("a"));
    }

    #[test]
    fn rules_that_are_not_complete_need_questions() {
        let (client, _) = server(|_| told(&[], true), |_, resource, namespace| Some((resource, namespace) == ("pods", "a")));
        let access = load(&client, &["a", "b"]);
        assert_eq!(places(&access, "Pod", &[]), Some(vec!["a".into()]));
        assert!(!access.may_list(&api("Secret")) && access.shows("a") && !access.shows("b"));
    }

    #[test]
    fn a_kind_without_an_answer_keeps_its_namespace() {
        // A clear no for all kinds but one.
        let (client, _) = server(|_| told(&[], true), |_, resource, namespace| (resource != "configmaps" || namespace.is_empty()).then_some(false));
        let access = load(&client, &["a"]);
        assert!(access.shows("a") && !access.may_list(&api("Pod")));
        assert_eq!(places(&access, "ConfigMap", &[]), Some(vec!["a".into()]));
    }

    #[test]
    fn a_slow_server_hides_nothing() {
        let start = std::time::Instant::now();
        // Only the first question gets an answer.
        let (client, _) = server(|_| told(&[], true), |_, resource, _| (resource == "*").then_some(false));
        let access = load(&client, &["a"]);
        assert!(start.elapsed() < TIME + Duration::from_secs(2));
        assert!(access.may_list(&api("Node")) && access.may_list(&api("Secret")) && access.shows("a"));
        assert_eq!(places(&access, "Pod", &[]), Some(Vec::new()));
    }
}
