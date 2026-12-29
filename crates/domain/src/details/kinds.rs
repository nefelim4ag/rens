//! The panels of the kinds. Each has the items of Freelens in the same order and hides them by the same rules.

use std::borrow::Cow;
use std::cmp::Reverse;

use serde_json::Value;

use super::{Detail, Part, Related, badges, item, link, plain, yaml};
use crate::json::{Json, text};
use crate::kinds::cells::condition_tone;
use crate::kinds::{find, group_of};
use crate::model::{Cell, Tone};

mod access;
mod cluster;
mod config;
mod gateway;
mod network;
mod storage;
mod volumes;
mod workloads;

pub(super) fn of(o: &Value) -> Vec<Detail> {
    match (group_of(o.str("/apiVersion")), o.str("/kind")) {
        ("", "Pod") => workloads::pod(o),
        ("apps", "Deployment") => workloads::deployment(o),
        ("apps", "DaemonSet") => workloads::daemon_set(o),
        ("apps", "StatefulSet") => workloads::stateful_set(o),
        ("apps", "ReplicaSet") => workloads::replica_set(o),
        ("", "ReplicationController") => workloads::replication_controller(o),
        ("batch", "Job") => workloads::job(o),
        ("batch", "CronJob") => workloads::cron_job(o),
        ("", "Node") => cluster::node(o),
        ("", "Namespace") => cluster::namespace(o),
        ("", "Event") => cluster::event(o),
        ("apiextensions.k8s.io", "CustomResourceDefinition") => cluster::crd(o),
        ("", "ConfigMap") => config::config_map(o),
        ("", "Secret") => config::secret(o),
        ("", "ResourceQuota") => config::resource_quota(o),
        ("", "LimitRange") => config::limit_range(o),
        ("autoscaling", "HorizontalPodAutoscaler") => config::hpa(o),
        ("autoscaling.k8s.io", "VerticalPodAutoscaler") => config::vpa(o),
        ("policy", "PodDisruptionBudget") => config::pdb(o),
        ("scheduling.k8s.io", "PriorityClass") => config::priority_class(o),
        ("node.k8s.io", "RuntimeClass") => config::runtime_class(o),
        ("coordination.k8s.io", "Lease") => config::lease(o),
        ("admissionregistration.k8s.io", "MutatingWebhookConfiguration" | "ValidatingWebhookConfiguration") => config::webhooks(o),
        ("admissionregistration.k8s.io", "MutatingAdmissionPolicy" | "ValidatingAdmissionPolicy") => config::admission_policy(o),
        ("admissionregistration.k8s.io", "MutatingAdmissionPolicyBinding" | "ValidatingAdmissionPolicyBinding") => config::admission_binding(o),
        ("", "Service") => network::service(o),
        ("discovery.k8s.io", "EndpointSlice") => network::endpoint_slice(o),
        ("", "Endpoints") => network::endpoints(o),
        ("networking.k8s.io", "Ingress") => network::ingress(o),
        ("networking.k8s.io", "IngressClass") => network::ingress_class(o),
        ("networking.k8s.io", "NetworkPolicy") => network::network_policy(o),
        ("gateway.networking.k8s.io", "Gateway" | "ListenerSet") | ("gateway.networking.x-k8s.io", "XListenerSet") => gateway::gateway(o),
        ("gateway.networking.k8s.io", "GatewayClass") => gateway::class(o),
        ("gateway.networking.k8s.io", "HTTPRoute" | "GRPCRoute" | "TLSRoute" | "TCPRoute" | "UDPRoute") => gateway::route(o),
        ("gateway.networking.k8s.io", "BackendTLSPolicy") => gateway::backend_tls_policy(o),
        ("gateway.networking.k8s.io", "ReferenceGrant") => gateway::reference_grant(o),
        ("", "PersistentVolumeClaim") => storage::pvc(o),
        ("", "PersistentVolume") => storage::pv(o),
        ("storage.k8s.io", "StorageClass") => storage::storage_class(o),
        ("storage.k8s.io", "VolumeAttachment") => storage::volume_attachment(o),
        ("", "ServiceAccount") => access::service_account(o),
        ("rbac.authorization.k8s.io", "ClusterRole" | "Role") => access::role(o),
        ("rbac.authorization.k8s.io", "ClusterRoleBinding" | "RoleBinding") => access::role_binding(o),
        ("policy", "PodSecurityPolicy") => access::psp(o),
        ("certificates.k8s.io", "CertificateSigningRequest") => access::csr(o),
        _ => conditions(o, &[]).into_iter().collect(),
    }
}

