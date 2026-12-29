//! Connects to a cluster and finds what the user may see in it.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures::StreamExt;
use k8s_openapi::api::authorization::v1::{
    ResourceAttributes, ResourceRule, SelfSubjectAccessReview, SelfSubjectAccessReviewSpec, SelfSubjectRulesReview, SelfSubjectRulesReviewSpec, SubjectAccessReviewStatus,
};
use k8s_openapi::api::core::v1::Namespace;
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
pub use kube::api::ApiResource;
use kube::api::{DynamicObject, ListParams, PartialObjectMeta, PostParams};
use kube::discovery::{Discovery, Scope};
use kube::{Api, Client, ResourceExt};

use crate::connection::Connection;
use crate::kinds::{KINDS, Kind, Menu};
use crate::rights::Rights;
use crate::shared::Watches;
use crate::shell_env::Env;
use crate::state::ClusterSettings;
use crate::{Error, Result};

/// Network work runs here, away from the thread that draws.
#[expect(clippy::expect_used, reason = "without threads or sockets at start-up nothing in the app can work")]
pub static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .thread_name("rens-net")
        .enable_all()
        .build()
        .expect("the system refused to start threads")
});

#[derive(Clone)]
pub struct Cluster {
    pub client: Client,
    pub version: String,
    /// May create anything in `kube-system`.
    pub admin: bool,
    /// Empty when the user may not list namespaces and did not name any.
    pub namespaces: Vec<String>,
    /// The namespaces come from the settings or the context, not from the cluster.
    pub namespaces_are_fixed: bool,
    /// The kinds the cluster serves and the user may list, in the order of the sidebar.
    pub kinds: Vec<Arc<Kind>>,
    /// Custom resources by group. Their columns are known only after `custom_kind`.
    pub custom: Vec<CustomResource>,
    pub connection: Connection,
    pub watches: Watches,
    /// `false` when the user does not want such questions.
    pub(crate) asks_rights: bool,
    pub(crate) rights: Arc<Rights>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CustomResource {
    pub api: ApiResource,
    pub namespaced: bool,
}

impl CustomResource {
    pub fn crd_name(&self) -> String {
        format!("{}.{}", self.api.plural, self.api.group)
    }
}

/// `progress` gets short texts for the connection screen.
pub async fn connect(path: &Path, context: &str, settings: &ClusterSettings, env: &Env, progress: impl Fn(&str)) -> Result<Cluster> {
    let connection = Connection::open(path, context, settings, env, &progress).await?;
    let client = connection.client();

    progress("Connecting to the API server ...");
    let version = timed(client.apiserver_version()).await?.git_version;

    progress("Checking permissions ...");
    let watches = Watches::of(connection.span.clone());
    load(client, connection, watches, version, settings, false).await
}

/// Reads what the cluster has and what the user may do.
/// With `strict` a part that does not answer is an error. Without it that part stays empty, so the user can connect.
async fn load(client: Client, connection: Connection, watches: Watches, version: String, settings: &ClusterSettings, strict: bool) -> Result<Cluster> {
    let context_namespace = &*connection.namespace;
    let namespaces = async {
        if !settings.accessible_namespaces.is_empty() {
            return Ok((settings.accessible_namespaces.clone(), true));
        }
        let list = timed(Api::<PartialObjectMeta<Namespace>>::all(client.clone()).list_metadata(&ListParams::default())).await;
        Ok(match optional(list, strict)? {
            Some(list) => (list.iter().map(ResourceExt::name_any).collect(), false),
            // `default` here means that the context names no namespace.
            None if context_namespace != "default" => (vec![context_namespace.to_owned()], true),
            None => (Vec::new(), true),
        })
    };
    let all = ListParams::default();
    let crds = Api::<PartialObjectMeta<CustomResourceDefinition>>::all(client.clone());
    let (admin, (namespaces, namespaces_are_fixed), discovery, crds) = tokio::try_join!(
        may_create_all(&client, strict),
        namespaces,
        discover(&client),
        async { optional(timed(crds.list_metadata(&all)).await, strict) },
    )?;
    let rules = if settings.preferences.skip_namespace_authorization_check {
        Rules::All
    } else {
        Rules::load(&client, &namespaces, strict).await?
    };
    let crds = crds.map(|list| list.iter().map(ResourceExt::name_any).collect()).unwrap_or_default();
    let (kinds, custom) = visible(&discovery, &rules, &crds);
    Ok(Cluster { client, version, admin, namespaces, namespaces_are_fixed, kinds, custom, connection, watches, asks_rights: !settings.preferences.skip_namespace_authorization_check, rights: Arc::default() })
}

/// `None` when the user may not read this, and without `strict` after each error.
fn optional<T>(answer: Result<T>, strict: bool) -> Result<Option<T>> {
    match answer {
        Ok(answer) => Ok(Some(answer)),
        Err(error) if strict && !matches!(error, Error::Forbidden(_)) => Err(error),
        Err(_) => Ok(None),
    }
}

/// The API server answers these requests at once, so a slow one means a dead connection.
pub(crate) async fn timed<T>(request: impl Future<Output = kube::Result<T>>) -> Result<T> {
    match tokio::time::timeout(Duration::from_secs(30), request).await {
        Ok(answer) => Ok(answer?),
        Err(_) => Err(Error::Kube("the API server did not answer in 30 s".into())),
    }
}

async fn discover(client: &Client) -> Result<Discovery> {
    // Servers before 1.26 do not know the aggregated form.
    match timed(Discovery::new(client.clone()).run_aggregated()).await {
        Ok(found) if found.has_group("") => Ok(found),
        _ => timed(Discovery::new(client.clone()).run()).await,
    }
}

async fn may_create_all(client: &Client, strict: bool) -> Result<bool> {
    let attributes = ResourceAttributes {
        namespace: Some("kube-system".into()),
        resource: Some("*".into()),
        verb: Some("create".into()),
        ..Default::default()
    };
    Ok(optional(allowed(client, attributes).await, strict)?.unwrap_or_default())
}

/// Asks the API server whether the user has this right.
pub(crate) async fn allowed(client: &Client, right: ResourceAttributes) -> Result<bool> {
    Ok(review(client, right).await?.is_some_and(|s| s.allowed))
}

pub(crate) async fn review(client: &Client, right: ResourceAttributes) -> Result<Option<SubjectAccessReviewStatus>> {
    let review = SelfSubjectAccessReview {
        spec: SelfSubjectAccessReviewSpec { resource_attributes: Some(right), ..Default::default() },
        ..Default::default()
    };
    let answer = timed(Api::<SelfSubjectAccessReview>::all(client.clone()).create(&PostParams::default(), &review)).await?;
    Ok(answer.status)
}

/// What the user may list, as the API server reports it.
enum Rules {
    All,
    Some(Vec<ResourceRule>),
}

impl Rules {
    async fn load(client: &Client, namespaces: &[String], strict: bool) -> Result<Self> {
        let review = |namespace: String| async move {
            let spec = SelfSubjectRulesReviewSpec { namespace: Some(namespace) };
            let review = SelfSubjectRulesReview { spec, ..Default::default() };
            timed(Api::<SelfSubjectRulesReview>::all(client.clone()).create(&PostParams::default(), &review)).await
        };
        let mut rules = Vec::new();
        // The rules of one namespace contain the rules for the whole cluster.
        let names = if namespaces.is_empty() { vec!["default".to_owned()] } else { namespaces.to_vec() };
        let mut answers = futures::stream::iter(names).map(review).buffer_unordered(5);
        while let Some(answer) = answers.next().await {
            match optional(answer, strict)?.and_then(|r| r.status) {
                // Webhook authorizers cannot list rules. Then all kinds are shown, and a list shows its own error.
                None => return Ok(Self::All),
                Some(status) if status.incomplete => return Ok(Self::All),
                Some(status) => rules.extend(status.resource_rules),
            }
            if rules.iter().any(|r| allows(r, "*", "*")) {
                return Ok(Self::All);
            }
        }
        Ok(Self::Some(rules))
    }

