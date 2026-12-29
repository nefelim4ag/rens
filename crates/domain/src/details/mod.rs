//! The content of the details panel of an object, as data. The app draws it and knows no kinds.

use std::borrow::Cow;

use serde_json::Value;

use crate::json::{Json, text};
use crate::model::{ObjectRef, Tone};

/// A piece of the value of an item. Pieces of one item are drawn in one line that wraps.
#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Text(String),
    /// Coloured text, such as a status.
    Status(String, Tone),
    /// Text on a grey background, such as a label. The last field is the tooltip.
    Badge(String, Tone, String),
    /// A key and a value that can be very long.
    Annotation(String),
    Link(String, ObjectRef),
    /// Opens in the browser.
    Url(String),
    /// Seconds since the epoch: `5m ago (2026-10-24T19:09:05+02:00)`.
    Time(i64),
    /// The end of a certificate, in seconds since the epoch.
    Expiry(i64),
    Bool(bool),
    /// A port of a pod or a service that can be forwarded.
    Port(Port),
    /// A value of another object. The app gets that object when it opens the panel.
    Value(Source),
    LineBreak,
}

/// Where a value comes from.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    /// A config map or a secret.
    pub object: ObjectRef,
    /// `None` is all values, and `prefix` is in front of their names.
    pub key: Option<String>,
    pub prefix: String,
    /// The text while the value is unknown.
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Port {
    pub target: ObjectRef,
    pub port: u16,
    pub protocol: String,
    /// `http:8080/TCP`
    pub label: String,
}

/// The fields that one program owns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedFields {
    /// The cluster keeps one entry for each program, operation, version and part of the object.
    pub key: String,
    /// `kubelet: Update (status)`
    pub label: String,
    /// The last change, in seconds since the epoch.
    pub time: Option<i64>,
    pub yaml: String,
}

/// Other objects that belong to the open one. The app lists them with a watcher of its own.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Related {
    pub title: Cow<'static, str>,
    pub group: &'static str,
    pub kind: &'static str,
    /// `None` is the whole cluster.
    pub namespace: Option<String>,
    pub labels: String,
    pub fields: String,
    /// Keeps only the objects that this uid owns.
    pub owner: Option<String>,
    /// Keeps only the rows that have this in `Row::claims`.
    pub claim: Option<String>,
    /// Keeps only the rows with this text in the column with this id.
    pub cell: Option<(&'static str, String)>,
    /// Ids of the columns to show, in order. See `kinds::columns`.
    pub columns: &'static [&'static str],
}

