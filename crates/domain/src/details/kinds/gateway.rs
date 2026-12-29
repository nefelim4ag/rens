//! The panels of the Gateway API. Freelens has none for it.

use serde_json::Value;

use super::{all, badge_list, cells, condition_badges, conditions, field, filled, if_filled, lines, linked, linked_by_group, pair, query, table, words};
use crate::details::{Detail, Part, Related, annotations, item, plain, yaml};
use crate::json::{Json, text};
use crate::kinds::gateway::{BACKEND, GROUP, NEGATIVE, PARENT, Reference, backend_label, parents};
use crate::kinds::group_of;

const SECRET: (&str, &str) = ("", "Secret");

fn refer(owner: &Value, to: &Value, default: (&str, &str)) -> Vec<Part> {
    let to = Reference::new(owner, to, default);
    linked_by_group(to.group, to.kind, to.namespace, to.name)
}

/// The same with another text.
fn refer_as(owner: &Value, to: &Value, default: (&str, &str), label: String) -> Vec<Part> {
    match refer(owner, to, default).pop() {
        Some(Part::Link(_, target)) => vec![Part::Link(label, target)],
        _ => words(label),
    }
}

fn with_kind(to: &Value) -> String {
    format!("{}/{}", to.str("/kind"), to.str("/name"))
}

fn list(name: &'static str, rows: Vec<Vec<Part>>) -> Option<Detail> {
    (!rows.is_empty()).then(|| item(name, lines(rows)))
}

/// Which namespaces a listener or a gateway lets in.
fn allowed(namespaces: &Value) -> Vec<Part> {
    match namespaces.str("/from") {
        "Selector" => words(format!("Selector: {}", query(namespaces.at("/selector")))),
        from => words(from),
    }
}

/// The routes, and for a gateway also the sets of listeners, that name `object` as their parent.
fn attached(object: &Value) -> impl Iterator<Item = Detail> {
    let group = group_of(object.str("/apiVersion"));
    let key = Reference::new(object, object.at("/metadata"), (group, object.str("/kind"))).key();
    let of_gateway = object.str("/kind") == "Gateway";
    let related = move |(title, kind, columns): (&'static str, &'static str, &'static [&'static str])| {
        Detail::Related(Related { title: title.into(), group: GROUP, kind, claim: Some(key.clone()), columns, ..Related::default() })
    };
    let hosts: &[&str] = &["name", "namespace", "hostnames", "status"];
    let ports: &[&str] = &["name", "namespace", "backends", "status"];
    [
        ("HTTP Routes", "HTTPRoute", hosts),
        ("GRPC Routes", "GRPCRoute", hosts),
        ("TLS Routes", "TLSRoute", hosts),
        ("TCP Routes", "TCPRoute", ports),
        ("UDP Routes", "UDPRoute", ports),
        ("Listener Sets", "ListenerSet", &["name", "namespace", "listeners", "status"]),
    ]
    .into_iter()
    .filter(move |(_, kind, _)| *kind != "ListenerSet" || of_gateway)
    .map(related)
}

