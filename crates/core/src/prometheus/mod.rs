//! Finds the Prometheus of a cluster and reads metrics from it, in the ways Freelens knows.

mod queries;

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use futures::future::join_all;
use k8s_openapi::api::core::v1::{Pod, Service};
use kube::api::ListParams;
use kube::{Api, Client, Config};
use serde::{Deserialize, Serialize};
use tokio::sync::OnceCell;

use crate::cluster::timed;
use crate::state::ClusterPreferences;
use crate::{Error, Result};

/// A kind of installation. Each one has a service of its own and labels of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Helm14,
    Helm,
    Lens,
    OpenShift,
    Operator,
    Stacklight,
    Gke,
}

impl Provider {
    /// In the order of detection. GKE has fewer numbers, so it is the last one.
    pub const ALL: [Self; 7] = [Self::Helm14, Self::Helm, Self::Lens, Self::OpenShift, Self::Operator, Self::Stacklight, Self::Gke];

    /// The name in the settings, the same as in Freelens.
    pub fn id(self) -> &'static str {
        match self {
            Self::Helm14 => "helm14",
            Self::Helm => "helm",
            Self::Lens => "lens",
            Self::OpenShift => "openshift",
            Self::Operator => "operator",
            Self::Stacklight => "stacklight",
            Self::Gke => "gke",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Helm14 => "Helm 14.x",
            Self::Helm => "Helm",
            Self::Lens => "Lens",
            Self::OpenShift => "OpenShift",
            Self::Operator => "Prometheus Operator",
            Self::Stacklight => "Stacklight",
            Self::Gke => "Google Managed Prometheus",
        }
    }

    /// The user can give the address of the service.
    pub fn has_address(self) -> bool {
        self != Self::Lens
    }

    pub fn find(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == id)
    }
}

