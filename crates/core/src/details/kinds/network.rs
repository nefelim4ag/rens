use serde_json::Value;

use super::workloads::port;
use super::{
    badge_list, cells, conditions, duration, field, filled, if_filled, lines, linked, linked_by_group, named, namespace, pair, table, time_field, words,
};
use crate::details::{Detail, Part, Related, badges, item, plain};
use crate::json::{Json, text};
use crate::kinds::cells::{external_ips, ingress_routes};
use crate::model::Tone;

pub fn service(s: &Value) -> Vec<Detail> {
    let spec = s.at("/spec");
    let selector = spec.labels("/selector");
    let forwarded = !selector.is_empty();
    let mut out = vec![item("Selector", badges(selector)), field("Type", spec, "/type"), field("Session Affinity", spec, "/sessionAffinity")];
    out.extend(if_filled("Internal Traffic Policy", spec, "/internalTrafficPolicy"));
    out.extend(if_filled("Traffic Distribution", spec, "/trafficDistribution"));
    out.extend(badge_list("Topology Keys", spec.texts("/topologyKeys")));
    let switch = |name, path: &str| spec.has(path).then(|| item(name, vec![Part::Bool(spec.flag(path))]));
    out.extend(switch("Publish Not Ready Address", "/publishNotReadyAddresses"));
    if spec.has("/sessionAffinityConfig") {
        out.push(Detail::Title("Session Affinity Config".into()));
        if spec.has("/sessionAffinityConfig/clientIP") {
            out.push(item("Client IP Timeout", plain(duration(spec.int("/sessionAffinityConfig/clientIP/timeoutSeconds")))));
        }
    }
    if spec.str("/type") == "LoadBalancer" {
        out.push(Detail::Title("Load Balancer".into()));
        out.extend(switch("Allocate Load Balancer Node Ports", "/allocateLoadBalancerNodePorts"));
        out.extend(if_filled("Load Balancer IP", spec, "/loadBalancerIP"));
        out.extend(if_filled("Load Balancer Class", spec, "/loadBalancerClass"));
        out.extend(if_filled("External Traffic Policy", spec, "/externalTrafficPolicy"));
        out.extend(if_filled("Health Check Node Port", spec, "/healthCheckNodePort"));
        for balancer in s.list("/status/loadBalancer/ingress") {
            out.extend(if_filled("Hostname", balancer, "/hostname"));
            out.extend(if_filled("IP", balancer, "/ip"));
            out.extend(if_filled("IP Mode", balancer, "/ipMode"));
            let mut ports: Vec<_> = balancer.list("/ports").iter().collect();
            if !ports.is_empty() {
                ports.sort_by_key(|p| p.int("/port"));
                let rows = ports.into_iter().map(|p| {
                    let [number, error] = cells(p, ["/port", "/error"]);
                    [number, plain(p.at("/protocol").as_str().unwrap_or("TCP")), error]
                });
                out.push(table(["Port", "Protocol", "Error"], rows));
            }
        }
    }
    out.push(Detail::Title("Connection".into()));
    out.extend(if_filled("Cluster IP", spec, "/clusterIP"));
    out.extend(badge_list("Cluster IPs", spec.texts("/clusterIPs")));
    out.extend(if_filled("IP family policy", spec, "/ipFamilyPolicy"));
    if !spec.list("/ipFamilies").is_empty() {
        out.push(field("IP families", spec, "/ipFamilies"));
    }
    let ports = spec.list("/ports");
    let mut external = external_ips(s);
    if external.is_empty() && filled(spec.at("/externalName")) {
        external.push(spec.str("/externalName").into());
    }
    if !external.is_empty() {
        let has = |number| ports.iter().any(|p| p.int("/port") == number);
        let protocol = if has(443) { Some("https") } else { has(80).then_some("http") };
        out.push(item("External IPs", lines(external.into_iter().map(|ip| vec![protocol.map_or_else(|| Part::Text(ip.clone()), |p| Part::Url(format!("{p}://{ip}")))]))));
    }
    if !ports.is_empty() {
        let ports = ports.iter().map(|p| {
            let (number, protocol) = (p.at("/port"), p.at("/protocol").as_str().unwrap_or("TCP"));
            let node = if filled(p.at("/nodePort")) { format!("{} → ", p.int("/nodePort")) } else { String::new() };
            let app = if filled(p.at("/appProtocol")) { format!("/{}", p.str("/appProtocol")) } else { String::new() };
            let target = if p.has("/targetPort") { p.at("/targetPort") } else { number };
            let label = format!("{}{node}{}{app} → {}/{protocol}", named(p), text(number), text(target));
            vec![if forwarded { port(s, "Service", number, protocol, label) } else { Part::Text(label) }]
        });
        out.push(item("Ports", lines(ports)));
    }
    out.push(Detail::Related(Related {
        title: "Endpoint Slices".into(),
        group: "discovery.k8s.io",
        kind: "EndpointSlice",
        namespace: namespace(s),
        owner: Some(s.str("/metadata/uid").into()),
        columns: &["name", "addressType", "ports", "endpoints"],
        ..Related::default()
    }));
    let conditions = s.list("/status/loadBalancer/conditions");
    if !conditions.is_empty() {
        out.push(Detail::Title("Conditions".into()));
    }
    for c in conditions {
        out.extend([time_field("Last Transition Time", c, "/lastTransitionTime"), field("Reason", c, "/reason"), field("Status", c, "/status")]);
        out.extend(if_filled("Type", c, "/type"));
        out.push(field("Message", c, "/message"));
    }
    out
}

