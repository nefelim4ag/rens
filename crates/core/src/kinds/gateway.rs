//! The cells of the Gateway API, and what its lists and panels both need to know about it.

use serde_json::Value;

use super::cells::link;
use super::find;
use crate::json::{Json, text};
use crate::model::{Cell, Tone};

pub(crate) const GROUP: &str = "gateway.networking.k8s.io";
/// The group and the kind of a reference that names none.
pub(crate) const PARENT: (&str, &str) = (GROUP, "Gateway");
pub(crate) const BACKEND: (&str, &str) = ("", "Service");
/// These conditions are bad when they are true. A condition that a controller adds on its own is not known here.
pub(crate) const NEGATIVE: &[&str] = &["Conflicted", "Detached", "OverlappingTLSConfig", "PartiallyInvalid", "InsecureFrontendValidationMode"];

/// A reference with the defaults of the API filled in.
pub(crate) struct Reference<'a> {
    pub group: &'a str,
    pub kind: &'a str,
    pub namespace: Option<&'a str>,
    pub name: &'a str,
}

impl<'a> Reference<'a> {
    /// Without a namespace the object is in the one of `owner`.
    pub fn new(owner: &'a Value, to: &'a Value, (group, kind): (&'a str, &'a str)) -> Self {
        let filled = |object: &'a Value, path| Some(object.str(path)).filter(|v| !v.is_empty());
        Self {
            // An empty group is the core group, for example of a service. It is not the same as no group.
            group: to.at("/group").as_str().unwrap_or(group),
            kind: filled(to, "/kind").unwrap_or(kind),
            namespace: filled(to, "/namespace").or_else(|| filled(owner, "/metadata/namespace")),
            name: to.str("/name"),
        }
    }

    /// Finds the rows that name this object. See `Row::claims`.
    pub fn key(&self) -> String {
        format!("{}/{}/{}/{}", self.group, self.kind, self.namespace.unwrap_or_default(), self.name)
    }
}

/// The objects that a route or a set of listeners belongs to.
pub(crate) fn parents(object: &Value) -> impl Iterator<Item = &Value> {
    let spec = object.at("/spec");
    let one = Some(spec.at("/parentRef")).filter(|p| !p.is_null());
    // Only the controller knows the default gateways. In other cases its status can be old.
    let by_default = !matches!(spec.str("/useDefaultGateways"), "" | "None");
    let found = if by_default { object.list("/status/parents") } else { &[] };
    spec.list("/parentRefs").iter().chain(one).chain(found.iter().map(|p| p.at("/parentRef")))
}

pub(crate) fn backend_label(backend: &Value) -> String {
    let kind = if matches!(backend.str("/kind"), "" | "Service") { String::new() } else { format!("{}/", backend.str("/kind")) };
    let namespace = if backend.str("/namespace").is_empty() { String::new() } else { format!("{}/", backend.str("/namespace")) };
    let port = if backend.has("/port") { format!(":{}", text(backend.at("/port"))) } else { String::new() };
    format!("{kind}{namespace}{}{port}", backend.str("/name"))
}

/// All the texts, each one time.
fn joined(items: impl Iterator<Item = String>) -> Cell {
    let mut out: Vec<String> = Vec::new();
    for item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    Cell::text(out.join(", "))
}

/// The state that the controllers report, the worst first.
fn state(object: &Value) -> Cell {
    let of = |path: &str| object.list(path).iter().flat_map(|p| p.list("/conditions"));
    let all: Vec<_> = object.list("/status/conditions").iter().chain(of("/status/parents")).chain(of("/status/ancestors")).collect();
    let find = |kinds: &[&str], status: &str| all.iter().find(|c| kinds.contains(&c.str("/type")) && c.str("/status") == status);
    let needed = ["Accepted", "Programmed", "ResolvedRefs"];
    if let Some(bad) = find(&needed, "False").or_else(|| find(&["PartiallyInvalid"], "True")) {
        let reason = if bad.str("/reason").is_empty() { bad.str("/type") } else { bad.str("/reason") };
        return Cell::Status(reason.into(), if reason == "Pending" { Tone::Warning } else { Tone::Error });
    }
    if find(&needed, "Unknown").is_some() {
        return Cell::Status("Pending".into(), Tone::Warning);
    }
    let good = ["Programmed", "Accepted"].into_iter().find(|kind| find(&[kind], "True").is_some());
    good.map_or(Cell::Empty, |kind| Cell::Status(kind.into(), Tone::Ok))
}

fn parent(object: &Value) -> Cell {
    let mut all: Vec<_> = parents(object).map(|p| Reference::new(object, p, PARENT)).collect();
    all.dedup_by_key(|r| r.key());
    match &all[..] {
        [one] => find(one.group, one.kind).map_or_else(|| Cell::text(one.name), |k| link(&k.api.api_version, one.kind, one.namespace, one.name)),
        _ => joined(all.iter().map(|r| r.name.to_owned())),
    }
}

pub fn gateway(g: &Value) -> Vec<Cell> {
    vec![
        link("gateway.networking.k8s.io/v1", "GatewayClass", None, g.str("/spec/gatewayClassName")),
        joined(g.list("/status/addresses").iter().map(|a| a.str("/value").to_owned())),
        Cell::int(g.list("/spec/listeners").len() as i64),
        state(g),
    ]
}

pub fn class(c: &Value) -> Vec<Cell> {
    vec![Cell::text(c.str("/spec/controllerName")), Cell::text(c.str("/spec/description")), state(c)]
}

pub fn listener_set(l: &Value) -> Vec<Cell> {
    vec![parent(l), Cell::int(l.list("/spec/listeners").len() as i64), state(l)]
}

/// A route without names of hosts.
pub fn port_route(r: &Value) -> Vec<Cell> {
    let backends = r.list("/spec/rules").iter().flat_map(|rule| rule.list("/backendRefs")).map(backend_label);
    vec![parent(r), joined(backends), state(r)]
}

pub fn route(r: &Value) -> Vec<Cell> {
    let mut out = vec![joined(r.texts("/spec/hostnames").into_iter())];
    out.extend(port_route(r));
    out
}

pub fn backend_tls_policy(p: &Value) -> Vec<Cell> {
    let targets = p.list("/spec/targetRefs").iter().map(|t| format!("{}/{}", t.str("/kind"), t.str("/name")));
    vec![joined(targets), Cell::text(p.str("/spec/validation/hostname")), state(p)]
}

pub fn reference_grant(g: &Value) -> Vec<Cell> {
    let from = g.list("/spec/from").iter().map(|f| format!("{}/{}", f.str("/namespace"), f.str("/kind")));
    let to = g.list("/spec/to").iter().map(|t| if t.str("/name").is_empty() { t.str("/kind").to_owned() } else { format!("{}/{}", t.str("/kind"), t.str("/name")) });
    vec![joined(from), joined(to)]
}