/// What the numbers are about. The texts go into regular expressions of Prometheus as they are.
#[derive(Clone, Debug, PartialEq)]
pub enum Scope {
    /// The sum over these nodes, or over all when the list is empty.
    Cluster(Vec<String>),
    /// A series for each node.
    Nodes,
    /// `selector` has the labels that each series is for. An empty one makes one series.
    Pods { pods: String, namespace: String, selector: &'static str },
    Claim { name: String, namespace: String },
    Ingress { name: String, namespace: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Range {
    /// The last seconds until now.
    Last(i64),
    /// Seconds since the epoch.
    Between(i64, i64),
}

impl Default for Range {
    fn default() -> Self {
        Self::Last(3600)
    }
}

/// The times that are asked for, in seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub start: i64,
    pub end: i64,
    pub step: i64,
}

impl Range {
    pub fn window(self, now: i64) -> Window {
        const HOUR: i64 = 3600;
        const DAY: i64 = 24 * HOUR;
        let (start, end) = match self {
            Self::Last(seconds) => (now.saturating_sub(seconds.max(60)), now),
            Self::Between(start, end) => (start.min(end.saturating_sub(60)), end),
        };
        let length = end.saturating_sub(start);
        let step = match length {
            _ if length <= 4 * HOUR => 60,
            _ if length <= DAY => 600,
            _ if length <= 4 * DAY => HOUR,
            _ if length <= 14 * DAY => 3 * HOUR,
            _ if length <= 30 * DAY => 6 * HOUR,
            _ => 12 * HOUR,
        };
        // Prometheus counts the steps from the start. The newest number is at the end only when the steps meet it.
        let steps = length / step + i64::from(length % step > 0);
        Window { start: end.saturating_sub(steps.saturating_mul(step)), end, step }
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Series {
    pub labels: BTreeMap<String, String>,
    /// Seconds since the epoch and the value. A time without a usable number is not here.
    pub points: Vec<(i64, f64)>,
}

/// The series by the name of the query.
pub type Answer = HashMap<&'static str, Vec<Series>>;

/// The newest number of a query that makes one series.
pub fn last(answer: &Answer, name: &str) -> Option<f64> {
    answer.get(name)?.first()?.points.last().map(|(_, value)| *value)
}

#[derive(Deserialize)]
struct Reply {
    data: ReplyData,
}

#[derive(Deserialize)]
struct ReplyData {
    result: Vec<ReplySeries>,
}

#[derive(Deserialize)]
struct ReplySeries {
    #[serde(default)]
    metric: BTreeMap<String, String>,
    #[serde(default)]
    values: Vec<(f64, String)>,
}

fn series(text: &str) -> Result<Vec<Series>> {
    let reply: Reply = serde_json::from_str(text).map_err(|e| Error::Kube(format!("Prometheus sent an answer that is not understood: {e}")))?;
    let point = |(time, value): (f64, String)| value.parse::<f64>().ok().filter(|v| v.is_finite()).map(|v| (time.round() as i64, v));
    Ok(reply.data.result.into_iter().map(|s| Series { labels: s.metric, points: s.values.into_iter().filter_map(point).collect() }).collect())
}

/// `application/x-www-form-urlencoded`
fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { char::from(b).to_string() } else { format!("%{b:02X}") })
        .collect()
}

struct Found {
    provider: Provider,
    client: Client,
    /// The path before `/api/v1/query_range`.
    path: String,
    /// The cluster to filter on, when the numbers of several GKE clusters are in one place.
    cluster: Option<String>,
}

/// The Prometheus of one connected cluster, with the settings of the user.
pub struct Prometheus {
    client: Client,
    settings: ClusterPreferences,
    /// A failed search is not kept, so the next refresh searches again.
    found: OnceCell<Found>,
}

impl Prometheus {
    pub fn new(client: Client, settings: ClusterPreferences) -> Self {
        Self { client, settings, found: OnceCell::new() }
    }

    /// Two settings that find the same numbers.
    pub fn is_for(&self, other: &ClusterPreferences) -> bool {
        let s = &self.settings;
        s.prometheus == other.prometheus
            && s.prometheus_provider == other.prometheus_provider
            && s.prometheus_request_method == other.prometheus_request_method
            && s.filesystem_mountpoints == other.filesystem_mountpoints
    }

    pub async fn provider(&self) -> Result<Provider> {
        Ok(self.found().await?.provider)
    }

    async fn found(&self) -> Result<&Found> {
        self.found.get_or_try_init(|| self.search()).await
    }

    async fn search(&self) -> Result<Found> {
        let wanted = self.settings.prometheus_provider.as_ref().and_then(|p| Provider::find(&p.kind));
        let own = self.settings.prometheus.clone().unwrap_or_default();
        // The settings keep the route when the user chooses another provider.
        let direct = if wanted == Some(Provider::OpenShift) { own.direct_url.trim() } else { "" };
        let place = match wanted {
            Some(provider) if !own.service.is_empty() || !direct.is_empty() => Place { provider, namespace: own.namespace, service: own.service, port: own.port.into(), cluster: None },
            Some(provider) => find(&self.client, provider).await.ok_or_else(|| Error::Kube(format!("no service of {} is in this cluster", provider.title())))?,
            None => {
                let all = join_all(Provider::ALL.map(|p| find(&self.client, p))).await;
                all.into_iter().flatten().next().ok_or_else(|| Error::Kube("no Prometheus is in this cluster".into()))?
            }
        };
        let prefix = own.prefix.trim_end_matches('/');
        let (client, path) = if direct.is_empty() {
            let https = if own.https { "https:" } else { "" };
            let Place { namespace, service, port, .. } = &place;
            (self.client.clone(), format!("/api/v1/namespaces/{namespace}/services/{https}{service}:{port}/proxy{prefix}"))
        } else {
            let mut config = Config::new(direct.trim_end_matches('/').parse().map_err(|e| Error::Invalid(format!("the address {direct} is not a URL: {e}")))?);
            if !own.bearer_token.is_empty() {
                config.auth_info.token = Some(own.bearer_token.0.clone().into());
            }
            (Client::try_from(config)?, prefix.to_owned())
        };
        Ok(Found { provider: place.provider, client, path, cluster: place.cluster })
    }

    /// One failed query does not hide the others. It is an error only when all of them fail.
    pub async fn ask(&self, scope: &Scope, names: &[&'static str], window: Window) -> Result<Answer> {
        let found = self.found().await?;
        let mountpoints = if self.settings.filesystem_mountpoints.is_empty() { "/|/local" } else { &self.settings.filesystem_mountpoints };
        let texts = names.iter().filter_map(|name| Some((*name, queries::text(found.provider, found.cluster.as_deref(), scope, name, mountpoints)?)));
        let results = join_all(texts.map(|(name, text)| async move { (name, self.query(found, &text, window).await) })).await;
        let (mut answer, mut failure) = (Answer::new(), None);
        for (name, result) in results {
            match result {
                Ok(series) => _ = answer.insert(name, series),
                Err(error) => failure = Some(error),
            }
        }
        match failure {
            Some(error) if answer.is_empty() => Err(error),
            _ => Ok(answer),
        }
    }

    async fn query(&self, found: &Found, text: &str, window: Window) -> Result<Vec<Series>> {
        let Window { start, end, step } = window;
        let form = format!("query={}&start={start}&end={end}&step={step}", encode(text));
        let path = format!("{}/api/v1/query_range", found.path);
        let request = || {
            if self.settings.prometheus_request_method == "GET" {
                return http::Request::get(format!("{path}?{form}")).body(Vec::new());
            }
            http::Request::post(&path).header("Content-Type", "application/x-www-form-urlencoded;charset=UTF-8").body(form.clone().into_bytes())
        };
        for attempt in 1.. {
            let request = request().map_err(|e| Error::Invalid(format!("the address of Prometheus is wrong: {e}")))?;
            let started = Instant::now();
            let error = match tokio::time::timeout(Duration::from_secs(150), found.client.request_text(request)).await {
                Ok(Ok(text)) => return series(&text),
                Ok(Err(error)) => error,
                Err(_) => return Err(Error::Kube("Prometheus did not answer in 150 s".into())),
            };
            if attempt == 5 || !is_transient(&error, started.elapsed()) {
                return Err(error.into());
            }
            tokio::time::sleep(Duration::from_secs(attempt)).await;
        }
        Ok(Vec::new())
    }
}

/// A repeat can help when nothing answered, or when a proxy on the way was not ready.
fn is_transient(error: &kube::Error, took: Duration) -> bool {
    if took >= Duration::from_secs(10) {
        return false;
    }
    match error {
        kube::Error::Api(status) => {
            let text = status.message.to_lowercase();
            let timed_out = ["timeout", "timed out", "time out", "deadline exceeded"].iter().any(|t| text.contains(t));
            status.code >= 500 && status.code != 504 && !timed_out
        }
        kube::Error::HyperError(_) | kube::Error::Service(_) => true,
        _ => false,
    }
}

struct Place {
    provider: Provider,
    namespace: String,
    service: String,
    port: i32,
    cluster: Option<String>,
}

/// The service of an installation. A missing right means the same as a missing service: the next provider is tried.
async fn find(client: &Client, provider: Provider) -> Option<Place> {
    let place = |service: Service, port: Option<i32>, cluster| {
        let port = port.or_else(|| Some(service.spec.as_ref()?.ports.as_ref()?.first()?.port))?;
        Some(Place { provider, namespace: service.metadata.namespace?, service: service.metadata.name?, port, cluster })
    };
    let named = |name: &'static str, namespace: &'static str| async move { timed(Api::<Service>::namespaced(client.clone(), namespace).get(name)).await.ok() };
    let labelled = |labels: &'static str| async move {
        timed(Api::<Service>::all(client.clone()).list(&ListParams::default().labels(labels))).await.map(|l| l.items).unwrap_or_default()
    };
    // Freelens takes the first service of each label.
    let first = |labels| async move { place(labelled(labels).await.into_iter().next()?, None, None) };
    match provider {
        Provider::Helm14 => first("app=prometheus,component=server,heritage=Helm").await,
        Provider::Helm => first("app.kubernetes.io/name=prometheus,app.kubernetes.io/component=server,app.kubernetes.io/managed-by=Helm").await,
        Provider::Lens => place(named("prometheus", "lens-metrics").await?, None, None),
        Provider::OpenShift => place(named("prometheus-k8s", "openshift-monitoring").await?, None, None),
        Provider::Operator => first("operated-prometheus=true").await,
        // Both are names of labels that a service must have.
        Provider::Stacklight => match first("prometheus-server").await {
            Some(found) => Some(found),
            None => first("stacklight").await,
        },
        Provider::Gke => {
            let mut candidates = Vec::new();
            for name in ["gmp-frontend", "frontend"] {
                candidates.extend(join_all(["gmp-public", "gmp-system", "monitoring", "default"].map(|namespace| named(name, namespace))).await.into_iter().flatten());
            }
            candidates.extend(labelled("app=gmp-frontend").await);
            candidates.extend(labelled("app=frontend").await);
            for service in candidates {
                if runs_gke_frontend(client, &service).await {
                    let port = service.spec.as_ref().and_then(|s| s.ports.as_ref()?.iter().find(|p| p.name.as_deref() == Some("web"))).map(|p| p.port);
                    let cluster = service.metadata.annotations.as_ref().and_then(|a| a.get("freelens.app/gke-cluster-name"));
                    let cluster = cluster.map(|c| c.trim().to_owned()).filter(|c| !c.is_empty());
                    return place(service, port, cluster);
                }
            }
            None
        }
    }
}

/// `frontend` is a common name, so the image of a pod decides.
async fn runs_gke_frontend(client: &Client, service: &Service) -> bool {
    const IMAGE: &str = "gke.gcr.io/prometheus-engine/frontend";
    let selector = service.spec.as_ref().and_then(|s| s.selector.as_ref()).filter(|s| !s.is_empty());
    let (Some(namespace), Some(selector)) = (&service.metadata.namespace, selector) else { return false };
    let labels = selector.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(",");
    let pods = timed(Api::<Pod>::namespaced(client.clone(), namespace).list(&ListParams::default().labels(&labels))).await;
    let is_frontend = |image: &str| image.strip_prefix(IMAGE).is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '@']));
    let runs = |pod: Pod| pod.spec.is_some_and(|s| s.containers.iter().any(|c| c.image.as_deref().is_some_and(is_frontend)));
    pods.is_ok_and(|pods| pods.items.into_iter().any(runs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_step_is_the_end_of_the_range() {
        let day = 86400;
        for (length, step) in [(300, 60), (4 * 3600, 60), (day, 600), (4 * day, 3600), (14 * day, 10800), (30 * day, 21600), (30 * day + 1, 43200)] {
            assert_eq!(Range::Last(length).window(100 * day).step, step, "{length}");
        }
        let window = Range::Between(1_000_000, 1_000_000 + 241 * 3600).window(0);
        assert_eq!(window, Window { start: 1_000_000 - 7200, end: 1_000_000 + 241 * 3600, step: 10800 });
        assert_eq!(Range::Between(500, 100).window(0), Window { start: 40, end: 100, step: 60 });
        Range::Between(i64::MAX, i64::MIN).window(i64::MAX);
        Range::Last(i64::MIN).window(i64::MIN);
    }

    #[test]
    fn answers() {
        let text = r#"{"status": "success", "data": {"resultType": "matrix", "result": [
            {"metric": {"node": "a"}, "values": [[100.4, "1.5"], [160, "NaN"], [220, "+Inf"], [280, "2"]]}, {"metric": {}}]}}"#;
        let parsed = series(text).unwrap();
        assert_eq!(parsed[0].points, [(100, 1.5), (280, 2.)]);
        assert_eq!((parsed[0].labels["node"].as_str(), parsed[1].points.len()), ("a", 0));
        for bad in ["", "{}", "<html>", r#"{"data": {"result": [{"values": [["1", 1]]}]}}"#] {
            assert!(series(bad).is_err(), "{bad}");
        }
        assert_eq!(encode(r#"sum(a{b="ё"}[5m])"#), "sum%28a%7Bb%3D%22%D1%91%22%7D%5B5m%5D%29");
    }

    #[test]
    fn repeats_only_what_can_get_better() {
        let api = |code, text: &str| kube::Error::Api(kube::core::Status::failure(text, "").with_code(code).boxed());
        let short = Duration::from_secs(1);
        assert!(is_transient(&api(502, "bad gateway"), short) && is_transient(&api(503, ""), short));
        for (code, text) in [(504, ""), (503, "query timed out"), (422, ""), (403, "forbidden"), (404, "")] {
            assert!(!is_transient(&api(code, text), short), "{code} {text}");
        }
        assert!(!is_transient(&api(502, ""), Duration::from_secs(11)));
    }
}