/// A gateway, or a set of listeners for one.
pub fn gateway(g: &Value) -> Vec<Detail> {
    let (spec, status) = (g.at("/spec"), g.at("/status"));
    let mut out = Vec::new();
    if spec.has("/parentRef") {
        out.push(item("Parent", refer(g, spec.at("/parentRef"), PARENT)));
    }
    if spec.has("/gatewayClassName") {
        out.push(item("Class", linked("gateway.networking.k8s.io/v1", "GatewayClass", None, spec.str("/gatewayClassName"))));
    }
    let addresses = |list: &[Value]| -> Vec<_> { list.iter().map(|a| words([a.str("/value"), a.str("/routability")].join(" ").trim())).collect() };
    out.extend(list("Addresses", addresses(status.list("/addresses"))));
    out.extend(list("Requested Addresses", addresses(spec.list("/addresses"))));
    out.extend(list("Client Certificate", vec![refer(g, spec.at("/tls/backend/clientCertificateRef"), SECRET)].into_iter().filter(|c| !c.is_empty()).collect()));
    let (mut authorities, mut modes) = (Vec::new(), Vec::new());
    let mut client = |port: Option<i64>, validation: &Value| {
        let port = || port.map(|p| Part::Text(format!("{p}: ")));
        authorities.extend(validation.list("/caCertificateRefs").iter().map(|r| port().into_iter().chain(refer(g, r, SECRET)).collect::<Vec<_>>()));
        if filled(validation.at("/mode")) {
            modes.push(port().into_iter().chain(words(validation.str("/mode"))).collect::<Vec<_>>());
        }
    };
    client(None, spec.at("/tls/frontend/default/validation"));
    for port in spec.list("/tls/frontend/perPort") {
        client(Some(port.int("/port")), port.at("/tls/validation"));
    }
    out.extend(list("Client CA", authorities));
    out.extend(list("Client Validation", modes));
    out.extend(if_filled("Default Scope", spec, "/defaultScope"));
    if spec.has("/allowedListeners/namespaces") {
        out.push(item("Allowed Listener Sets", allowed(spec.at("/allowedListeners/namespaces"))));
    }
    out.extend(badge_list("Infrastructure Labels", spec.labels("/infrastructure/labels")));
    out.extend(annotations("Infrastructure Annotations", spec.labels("/infrastructure/annotations")));
    let parameters = spec.at("/infrastructure/parametersRef");
    if filled(parameters.at("/name")) {
        out.push(item("Infrastructure Parameters", refer_as(g, parameters, ("", ""), with_kind(parameters))));
    }
    out.extend(conditions(g, NEGATIVE));
    let listeners = spec.list("/listeners");
    if !listeners.is_empty() {
        out.push(Detail::Title("Listeners".into()));
        out.push(table(["Name", "Host", "Port", "TLS", "Certificates"], listeners.iter().map(|l| {
            let [name, host, mode] = cells(l, ["/name", "/hostname", "/tls/mode"]);
            let port = plain(format!("{}/{}", l.int("/port"), l.str("/protocol")));
            [name, host, port, mode, lines(l.list("/tls/certificateRefs").iter().map(|r| refer(g, r, SECRET)))]
        })));
    }
    for l in listeners {
        let mut rows = Vec::new();
        if l.has("/allowedRoutes/namespaces") {
            rows.push(item("Allowed Namespaces", allowed(l.at("/allowedRoutes/namespaces"))));
        }
        rows.extend(badge_list("Allowed Kinds", all(l, "/allowedRoutes/kinds", "/kind")));
        rows.extend(badge_list("TLS Options", l.pairs("/tls/options").map(pair).collect()));
        rows.extend(filters(g, "Filters", l.list("/filters/requests")));
        if let Some(state) = status.list("/listeners").iter().find(|s| s.str("/name") == l.str("/name")) {
            rows.push(field("Attached Routes", state, "/attachedRoutes"));
            rows.extend(badge_list("Supported Kinds", all(state, "/supportedKinds", "/kind")));
            rows.extend(conditions_row(state));
        }
        if !rows.is_empty() {
            out.push(Detail::Subtitle(format!("Listener: {}", l.str("/name")), None));
            out.extend(rows);
        }
    }
    out.extend(attached(g));
    out
}

fn conditions_row(of: &Value) -> Option<Detail> {
    let badges = condition_badges(of.list("/conditions"), NEGATIVE);
    (!badges.is_empty()).then(|| item("Conditions", badges))
}

pub fn class(c: &Value) -> Vec<Detail> {
    let mut out = vec![field("Controller", c, "/spec/controllerName")];
    out.extend(if_filled("Description", c, "/spec/description"));
    let parameters = c.at("/spec/parametersRef");
    if filled(parameters.at("/name")) {
        out.push(item("Parameters", refer_as(c, parameters, ("", ""), with_kind(parameters))));
    }
    out.extend(conditions(c, NEGATIVE));
    out.extend(badge_list("Supported Features", all(c, "/status/supportedFeatures", "/name")));
    out.push(Detail::Related(Related {
        title: "Gateways".into(),
        group: GROUP,
        kind: "Gateway",
        cell: Some(("class", c.str("/metadata/name").into())),
        columns: &["name", "namespace", "addresses", "status"],
        ..Related::default()
    }));
    out
}

/// The objects that a route or a policy belongs to, with what their controllers say. A controller can know one more than the object names.
fn states<'a>(owner: &'a Value, title: &'static str, named: Vec<&'a Value>, (states, reference): (&'a [Value], &str)) -> Vec<Detail> {
    let id = |to: &'a Value| (Reference::new(owner, to, PARENT).key(), to.str("/sectionName"), to.int("/port"));
    let mut all: Vec<&Value> = Vec::new();
    for to in named.into_iter().chain(states.iter().map(|s| s.at(reference))) {
        if !all.iter().any(|known| id(known) == id(to)) {
            all.push(to);
        }
    }
    let mut out = Vec::new();
    for to in all {
        let parent = Reference::new(owner, to, PARENT);
        out.push(Detail::Subtitle(format!("{}: {}", parent.kind, parent.name), None));
        out.push(item("Name", refer(owner, to, PARENT)));
        out.extend(parent.namespace.map(|n| item("Namespace", linked("v1", "Namespace", None, n))));
        out.extend(if_filled("Section", to, "/sectionName"));
        out.extend(if_filled("Port", to, "/port"));
        for state in states.iter().filter(|s| id(s.at(reference)) == id(to)) {
            out.push(field("Controller", state, "/controllerName"));
            out.extend(conditions_row(state));
        }
    }
    if !out.is_empty() {
        out.insert(0, Detail::Title(title.into()));
    }
    out
}