/// What JavaScript takes as true. Freelens hides many items by this rule.
fn filled(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.),
        _ => true,
    }
}

fn words(value: impl Into<String>) -> Vec<Part> {
    let value = value.into();
    if value.is_empty() { Vec::new() } else { plain(value) }
}

fn field(name: impl Into<Cow<'static, str>>, object: &Value, path: &str) -> Detail {
    Detail::Item(name.into(), words(text(object.at(path))))
}

fn if_present(name: impl Into<Cow<'static, str>>, object: &Value, path: &str) -> Option<Detail> {
    object.has(path).then(|| field(name, object, path))
}

fn if_filled(name: impl Into<Cow<'static, str>>, object: &Value, path: &str) -> Option<Detail> {
    filled(object.at(path)).then(|| field(name, object, path))
}

/// The time in the field, or its text when it is not a time.
fn time_field(name: &'static str, object: &Value, path: &str) -> Detail {
    object.time(path).map_or_else(|| field(name, object, path), |t| item(name, vec![Part::Time(t)]))
}

/// Badges, or nothing when the list is empty.
fn badge_list(name: impl Into<Cow<'static, str>>, items: Vec<String>) -> Option<Detail> {
    (!items.is_empty()).then(|| Detail::Item(name.into(), badges(items)))
}

/// Reads one field of each object of a list.
fn all(object: &Value, list: &str, path: &str) -> Vec<String> {
    object.list(list).iter().map(|o| o.at(path)).filter(|v| filled(v)).map(text).collect()
}

fn lines(items: impl IntoIterator<Item = Vec<Part>>) -> Vec<Part> {
    let mut out = Vec::new();
    for (i, line) in items.into_iter().enumerate() {
        if i > 0 {
            out.push(Part::LineBreak);
        }
        out.extend(line);
    }
    out
}

fn tip(label: &str, tooltip: &str) -> Part {
    Part::Badge(label.into(), Tone::Plain, tooltip.into())
}

fn yes_no(value: bool) -> Vec<Part> {
    plain(if value { "Yes" } else { "No" })
}

fn linked(api_version: &str, kind: &str, namespace: Option<&str>, name: &str) -> Vec<Part> {
    if name.is_empty() { Vec::new() } else { vec![link(api_version, kind, namespace, name)] }
}

/// A link to an object that is known by its API group only.
fn linked_by_group(group: &str, kind: &str, namespace: Option<&str>, name: &str) -> Vec<Part> {
    find(group, kind).map_or_else(|| words(name), |k| linked(&k.api.api_version, kind, namespace, name))
}

/// A link to the object of a reference, with its kind in the text.
fn linked_with_kind(reference: &Value, namespace: Option<&str>) -> Vec<Part> {
    let (kind, name) = (reference.str("/kind"), reference.str("/name"));
    let label = |part| match part {
        Part::Link(_, target) => Part::Link(format!("{kind}/{name}"), target),
        other => other,
    };
    linked(reference.str("/apiVersion"), kind, namespace, name).into_iter().map(label).collect()
}

fn from_cell(cell: Cell) -> Vec<Part> {
    match cell {
        Cell::Status(status, tone) => vec![Part::Status(status.to_string(), tone)],
        cell => words(cell.plain()),
    }
}