    fn may_list(&self, api: &ApiResource) -> bool {
        match self {
            Self::All => true,
            Self::Some(rules) => rules.iter().any(|r| allows(r, &api.group, &api.plural)),
        }
    }
}

fn allows(rule: &ResourceRule, group: &str, resource: &str) -> bool {
    let has = |list: &Option<Vec<String>>, item: &str| list.as_ref().is_none_or(|l| l.iter().any(|x| x == "*" || x == item));
    has(&rule.api_groups, group) && has(&rule.resources, resource) && rule.verbs.iter().any(|v| v == "*" || v == "list")
}

fn visible(discovery: &Discovery, rules: &Rules, crds: &HashSet<String>) -> (Vec<Arc<Kind>>, Vec<CustomResource>) {
    let kinds = KINDS
        .iter()
        .filter_map(|kind| {
            let group = discovery.get(&kind.api.group)?;
            // The version Rens is written for, or the newest one the cluster has.
            let versions = std::iter::once(&*kind.api.version).chain(group.versions());
            let api = versions.flat_map(|v| group.versioned_resources(v)).map(|(api, _)| api).find(|api| api.kind == kind.api.kind)?;
            rules.may_list(&api).then(|| if api == kind.api { kind.clone() } else { Arc::new(kind.with_api(api)) })
        })
        .collect();
    let mut found = HashMap::new();
    for group in discovery.groups() {
        for (api, capabilities) in group.resources_by_stability() {
            let custom = CustomResource { namespaced: capabilities.scope == Scope::Namespaced, api };
            let name = custom.crd_name();
            if crds.contains(&name) && rules.may_list(&custom.api) {
                found.insert(name, custom);
            }
        }
    }
    let mut custom: Vec<_> = found.into_values().collect();
    custom.sort_by(|a, b| (&a.api.group, &a.api.kind).cmp(&(&b.api.group, &b.api.kind)));
    (kinds, custom)
}

impl Cluster {
    /// The cluster as it is now, through the same connection.
    pub async fn refresh(&self, settings: &ClusterSettings) -> Result<Self> {
        let version = timed(self.client.apiserver_version()).await?.git_version;
        let new = load(self.client.clone(), self.connection.clone(), self.watches.clone(), version, settings, true).await?;
        Ok(Self { rights: Arc::new(self.rights.renewed()), ..new })
    }

