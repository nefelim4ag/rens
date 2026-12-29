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
use crate::cluster::{optional, timed};

/// How many requests run at the same time.
const AT_ONCE: usize = 16;

/// The most questions about the kinds that are not `MAIN`, and the time for all questions. The user waits for this.
const QUESTIONS: usize = 1000;
const TIME: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 5 });

/// The kinds that most roles in a namespace allow. The questions about them come first.
const MAIN: [(&str, &str); 5] = [("", "pods"), ("apps", "deployments"), ("", "configmaps"), ("", "services"), ("", "secrets")];

/// The right to list one of these in the whole cluster opens all namespaces. Many roles allow another kind there, such as the services or the events, and the work of the user is still only in a few.
const WORK: [(&str, &str); 2] = [("", "pods"), ("apps", "deployments")];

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
    /// The namespaces where the role allows more than in the whole cluster. `None` when all of them show.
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
    let one = |question: (Name, Option<String>)| async move {
        let answer = may(client, listing(&question.0, question.1.as_deref())).await;
        optional(answer, strict).map(|answer| answer.flatten().map(|answer| (question, answer)))
    };
    let mut all = futures::stream::iter(questions).map(one).buffer_unordered(AT_ONCE);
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
        let is_main = |kind: &Name| MAIN.contains(&(kind.0.as_str(), kind.1.as_str()));
        kinds.sort_by_key(|(kind, _)| !is_main(kind));
        let is_possible = |kind: &Name| by_namespace.iter().all(|(_, rules)| !rules.complete || rules.allow("list", kind));
        // shortcut: questions after the first 1000 stay open, and such a kind is shown. Ask by group if a role needs more of them.
        let of_cluster = |main: bool| kinds.iter().filter(|(kind, _)| is_main(kind) == main && is_possible(kind)).map(|(kind, _)| (kind.clone(), None)).take(QUESTIONS).collect();
        let is_open = |rules: &Rules, kind: &Name| !rules.complete && !rules.allow("list", kind);
        // The main kinds tell which namespaces are important, so the time goes to them first.
        let mut whole = answers(client, of_cluster(true), end, strict).await?;
        let refused: Vec<_> = kinds.iter().filter(|(kind, _)| is_main(kind) && whole.get(&(kind.clone(), None)) == Some(&false)).map(|(kind, _)| kind).collect();
        // One namespace after another: when the time ends, only the few that Rens asks about at that moment have a part of the answers. Only the time limits these questions, because they decide what is hidden.
        let first = by_namespace.iter().flat_map(|(n, rules)| refused.iter().filter(|kind| is_open(rules, kind)).map(|kind| ((*kind).clone(), Some(n.clone())))).collect();
        let mut single = answers(client, first, end, strict).await?;
        whole.extend(answers(client, of_cluster(false), end, strict).await?);
        // `None` here: the server did not tell, so the list itself will.
        let everywhere = |kind: &Name| if is_possible(kind) { whole.get(&(kind.clone(), None)).copied() } else { Some(false) };

        // A namespace that refuses the main kinds comes last.
        let mut order: Vec<_> = by_namespace.iter().collect();
        order.sort_by_key(|(n, rules)| {
            !kinds.iter().filter(|(kind, _)| is_main(kind)).any(|(kind, _)| rules.allow("list", kind) || single.get(&(kind.clone(), Some(n.clone()))) == Some(&true))
        });
        let rest: Vec<_> = kinds.iter().filter(|(kind, namespaced)| *namespaced && !is_main(kind) && everywhere(kind) == Some(false)).map(|(kind, _)| kind).collect();
        let parts = order.iter().flat_map(|(n, rules)| rest.iter().filter(|kind| is_open(rules, kind)).map(|kind| ((*kind).clone(), Some(n.clone())))).take(QUESTIONS).collect();
        single.extend(answers(client, parts, end, strict).await?);

        // What the role allows in the whole cluster, or perhaps there, says nothing about one namespace.
        let own: Vec<_> = kinds.iter().filter(|(kind, namespaced)| *namespaced && (everywhere(kind) == Some(false) || is_main(kind) && everywhere(kind).is_none())).map(|(kind, _)| kind).collect();
        let is_shown = |namespace: &String, rules: &Rules| {
            let told = |kind: &Name| single.get(&(kind.clone(), Some(namespace.clone()))).copied();
            // shortcut: a namespace with a part of the answers can get hidden when the time ends. Keep `unknown` next to yes and no if users miss one.
            // Without any answer about a main kind perhaps the server is only slow. A refusal of another kind does not tell enough.
            let is_unknown = || !own.iter().any(|kind| is_main(kind) && told(kind).is_some());
            own.iter().any(|kind| rules.allow("list", kind)) || !rules.complete && (is_unknown() || own.iter().any(|kind| told(kind) == Some(true)))
        };
        let shown: BTreeSet<_> = by_namespace.iter().filter(|(n, rules)| is_shown(n, rules)).map(|(n, _)| n.clone()).collect();
        let opens = |kind: &Name| WORK.contains(&(kind.0.as_str(), kind.1.as_str()));
        // Without a namespace of its own the user would see nothing, so then each kind opens all.
        let is_wide = |all: bool| kinds.iter().any(|(kind, namespaced)| *namespaced && (all || opens(kind)) && everywhere(kind) == Some(true));
        let shown = Some(shown).filter(|shown| !is_wide(shown.is_empty()));

        let mut lists = HashMap::new();
        for (kind, namespaced) in &kinds {
            let place = match everywhere(kind) {
                Some(true) | None => Place::Everywhere,
                Some(false) if !namespaced => continue,
                Some(false) => Place::In(by_namespace.iter().filter(|(n, rules)| rules.allow("list", kind) || is_open(rules, kind) && single.get(&(kind.clone(), Some(n.clone()))).copied().unwrap_or(shown.as_ref().is_none_or(|shown| shown.contains(n)))).map(|(n, _)| n.clone()).collect()),
            };
            if place != Place::In(BTreeSet::new()) {
                lists.insert(kind.clone(), place);
            }
        }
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

    /// Shows these namespaces too, because the user named them.
    pub(crate) fn show(&mut self, names: &[String]) {
        if let Some(shown) = self.0.as_mut().and_then(|known| known.shown.as_mut()) {
            shown.extend(names.iter().cloned());
        }
    }

    /// Those of `selected` where the user may list the kind. An empty list means the whole cluster, and `None` means nowhere.
    pub(crate) fn narrow(&self, api: &ApiResource, selected: &[String]) -> Option<Vec<String>> {
        let Some(known) = &self.0 else { return Some(selected.to_vec()) };
        let names = match (known.lists.get(&name(api))?, &known.shown) {
            (Place::In(names), _) => names,
            // The filter does not show the other namespaces, so their objects stay out too. An older choice of the user can still name one.
            (Place::Everywhere, Some(shown)) => shown,
            (Place::Everywhere, None) => return Some(selected.to_vec()),
        };
        let left: Vec<_> = if selected.is_empty() { names.iter().cloned().collect() } else { selected.iter().filter(|n| names.contains(*n)).cloned().collect() };
        Some(left).filter(|left| !left.is_empty())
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
        let kinds: Vec<_> = ["Pod", "Secret", "Node", "ConfigMap", "Event"].iter().map(|kind| KINDS.iter().find(|k| k.api.kind == **kind).unwrap()).map(|k| (k.api.clone(), k.namespaced)).collect();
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
    fn a_kind_without_an_answer_shows_only_in_the_namespaces_of_the_user() {
        // The pods only in `a`, and never an answer about the config maps in a namespace.
        let (client, _) = server(|_| told(&[], true), |_, resource, namespace| (resource != "configmaps" || namespace.is_empty()).then_some((resource, namespace) == ("pods", "a")));
        let access = load(&client, &["a", "b"]);
        assert!(access.shows("a") && !access.shows("b"));
        assert_eq!(places(&access, "ConfigMap", &[]), Some(vec!["a".into()]));
    }

    #[test]
    fn a_small_right_in_the_whole_cluster_opens_no_namespace() {
        let events = || rule(&["events"], &["list"]);
        let rules = move |namespace: &str| if namespace == "a" { told(&[events(), rule(&["pods"], &["list"])], false) } else { told(&[events()], false) };
        let (client, _) = server(rules, |_, resource, namespace| Some(resource == "events" && namespace.is_empty()));
        let mut access = load(&client, &["a", "b"]);
        assert!(access.shows("a") && !access.shows("b") && access.may_list(&api("Event")));
        assert_eq!(places(&access, "Event", &[]), Some(vec!["a".into()]));
        // The user chose `b` before the role changed.
        assert_eq!(places(&access, "Event", &["a", "b"]), Some(vec!["a".into()]));
        assert_eq!(places(&access, "Event", &["b"]), None);
        // The user named `b` in the settings, so the filter offers it.
        access.show(&["b".into()]);
        assert_eq!(places(&access, "Event", &["b"]), Some(vec!["b".into()]));
        assert_eq!(places(&access, "Pod", &["b"]), None);
        // Without a namespace of its own the user would see nothing.
        let access = load(&client, &["b", "c"]);
        assert!(access.shows("b") && access.shows("c"));
        assert_eq!(places(&access, "Event", &[]), Some(Vec::new()));
    }

    #[test]
    fn the_services_of_the_whole_cluster_open_no_namespace() {
        // As on EKS: the rules are not complete, the services are everywhere, and the pods and the deployments only in `a`.
        let kinds: Vec<_> = KINDS.iter().map(|k| (k.api.clone(), k.namespaced)).collect();
        let load = |wide: &'static str| {
            let rules = move |namespace: &str| if namespace == "a" { told(&[rule(&[wide, "pods", "deployments"], &["list"])], true) } else { told(&[rule(&[wide], &["list"])], true) };
            let (client, _) = server(rules, move |_, resource, namespace| Some(resource == wide || namespace == "a" && ["pods", "deployments"].contains(&resource)));
            RUNTIME.block_on(Access::load(&client, &["a".into(), "b".into()], &kinds, false)).unwrap()
        };
        for wide in ["services", "configmaps", "secrets"] {
            let access = load(wide);
            assert!(access.shows("a") && !access.shows("b"), "{wide}");
            assert_eq!((places(&access, "Pod", &[]), places(&access, "Service", &[]).is_some()), (Some(vec!["a".into()]), wide == "services"));
        }
        for wide in ["pods", "deployments"] {
            assert!(load(wide).shows("b"), "{wide}");
        }
    }

    #[test]
    fn each_kind_stays_in_the_namespaces_of_the_user() {
        // The role allows all kinds but the main ones in the whole cluster, for example the jobs and the cron jobs. The pods are only in `a`.
        let is_main = |resource: &str| MAIN.iter().any(|(_, plural)| *plural == resource);
        for incomplete in [false, true] {
            let others: Vec<_> = KINDS.iter().map(|k| &*k.api.plural).filter(|plural| !is_main(plural)).collect();
            let others = rule(&others, &["list"]);
            let rules = move |namespace: &str| if namespace == "a" { told(&[others.clone(), rule(&["pods"], &["list"])], incomplete) } else { told(std::slice::from_ref(&others), incomplete) };
            let (client, _) = server(rules, move |_, resource, namespace| Some(resource != "*" && if is_main(resource) { (resource, namespace) == ("pods", "a") } else { true }));
            let kinds: Vec<_> = KINDS.iter().map(|k| (k.api.clone(), k.namespaced)).collect();
            let access = RUNTIME.block_on(Access::load(&client, &["a".into(), "b".into()], &kinds, false)).unwrap();
            assert!(access.shows("a") && !access.shows("b"));
            for kind in KINDS.iter().filter(|k| k.namespaced) {
                let wanted = (kind.api.plural == "pods" || !is_main(&kind.api.plural)).then(|| vec!["a".to_owned()]);
                assert_eq!(access.narrow(&kind.api, &[]), wanted, "{}", kind.api.kind);
            }
        }
    }

    #[test]
    fn many_namespaces_do_not_hide_the_ones_of_the_user() {
        // A webhook tells no rules. There are more questions than Rens may ask.
        let names: Vec<_> = (0..150).map(|n| format!("n{n}")).collect();
        let (client, _) = server(|_| told(&[], true), |_, resource, namespace| Some(matches!((resource, namespace), ("pods", "n7") | ("secrets", "n149"))));
        let kinds: Vec<_> = KINDS.iter().map(|k| (k.api.clone(), k.namespaced)).collect();
        let access = RUNTIME.block_on(Access::load(&client, &names, &kinds, false)).unwrap();
        assert_eq!(names.iter().filter(|n| access.shows(n)).collect::<Vec<_>>(), ["n7", "n149"]);
        // No list asks a namespace that is hidden.
        assert!(KINDS.iter().filter(|k| k.namespaced).all(|k| access.narrow(&k.api, &[]).is_none_or(|names| !names.is_empty() && names.iter().all(|n| access.shows(n)))));
    }

    #[test]
    fn the_last_of_many_namespaces_stays() {
        // The main kinds alone need more than 1000 questions.
        let names: Vec<_> = (0..300).map(|n| format!("n{n}")).collect();
        let (client, _) = server(|_| told(&[], true), |_, resource, namespace| Some((resource, namespace) == ("secrets", "n299")));
        let kinds: Vec<_> = KINDS.iter().map(|k| (k.api.clone(), k.namespaced)).collect();
        let access = RUNTIME.block_on(Access::load(&client, &names, &kinds, false)).unwrap();
        assert_eq!(names.iter().filter(|n| access.shows(n)).collect::<Vec<_>>(), ["n299"]);
        assert_eq!(places(&access, "Secret", &[]), Some(vec!["n299".into()]));
    }

    #[test]
    fn a_namespace_without_an_answer_about_the_main_kinds_stays() {
        // In `b` the server tells only about the events.
        let (client, _) = server(|_| told(&[], true), |_, resource, namespace| Some((resource, namespace) == ("pods", "a")));
        let failing = |namespace: &str, resource: &str| namespace == "b" && resource != "events";
        let service = tower::service_fn(move |request: http::Request<kube::client::Body>| {
            let client = client.clone();
            async move {
                let (parts, body) = request.into_parts();
                let bytes = body.collect_bytes().await.unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                if failing(body.str("/spec/resourceAttributes/namespace"), body.str("/spec/resourceAttributes/resource")) {
                    let status = json!({"kind": "Status", "apiVersion": "v1", "status": "Failure", "message": "no", "code": 500});
                    return Ok(http::Response::builder().status(500).body(kube::client::Body::from(status.to_string().into_bytes())).unwrap());
                }
                client.send(http::Request::from_parts(parts, bytes.to_vec().into())).await
            }
        });
        let _context = RUNTIME.enter();
        let access = load(&Client::new(service, "default"), &["a", "b"]);
        assert!(access.shows("a") && access.shows("b"));
    }

    #[test]
    fn a_slow_server_hides_nothing() {
        let start = std::time::Instant::now();
        // Only the first question gets an answer.
        let (client, _) = server(|_| told(&[], true), |_, resource, _| (resource == "*").then_some(false));
        let access = load(&client, &["a"]);
        assert!(start.elapsed() < TIME + Duration::from_secs(2));
        assert!(access.may_list(&api("Node")) && access.may_list(&api("Secret")) && access.shows("a"));
        assert_eq!(places(&access, "Pod", &[]), Some(vec!["a".into()]));
    }
}