fn namespace(object: &Value) -> Option<String> {
    Some(object.str("/metadata/namespace")).filter(|n| !n.is_empty()).map(Into::into)
}

/// The name of a port before its number.
fn named(port: &Value) -> String {
    if filled(port.at("/name")) { format!("{}: ", port.str("/name")) } else { String::new() }
}

fn pair((key, value): (&String, &Value)) -> String {
    format!("{key}: {}", text(value))
}

fn table<const N: usize>(head: [&'static str; N], rows: impl Iterator<Item = [Vec<Part>; N]>) -> Detail {
    Detail::Table { head: head.into_iter().map(Into::into).collect(), rows: rows.map(Vec::from).collect() }
}

fn cells<const N: usize>(object: &Value, paths: [&str; N]) -> [Vec<Part>; N] {
    paths.map(|p| words(text(object.at(p))))
}

/// The requirements of a label selector in the syntax of the API.
fn requirements(selector: &Value) -> Vec<String> {
    let mut out = selector.labels("/matchLabels");
    out.extend(selector.list("/matchExpressions").iter().filter_map(|e| {
        let (key, values) = (e.str("/key"), text(e.at("/values")));
        match e.str("/operator") {
            "In" => Some(format!("{key} in ({values})")),
            "NotIn" => Some(format!("{key} notin ({values})")),
            "Exists" => Some(key.into()),
            "DoesNotExist" => Some(format!("!{key}")),
            _ => None,
        }
    }));
    out
}

/// A label selector as the text that the API takes.
pub fn query(selector: &Value) -> String {
    requirements(selector).join(",")
}

fn selector_badges(selector: &Value) -> Option<Detail> {
    badge_list("Selector", requirements(selector))
}

/// The columns of the table of pods. The panel of a node leaves the node out.
const fn pod_columns(node: bool) -> &'static [&'static str] {
    if node {
        &["name", "node", "namespace", "containers", "ports", "cpuUsage", "memoryUsage", "status"]
    } else {
        &["name", "namespace", "containers", "ports", "cpuUsage", "memoryUsage", "status"]
    }
}

fn tolerations(list: &[Value]) -> Option<Detail> {
    let rows = list.iter().map(|t| cells(t, ["/key", "/operator", "/value", "/effect", "/tolerationSeconds"]));
    let table = table(["Key", "Operator", "Value", "Effect", "Seconds"], rows);
    (!list.is_empty()).then(|| Detail::Fold(format!("Tolerations ({})", list.len()), vec![table]))
}

/// The rules of a pod spec that choose a node.
fn placement(spec: &Value) -> Vec<Detail> {
    let mut out: Vec<_> = tolerations(spec.list("/tolerations")).into_iter().collect();
    let affinities = spec.pairs("/affinity").count();
    if affinities > 0 {
        out.push(Detail::Fold(format!("Affinities ({affinities})"), vec![Detail::Code("Affinities".into(), yaml(spec.at("/affinity")), "yaml")]));
    }
    let constraints = spec.list("/topologySpreadConstraints");
    if !constraints.is_empty() {
        let inner = constraints.iter().flat_map(|c| {
            let mut out = vec![field("Topology Key", c, "/topologyKey"), field("Max Skew", c, "/maxSkew"), field("When Unsatisfiable", c, "/whenUnsatisfiable")];
            out.push(item("Label Selector", if c.has("/labelSelector") { all_or_badges(c.at("/labelSelector")) } else { Vec::new() }));
            out.extend(if_present("Min Domains", c, "/minDomains"));
            out.extend(if_present("Node Affinity Policy", c, "/nodeAffinityPolicy"));
            out.extend(if_present("Node Taints Policy", c, "/nodeTaintsPolicy"));
            out.extend(badge_list("Match Label Keys", c.texts("/matchLabelKeys")));
            out
        });
        out.push(Detail::Fold(format!("Topology Spread Constraints ({})", constraints.len()), inner.collect()));
    }
    out
}