/// The object behind an address. It can have no version.
fn target(owner: &Value, endpoint: &Value) -> Vec<Part> {
    let to = endpoint.at("/targetRef");
    let own = owner.str("/metadata/namespace");
    linked(to.str("/apiVersion"), to.str("/kind"), Some(to.at("/namespace").as_str().unwrap_or(own)), to.str("/name"))
}

fn port_table(ports: &[Value]) -> Detail {
    table(["Port", "Name", "Protocol"], ports.iter().map(|p| cells(p, ["/port", "/name", "/protocol"])))
}

pub fn endpoint_slice(e: &Value) -> Vec<Detail> {
    if !e.has("/endpoints") || !e.has("/ports") {
        return Vec::new();
    }
    let mut out = vec![Detail::Title("Endpoints".into())];
    let (endpoints, ports) = (e.list("/endpoints"), e.list("/ports"));
    if !endpoints.is_empty() {
        out.push(Detail::Subtitle("Addresses".into(), None));
        let rows = endpoints.iter().flat_map(|endpoint| {
            endpoint.texts("/addresses").into_iter().map(move |address| {
                let known = [
                    ("Ready", "/conditions/ready", Tone::Hex(0x4caf50)),
                    ("Serving", "/conditions/serving", Tone::Hex(0x068dbf)),
                    ("Terminating", "/conditions/terminating", Tone::Hex(0x4c5053)),
                ];
                let [host, zone] = cells(endpoint, ["/hostname", "/zone"]);
                [
                    plain(address),
                    host,
                    linked("v1", "Node", None, endpoint.str("/nodeName")),
                    zone,
                    target(e, endpoint),
                    known.into_iter().filter(|(_, path, _)| endpoint.flag(path)).map(|(name, _, tone)| Part::Badge(name.into(), tone, name.into())).collect(),
                ]
            })
        });
        out.push(table(["IP", "Hostname", "Node", "Zone", "Target", "Conditions"], rows));
    }
    if !ports.is_empty() {
        out.extend([Detail::Subtitle("Ports".into(), None), port_table(ports)]);
    }
    out
}

pub fn endpoints(e: &Value) -> Vec<Detail> {
    let mut out = vec![Detail::Title("Subsets".into())];
    for subset in e.list("/subsets") {
        for (title, path) in [("Addresses", "/addresses"), ("Not Ready Addresses", "/notReadyAddresses")] {
            let addresses = subset.list(path);
            if !addresses.is_empty() {
                let rows = addresses.iter().map(|a| {
                    let [ip, host] = cells(a, ["/ip", "/hostname"]);
                    [ip, host, target(e, a)]
                });
                out.extend([Detail::Subtitle(title.into(), None), table(["IP", "Hostname", "Target"], rows)]);
            }
        }
        out.extend([Detail::Subtitle("Ports".into(), None), port_table(subset.list("/ports"))]);
    }
    out
}