/// `path prefix → /v2`
fn new_path(path: &Value) -> Option<String> {
    match path.str("/type") {
        "" => None,
        "ReplacePrefixMatch" => Some(format!("path prefix → {}", path.str("/replacePrefixMatch"))),
        _ => Some(format!("path → {}", path.str("/replaceFullPath"))),
    }
}

/// The filters of one line each, and the YAML of those that are longer or not known.
fn filters(owner: &Value, name: &'static str, filters: &[Value]) -> Vec<Detail> {
    let (mut rows, mut long) = (Vec::new(), Vec::new());
    for filter in filters {
        let some = |of: &Value, name: &str, path: &str| filled(of.at(path)).then(|| format!("{name} {}", text(of.at(path))));
        let headers = |title: &str, of: &Value| {
            let change = |verb: &'static str, path| of.list(path).iter().map(move |h| format!("{verb} {}: {}", h.str("/name"), h.str("/value")));
            let removed = of.texts("/remove").into_iter().map(|h| format!("remove {h}"));
            plain(format!("{title}: {}", change("set", "/set").chain(change("add", "/add")).chain(removed).collect::<Vec<_>>().join(", ")))
        };
        rows.push(match filter.str("/type") {
            "RequestHeaderModifier" => headers("Request headers", filter.at("/requestHeaderModifier")),
            "ResponseHeaderModifier" => headers("Response headers", filter.at("/responseHeaderModifier")),
            "RequestRedirect" => {
                let to = filter.at("/requestRedirect");
                let parts = [some(to, "status", "/statusCode"), some(to, "scheme", "/scheme"), some(to, "host", "/hostname"), some(to, "port", "/port"), new_path(to.at("/path"))];
                plain(format!("Redirect: {}", parts.into_iter().flatten().collect::<Vec<_>>().join(", ")))
            }
            "URLRewrite" => {
                let to = filter.at("/urlRewrite");
                plain(format!("Rewrite: {}", [some(to, "host", "/hostname"), new_path(to.at("/path"))].into_iter().flatten().collect::<Vec<_>>().join(", ")))
            }
            "RequestMirror" => {
                let (to, mirror) = (filter.at("/requestMirror/backendRef"), filter.at("/requestMirror"));
                let mut line = plain("Mirror: ");
                line.extend(refer_as(owner, to, BACKEND, backend_label(to)));
                if mirror.has("/percent") {
                    line.push(Part::Text(format!("{}%", mirror.int("/percent"))));
                } else if mirror.has("/fraction") {
                    let of = mirror.at("/fraction/denominator").as_i64().unwrap_or(100);
                    line.push(Part::Text(format!("{}/{of}", mirror.int("/fraction/numerator"))));
                }
                line
            }
            "ExtensionRef" => {
                let to = filter.at("/extensionRef");
                plain("Extension: ").into_iter().chain(refer_as(owner, to, ("", ""), with_kind(to))).collect()
            }
            kind => {
                long.push(Detail::Code(format!("Filter {kind}"), yaml(filter), "yaml"));
                continue;
            }
        });
    }
    list(name, rows).into_iter().chain(long).collect()
}

/// `GET PathPrefix /api, header a = b, query c ~ d.*`
fn condition(wanted: &Value) -> String {
    let mut first = Vec::new();
    let method = wanted.at("/method");
    if method.is_object() {
        // A method of gRPC. A part that is not there matches all.
        let or_all = |path| if method.str(path).is_empty() { "*" } else { method.str(path) };
        first.push(format!("{} {}/{}", method.at("/type").as_str().unwrap_or("Exact"), or_all("/service"), or_all("/method")));
    } else if filled(method) {
        first.push(text(method));
    }
    if wanted.has("/path") {
        first.push(format!("{} {}", wanted.at("/path/type").as_str().unwrap_or("PathPrefix"), wanted.at("/path/value").as_str().unwrap_or("/")));
    }
    let mut out = vec![first.join(" ")];
    for (name, path) in [("header", "/headers"), ("query", "/queryParams")] {
        out.extend(wanted.list(path).iter().map(|h| {
            let sign = if h.str("/type") == "RegularExpression" { "~" } else { "=" };
            format!("{name} {} {sign} {}", h.str("/name"), h.str("/value"))
        }));
    }
    out.retain(|part| !part.is_empty());
    if out.is_empty() { "All requests".into() } else { out.join(", ") }
}