    /// The API of an object, when the cluster has it and the user may list it.
    pub fn api(&self, api_version: &str, kind: &str) -> Option<&ApiResource> {
        let group = crate::kinds::group_of(api_version);
        let custom = || self.custom.iter().map(|c| &c.api).find(|a| a.group == group && a.kind == kind);
        self.kind(group, kind).map(|k| &k.api).or_else(custom)
    }

    pub fn kind(&self, group: &str, kind: &str) -> Option<&Arc<Kind>> {
        self.kinds.iter().find(|k| k.api.kind == kind && k.api.group == group)
    }

    /// Reads the CRD of a custom resource for its columns.
    pub async fn custom_kind(&self, resource: &CustomResource) -> Result<Kind> {
        let crd = KINDS.iter().find(|k| k.menu == Menu::Custom).ok_or_else(|| Error::Invalid("no kind for CRDs".into()))?;
        let object = timed(Api::<DynamicObject>::all_with(self.client.clone(), &crd.api).get(&resource.crd_name())).await?;
        let object = serde_json::to_value(object).map_err(|e| Error::Kube(e.to_string()))?;
        Kind::custom(&object).ok_or_else(|| Error::Kube(format!("{} is not served by the cluster", resource.crd_name())))
    }
}

/// A distribution that has its own logo, as Freelens detects it.
pub fn distribution(version: &str, server: &str) -> &'static str {
    let version = version.to_lowercase();
    let known = [
        ("gke", "gke"), ("eks", "eks"), ("iks", "iks"), ("k3s", "k3s"), ("k0s", "k0s"), ("rke2", "rke2"), ("aliyun", "alibaba"),
        ("-tke", "tencent"), ("vmware", "vmware"), ("mirantis", "mirantis"), ("docker", "docker-desktop"),
    ];
    if let Some((_, name)) = known.iter().find(|(mark, _)| version.contains(mark)) {
        return name;
    }
    let hosts = [("azmk8s.io", "aks"), ("k8s.ondigitalocean.com", "digitalocean"), ("eks.amazonaws.com", "eks"), ("127.0.0.1", "local"), ("localhost", "local")];
    hosts.iter().find(|(host, _)| server.contains(host)).map_or("kubernetes", |(_, name)| name)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A cluster with all known kinds.
    pub fn cluster(client: Client) -> Cluster {
        Cluster {
            connection: crate::connection::tests::connection(client.clone()),
            client,
            version: String::new(),
            admin: false,
            namespaces: Vec::new(),
            namespaces_are_fixed: false,
            kinds: KINDS.to_vec(),
            custom: Vec::new(),
            watches: Watches::default(),
            asks_rights: true,
            rights: Arc::default(),
        }
    }

    fn rule(groups: &[&str], resources: &[&str], verbs: &[&str]) -> ResourceRule {
        let texts = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        ResourceRule { api_groups: Some(texts(groups)), resources: Some(texts(resources)), verbs: texts(verbs), ..Default::default() }
    }

    #[test]
    fn a_refresh_fails_when_a_part_does_not_answer() {
        let (late, denied) = (|| Err::<(), _>(Error::Kube("late".into())), || Err::<(), _>(Error::Forbidden("no".into())));
        assert!(optional(late(), true).is_err());
        assert!(matches!(optional(late(), false), Ok(None)));
        assert!(matches!(optional(denied(), true), Ok(None)));
    }

    #[test]
    fn rules() {
        let pods = KINDS.iter().find(|k| k.api.kind == "Pod").unwrap();
        let deployments = KINDS.iter().find(|k| k.api.kind == "Deployment").unwrap();
        let some = Rules::Some(vec![rule(&[""], &["pods"], &["get", "list"]), rule(&["apps"], &["*"], &["get"])]);
        assert!(some.may_list(&pods.api));
        assert!(!some.may_list(&deployments.api));
        assert!(Rules::Some(vec![rule(&["*"], &["*"], &["*"])]).may_list(&deployments.api));
        assert!(!Rules::Some(vec![]).may_list(&pods.api));
    }

    #[test]
    fn distributions() {
        assert_eq!(distribution("v1.30.2-gke.100", ""), "gke");
        assert_eq!(distribution("v1.30.2", "https://x.azmk8s.io:443"), "aks");
        assert_eq!(distribution("v1.30.2", "https://10.0.0.1"), "kubernetes");
    }
}