#[derive(Clone, Debug, PartialEq)]
pub enum Detail {
    /// A row with a name on the left.
    Item(Cow<'static, str>, Vec<Part>),
    /// A heading over the full width of the panel.
    Title(Cow<'static, str>),
    /// A smaller heading inside a section, such as the name of a container.
    /// The brick is the state of the container.
    Subtitle(String, Option<crate::model::Brick>),
    Table { head: Vec<Cow<'static, str>>, rows: Vec<Vec<Vec<Part>>> },
    /// Read-only text in the editor font. The first field is its name and the last one its language, such as `yaml`.
    Code(String, String, &'static str),
    /// A field of a `ConfigMap` that can be edited and saved in place.
    ConfigValue { key: String, value: String },
    /// A field of a Secret. It stays base64 until the user opens it.
    SecretValue { key: String, base64: String },
    /// The subjects of a role binding in the order of the object. The user can change them.
    Subjects(Vec<[Vec<Part>; 3]>),
    Related(Related),
    /// The secrets with the tokens of this service account.
    Tokens(String),
    /// A secret that pods of a service account get.
    Mounted(ObjectRef),
    /// The name of a service in the DNS of the cluster, without the domain of the cluster. See `dns_name`.
    DnsName(String),
    /// Charts over time.
    Metrics(Metrics),
    /// One row for all of them. The fields of each one are collapsed until the user opens them.
    ManagedFields(Vec<ManagedFields>),
    /// Collapsed until the user opens it. The first field is the text beside the switch.
    Fold(String, Vec<Self>),
}

pub fn item(name: &'static str, parts: Vec<Part>) -> Detail {
    Detail::Item(name.into(), parts)
}

pub fn plain(value: impl Into<String>) -> Vec<Part> {
    vec![Part::Text(value.into())]
}

/// Annotations, or nothing when there are none.
fn annotations(name: &'static str, items: Vec<String>) -> Option<Detail> {
    (!items.is_empty()).then(|| item(name, items.into_iter().map(Part::Annotation).collect()))
}

pub fn badges(items: Vec<String>) -> Vec<Part> {
    items.into_iter().map(|b| Part::Badge(b, Tone::Plain, String::new())).collect()
}

pub fn link(api_version: &str, kind: &str, namespace: Option<&str>, name: &str) -> Part {
    // References to core objects, such as the target of an endpoint, can come without a version.
    let api_version = if api_version.is_empty() { "v1" } else { api_version };
    let clustered = crate::kinds::find(crate::kinds::group_of(api_version), kind).is_some_and(|k| !k.namespaced);
    let namespace = namespace.filter(|n| !n.is_empty() && !clustered).map(Into::into);
    Part::Link(name.into(), ObjectRef { api_version: api_version.into(), kind: kind.into(), namespace, name: name.into() })
}

fn yaml(value: &Value) -> String {
    serde_saphyr::to_string(value).unwrap_or_else(|_| format!("{value:#}"))
}

const LAST_APPLIED: &str = "kubectl.kubernetes.io/last-applied-configuration";

/// The text of a secret value, or `None` when it is not base64 or not text.
pub fn decode(base64: &str) -> Option<String> {
    String::from_utf8(decode_bytes(base64)?).ok()
}

/// Bytes as base64.
pub fn encode(bytes: Vec<u8>) -> String {
    // Kubernetes writes its bytes in this way.
    serde_json::to_value(k8s_openapi::ByteString(bytes)).ok().and_then(|v| Some(v.as_str()?.to_owned())).unwrap_or_default()
}

pub fn decode_bytes(base64: &str) -> Option<Vec<u8>> {
    let bytes: k8s_openapi::ByteString = serde_json::from_value(Value::String(base64.into())).ok()?;
    Some(bytes.0)
}

/// The config map that has the domain of the cluster. The API of Kubernetes does not tell the domain.
///
/// shortcut: only the usual name of `CoreDNS`, add the other names if users have another domain in such a cluster.
pub fn dns_config() -> ObjectRef {
    ObjectRef { api_version: "v1".into(), kind: "ConfigMap".into(), namespace: Some("kube-system".into()), name: "coredns".into() }
}

/// The full name of a service, and whether its domain comes from the cluster. Without `dns_config` it has the default domain.
pub fn dns_name(name: &str, config: Option<&Value>) -> (String, bool) {
    let domain = config.and_then(|c| {
        // `kubernetes cluster.local in-addr.arpa ip6.arpa {`
        let mut zones = c.str("/data/Corefile").lines().map(str::split_whitespace).find_map(|mut words| (words.next() == Some("kubernetes")).then_some(words))?;
        let zone = zones.next()?.trim_end_matches('.');
        let is_name = !zone.is_empty() && zone.rsplit('.').next() != Some("arpa") && zone.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
        is_name.then_some(zone)
    });
    (format!("{name}.{}", domain.unwrap_or("cluster.local")), domain.is_some())
}

fn managed_fields(entry: &Value) -> Option<ManagedFields> {
    let (manager, operation, subresource) = (entry.str("/manager"), entry.str("/operation"), entry.str("/subresource"));
    if manager.is_empty() || operation.is_empty() {
        return None;
    }
    let part = if subresource.is_empty() { String::new() } else { format!(" ({subresource})") };
    let label = format!("{manager}: {operation}{part}");
    Some(ManagedFields { key: format!("{label} {}", entry.str("/apiVersion")), label, time: entry.time("/time"), yaml: plain_keys(&yaml(entry.at("/fieldsV1"))) })
}

/// The writer puts each key with a colon in quotes, and all keys of managed fields have one. YAML and `kubectl` need no quotes for `f:spec`.
fn plain_keys(yaml: &str) -> String {
    let plain = |line: &str| {
        let (start, rest) = line.split_once('"')?;
        let (key, end) = rest.rsplit_once("\":")?;
        let key: String = serde_json::from_str(&format!("\"{key}\"")).ok()?;
        let is_plain = ["f:", "k:", "v:", "i:"].iter().any(|p| key.starts_with(p)) && !key.contains(": ") && !key.contains(" #") && !key.ends_with([' ', ':']) && !key.contains(char::is_control);
        (start.trim().is_empty() && is_plain).then(|| format!("{start}{key}:{end}"))
    };
    yaml.lines().map(|line| plain(line).unwrap_or_else(|| line.to_owned()) + "\n").collect()
}

/// The part that all kinds have.
fn common(object: &Value) -> Vec<Detail> {
    let namespace = object.str("/metadata/namespace");
    let mut out = Vec::new();
    if let Some(created) = object.time("/metadata/creationTimestamp") {
        out.push(item("Created", vec![Part::Time(created)]));
    }
    if let Some(deleted) = object.time("/metadata/deletionTimestamp") {
        out.push(item("Deleted", vec![Part::Time(deleted)]));
    }
    out.push(item("Name", plain(object.str("/metadata/name"))));
    if !namespace.is_empty() {
        out.push(item("Namespace", vec![link("v1", "Namespace", None, namespace)]));
    }
    // Other groups have services too, such as Knative.
    if object.str("/apiVersion") == "v1" && object.str("/kind") == "Service" {
        out.push(Detail::DnsName(format!("{}.{namespace}.svc", object.str("/metadata/name"))));
    }
    let labels = object.labels("/metadata/labels");
    if !labels.is_empty() {
        out.push(item("Labels", badges(labels)));
    }
    let shown = object.pairs("/metadata/annotations").filter(|(key, _)| *key != LAST_APPLIED);
    out.extend(annotations("Annotations", shown.map(|(key, value)| format!("{key}={}", text(value))).collect()));
    if let Some(applied) = object.at("/metadata/annotations").get(LAST_APPLIED).and_then(Value::as_str) {
        let parsed = serde_json::from_str(applied).unwrap_or(Value::Null);
        // In a Secret this annotation holds the values, and those from `stringData` are not even encoded.
        if object.str("/kind") != "Secret" && parsed.str("/kind") != "Secret" {
            let applied = if parsed.is_null() { applied.to_owned() } else { yaml(&parsed) };
            out.push(Detail::Fold("Last Applied Configuration".into(), vec![Detail::Code(LAST_APPLIED.into(), applied, "yaml")]));
        }
    }
    let finalizers = object.texts("/metadata/finalizers");
    if !finalizers.is_empty() {
        out.push(item("Finalizers", badges(finalizers)));
    }
    let owners = object.list("/metadata/ownerReferences");
    if !owners.is_empty() {
        let mut parts = Vec::new();
        for owner in owners {
            if !parts.is_empty() {
                parts.push(Part::LineBreak);
            }
            parts.push(Part::Text(owner.str("/kind").into()));
            parts.push(link(owner.str("/apiVersion"), owner.str("/kind"), Some(namespace), owner.str("/name")));
        }
        out.push(item("Controlled By", parts));
    }
    let managed: Vec<_> = object.list("/metadata/managedFields").iter().filter_map(managed_fields).collect();
    if !managed.is_empty() {
        out.push(Detail::ManagedFields(managed));
    }
    out
}

/// Everything the panel shows for an object, from top to bottom.
pub fn of(object: &Value) -> Vec<Detail> {
    let mut out: Vec<_> = metrics::of(object).into_iter().collect();
    out.extend(common(object));
    out.extend(kinds::of(object));
    out
}

mod kinds;
pub mod metrics;
pub use kinds::query;
pub use metrics::Metrics;
#[cfg(test)]
mod tests;