pub fn route(r: &Value) -> Vec<Detail> {
    let spec = r.at("/spec");
    let mut out: Vec<_> = badge_list("Hostnames", spec.texts("/hostnames")).into_iter().collect();
    out.extend(if_filled("Default Gateways", spec, "/useDefaultGateways"));
    out.extend(states(r, "Parents", parents(r).collect(), (r.list("/status/parents"), "/parentRef")));
    let rules = spec.list("/rules");
    if !rules.is_empty() {
        out.push(Detail::Title("Rules".into()));
    }
    for (i, rule) in rules.iter().enumerate() {
        let name = if rule.str("/name").is_empty() { String::new() } else { format!(": {}", rule.str("/name")) };
        out.push(Detail::Subtitle(format!("Rule {}{name}", i + 1), None));
        if matches!(r.str("/kind"), "HTTPRoute" | "GRPCRoute") {
            let matches = rule.list("/matches");
            out.push(item("Matches", if matches.is_empty() { plain("All requests") } else { lines(matches.iter().map(|m| plain(condition(m)))) }));
        }
        out.extend(filters(r, "Filters", rule.list("/filters")));
        let backends = rule.list("/backendRefs");
        // The weight says something only next to another one, or when it stops the traffic.
        let weighted = backends.len() > 1 || backends.iter().any(|b| b.at("/weight").as_i64() == Some(0));
        out.extend(list("Backends", backends.iter().map(|b| {
            let mut line = refer_as(r, b, BACKEND, backend_label(b));
            if weighted {
                line.push(Part::Text(format!("weight {}", b.at("/weight").as_i64().unwrap_or(1))));
            }
            line
        }).collect()));
        for backend in backends.iter().filter(|b| !b.list("/filters").is_empty()) {
            out.push(item("Filtered Backend", plain(backend_label(backend))));
            out.extend(filters(r, "Filters", backend.list("/filters")));
        }
        out.extend(badge_list("Timeouts", rule.pairs("/timeouts").map(pair).collect()));
        out.extend(badge_list("Retry", rule.pairs("/retry").map(pair).collect()));
        if filled(rule.at("/sessionPersistence")) {
            out.push(Detail::Code("Session Persistence".into(), yaml(rule.at("/sessionPersistence")), "yaml"));
        }
    }
    out
}

pub fn backend_tls_policy(p: &Value) -> Vec<Detail> {
    let (spec, validation) = (p.at("/spec"), p.at("/spec/validation"));
    let target = |t: &Value| {
        let mut line = refer_as(p, t, BACKEND, with_kind(t));
        line.extend(words(t.str("/sectionName")));
        line
    };
    let mut out: Vec<_> = list("Targets", spec.list("/targetRefs").iter().map(target).collect()).into_iter().collect();
    out.push(field("Hostname", validation, "/hostname"));
    let names = validation.list("/subjectAltNames").iter().map(|n| format!("{}: {}{}", n.str("/type"), n.str("/hostname"), n.str("/uri")));
    out.extend(badge_list("Subject Alt Names", names.collect()));
    out.extend(list("CA Certificates", validation.list("/caCertificateRefs").iter().map(|r| refer(p, r, SECRET)).collect()));
    out.extend(if_filled("Well-Known CA", validation, "/wellKnownCACertificates"));
    out.extend(badge_list("Options", spec.pairs("/options").map(pair).collect()));
    out.extend(states(p, "Status", Vec::new(), (p.list("/status/ancestors"), "/ancestorRef")));
    out
}

pub fn reference_grant(g: &Value) -> Vec<Detail> {
    let from = g.list("/spec/from").iter().map(|f| {
        let [group, kind] = cells(f, ["/group", "/kind"]);
        [group, kind, linked("v1", "Namespace", None, f.str("/namespace"))]
    });
    let to = g.list("/spec/to").iter().map(|t| {
        let [group, kind] = cells(t, ["/group", "/kind"]);
        [group, kind, if t.str("/name").is_empty() { plain("All") } else { refer(g, t, SECRET) }]
    });
    vec![
        Detail::Title("From".into()),
        table(["Group", "Kind", "Namespace"], from),
        Detail::Title("To".into()),
        table(["Group", "Kind", "Name"], to),
    ]
}