pub fn ingress(i: &Value) -> Vec<Detail> {
    let spec = i.at("/spec");
    let mut out = Vec::new();
    let annotated = i.at("/metadata/annotations").get("kubernetes.io/ingress.class").and_then(Value::as_str).unwrap_or("");
    match spec.str("/ingressClassName") {
        "" if annotated.is_empty() => {}
        "" => out.push(item("Class", plain(annotated))),
        class => out.push(item("Class", linked("networking.k8s.io/v1", "IngressClass", None, class))),
    }
    let (rules, tls, backend) = (spec.list("/rules"), spec.list("/tls"), spec.at("/defaultBackend/service"));
    let mut ports = Vec::new();
    if rules.iter().any(|r| r.has("/http")) {
        ports.push("80".into());
    } else if rules.is_empty() && backend.has("/port/number") {
        ports.push(text(backend.at("/port/number")));
    }
    if !tls.is_empty() {
        ports.push("443".into());
    }
    out.push(item("Ports", words(ports.join(", "))));
    if spec.has("/tls") {
        out.push(item("TLS", lines(tls.iter().map(|t| linked("v1", "Secret", namespace(i).as_deref(), t.str("/secretName"))))));
    }
    let port = if backend.has("/port/number") { backend.at("/port/number") } else { backend.at("/port/name") };
    if filled(backend.at("/name")) && filled(port) {
        out.push(item("Service", plain(format!("{}:{}", backend.str("/name"), text(port)))));
    }
    out.push(Detail::Title("Rules".into()));
    // The routes come in the order of the rules and their paths.
    let mut routes = ingress_routes(i).into_iter();
    for rule in rules {
        let host = rule.str("/host");
        if !host.is_empty() {
            out.push(Detail::Subtitle(format!("Host: {host}"), None));
        }
        if rule.has("/http") {
            let paths = rule.list("/http/paths");
            let rows = paths.iter().zip(routes.by_ref().take(paths.len())).map(|(path, (url, service))| {
                let link = if host.is_empty() || host.contains('*') { Part::Text(url) } else { Part::Url(url) };
                [plain(path.at("/path").as_str().unwrap_or("/")), vec![link], words(service)]
            });
            out.push(table(["Path", "Link", "Backends"], rows));
        }
    }
    out.push(Detail::Title("Load-Balancer Ingress Points".into()));
    let points = i.list("/status/loadBalancer/ingress");
    if !points.is_empty() {
        let or_dash = |v: &Value| plain(if filled(v) { text(v) } else { "-".into() });
        out.push(table(["Hostname", "IP"], points.iter().map(|p| [or_dash(p.at("/hostname")), or_dash(p.at("/ip"))])));
    }
    out
}

pub fn ingress_class(i: &Value) -> Vec<Detail> {
    let mut out = vec![item("Controller", badges(vec![i.str("/spec/controller").into()]))];
    let to = i.at("/spec/parameters");
    if !to.is_null() {
        out.push(Detail::Title("Parameters".into()));
        out.push(item("Name", linked_by_group(to.str("/apiGroup"), to.str("/kind"), to.at("/namespace").as_str(), to.str("/name"))));
        out.extend(if_filled("Namespace", to, "/namespace"));
        out.extend([field("Scope", to, "/scope"), field("Kind", to, "/kind"), field("API Group", to, "/apiGroup")]);
    }
    out
}

/// A reference of the Gateway API to a certificate. Without a kind it is a secret, and without a namespace it is in the one of `object`.
fn certificate(object: &Value, reference: &Value) -> Vec<Part> {
    let or = |path: &str, other: String| Some(reference.str(path)).filter(|v| !v.is_empty()).map_or(other, Into::into);
    let own = namespace(object).unwrap_or_default();
    linked_by_group(reference.str("/group"), &or("/kind", "Secret".into()), Some(&or("/namespace", own)), reference.str("/name"))
}