/// An empty selector matches everything.
fn all_or_badges(selector: &Value) -> Vec<Part> {
    match requirements(selector) {
        list if list.is_empty() => plain("All"),
        list => badges(list),
    }
}

/// `normal_when_false` lists the types that are no fault when they are false.
fn conditions(object: &Value, normal_when_false: &[&str]) -> Option<Detail> {
    let badges = condition_badges(object.list("/status/conditions"), normal_when_false);
    (!badges.is_empty()).then(|| item("Conditions", badges))
}

fn condition_badges(conditions: &[Value], normal_when_false: &[&str]) -> Vec<Part> {
    let mut list: Vec<_> = conditions.iter().collect();
    let priority = |kind: &str| match kind {
        "PodScheduled" => 1,
        "PodReadyToStartContainers" => 2,
        "ContainersReady" | "ArtifactInStorage" | "Released" => 3,
        "Initialized" => 4,
        "Ready" => 5,
        "Synced" => 6,
        _ => 0,
    };
    list.sort_by_key(|c| Reverse((c.time("/lastTransitionTime").unwrap_or(0), priority(c.str("/type")))));
    let badge = |c: &Value| {
        let kind = c.str("/type");
        let tone = match c.str("/status") {
            "False" if normal_when_false.contains(&kind) => Tone::Plain,
            "False" | "Unknown" => Tone::Error,
            _ => condition_tone(kind),
        };
        let mut fields: Vec<_> = c.pairs("").filter(|(_, v)| !v.is_null()).collect();
        fields.sort_by_key(|(key, _)| key.to_lowercase());
        let fields: Vec<_> = fields.into_iter().map(|(key, value)| format!("{}: {}", upper_first(key), text(value))).collect();
        Part::Badge(kind.into(), tone, fields.join("\n"))
    };
    list.into_iter().map(badge).collect()
}

fn upper_first(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

/// `fsType` and `fs-type` become `Fs Type`.
fn start_case(name: &str) -> String {
    let chars: Vec<_> = name.chars().collect();
    let mut words = vec![String::new()];
    let mut before = None;
    for (i, c) in chars.iter().copied().enumerate() {
        let next_is_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
        let starts = before.is_some_and(|b: char| {
            !b.is_alphanumeric() || c.is_uppercase() && (!b.is_uppercase() || next_is_lower) || b.is_numeric() != c.is_numeric()
        });
        if starts {
            words.push(String::new());
        }
        if let Some(word) = words.last_mut().filter(|_| c.is_alphanumeric()) {
            word.push(c);
        }
        before = Some(c);
    }
    words.iter().filter(|w| !w.is_empty()).map(|w| upper_first(w)).collect::<Vec<_>>().join(" ")
}

/// `5m 12s`: like `format::age`, but no unit is left out.
fn duration(seconds: i64) -> String {
    let s = seconds.max(0);
    let (m, h, d) = (s / 60, s / 3600, s / 86400);
    let parts = match () {
        _ if s < 120 => return format!("{s}s"),
        _ if m < 180 => vec![(m, "m"), (s % 60, "s")],
        _ if h < 48 => vec![(h, "h"), (m % 60, "m")],
        _ if d < 730 => vec![(d, "d"), (h % 24, "h"), (m % 60, "m")],
        _ => vec![(d / 365, "y"), (d % 365, "d"), (h % 24, "h"), (m % 60, "m")],
    };
    parts.into_iter().filter(|(n, _)| *n > 0).map(|(n, unit)| format!("{n}{unit}")).collect::<Vec<_>>().join(" ")
}

/// The objects of a kind in a namespace, by name and age.
fn in_namespace(title: &'static str, kind: &'static str, namespace: &str) -> Detail {
    Detail::Related(Related { title: title.into(), kind, namespace: Some(namespace.into()), columns: &["name", "age"], ..Related::default() })
}