/// A gateway, or a set of listeners for one.
pub fn gateway(g: &Value) -> Vec<Detail> {
    let spec = g.at("/spec");
    let mut out = Vec::new();
    let client = certificate(g, spec.at("/tls/backend/clientCertificateRef"));
    if !client.is_empty() {
        out.push(item("Client Certificate", client));
    }
    let mut authorities: Vec<_> = spec.list("/tls/frontend/default/validation/caCertificateRefs").iter().map(|r| certificate(g, r)).collect();
    for port in spec.list("/tls/frontend/perPort") {
        let number = || Part::Text(format!("{}: ", port.int("/port")));
        authorities.extend(port.list("/tls/validation/caCertificateRefs").iter().map(|r| [vec![number()], certificate(g, r)].concat()));
    }
    if !authorities.is_empty() {
        out.push(item("Client CA", lines(authorities)));
    }
    out.extend(conditions(g, &[]));
    let listeners = spec.list("/listeners");
    if !listeners.is_empty() {
        out.push(Detail::Title("Listeners".into()));
        out.push(table(["Name", "Host", "Port", "TLS", "Certificates"], listeners.iter().map(|l| {
            let [name, host, mode] = cells(l, ["/name", "/hostname", "/tls/mode"]);
            let port = plain(format!("{}/{}", l.int("/port"), l.str("/protocol")));
            [name, host, port, mode, lines(l.list("/tls/certificateRefs").iter().map(|r| certificate(g, r)))]
        })));
    }
    out
}

pub fn backend_tls_policy(p: &Value) -> Vec<Detail> {
    let validation = p.at("/spec/validation");
    let mut out = vec![field("Hostname", validation, "/hostname")];
    let authorities = validation.list("/caCertificateRefs");
    if !authorities.is_empty() {
        out.push(item("CA Certificates", lines(authorities.iter().map(|r| certificate(p, r)))));
    }
    out.extend(if_filled("Well-Known CA", validation, "/wellKnownCACertificates"));
    out
}

/// `app: web` and `tier (In): a, b`.
fn selector(selector: &Value) -> Vec<String> {
    let mut out: Vec<_> = selector.pairs("/matchLabels").map(pair).collect();
    out.extend(selector.list("/matchExpressions").iter().map(|e| {
        let values = if e.has("/values") { format!(": {}", text(e.at("/values"))) } else { String::new() };
        format!("{} ({}){values}", e.str("/key"), e.str("/operator"))
    }));
    out
}

pub fn network_policy(n: &Value) -> Vec<Detail> {
    let pods = selector(n.at("/spec/podSelector"));
    let pods = if pods.is_empty() { plain("(empty) (Allowing the specific traffic to all pods in this namespace)") } else { badges(pods) };
    let mut out = vec![item("Pod Selector", pods)];
    for (title, path, from, name) in [("Ingress", "/spec/ingress", "/from", "From"), ("Egress", "/spec/egress", "/to", "To")] {
        if !n.has(path) {
            continue;
        }
        out.push(Detail::Title(title.into()));
        let rules = n.list(path);
        for (i, rule) in rules.iter().enumerate() {
            if rules.len() > 1 {
                out.push(Detail::Subtitle(format!("Rule {}", i + 1), None));
            }
            if rule.has("/ports") {
                let ports = rule.list("/ports").iter().map(|p| {
                    let port = if p.has("/port") { text(p.at("/port")) } else { "<all>".into() };
                    let end = p.at("/endPort").as_i64().map(|end| format!(":{end}")).unwrap_or_default();
                    plain(format!("{}:{port}{end}", p.at("/protocol").as_str().unwrap_or("TCP")))
                });
                out.push(item("Ports", lines(ports)));
            }
            // Each peer has its own heading, because the selectors of one peer are joined by "and" and the peers by "or".
            for peer in rule.list(from) {
                out.push(Detail::Subtitle(name.into(), None));
                let block = peer.at("/ipBlock");
                if filled(block.at("/cidr")) {
                    let except = if block.list("/except").is_empty() { String::new() } else { format!(", except: {}", text(block.at("/except"))) };
                    out.push(item("ipBlock", plain(format!("cidr: {}{except}", block.str("/cidr")))));
                }
                for (name, path) in [("namespaceSelector", "/namespaceSelector"), ("podSelector", "/podSelector")] {
                    if peer.has(path) {
                        let list = selector(peer.at(path));
                        out.push(item(name, if list.is_empty() { plain("(empty)") } else { lines(list.into_iter().map(plain)) }));
                    }
                }
            }
        }
    }
    out
}
