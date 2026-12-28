use serde_json::Value;

use super::{badge_list, cells, conditions, field, filled, from_cell, if_filled, if_present, lines, linked, linked_by_group, table, words, yes_no};
use crate::details::{Detail, Part, badges, decode, item, link, plain};
use crate::format;
use crate::json::{Json, text};
use crate::kinds::cells::csr_state;
use crate::x509;

pub fn service_account(s: &Value) -> Vec<Detail> {
    let secret = |r: &Value| linked("v1", "Secret", Some(s.str("/metadata/namespace")), r.str("/name"));
    let mut out = vec![Detail::Tokens(s.str("/metadata/name").into())];
    let pull = s.list("/imagePullSecrets");
    if !pull.is_empty() {
        out.push(item("ImagePullSecrets", lines(pull.iter().map(secret))));
    }
    out.push(Detail::Title("Mountable secrets".into()));
    out.extend(s.list("/secrets").iter().filter_map(|r| match link("v1", "Secret", Some(s.str("/metadata/namespace")), r.str("/name")) {
        Part::Link(_, target) => Some(Detail::Mounted(target)),
        _ => None,
    }));
    out
}

pub fn role(r: &Value) -> Vec<Detail> {
    let rows = r.list("/rules").iter().map(|rule| {
        let [resources, verbs, names] = cells(rule, ["/resources", "/verbs", "/resourceNames"]);
        // The core group has an empty name.
        let groups: Vec<_> = rule.texts("/apiGroups").into_iter().map(|g| if g.is_empty() { "''".into() } else { g }).collect();
        [resources, verbs, words(groups.join(", ")), names]
    });
    vec![Detail::Title("Rules".into()), table(["Resources", "Verbs", "Api Groups", "Resource Names"], rows)]
}

pub fn role_binding(b: &Value) -> Vec<Detail> {
    let role = b.at("/roleRef");
    let [kind, group] = cells(role, ["/kind", "/apiGroup"]);
    let name = linked_by_group("rbac.authorization.k8s.io", role.str("/kind"), Some(b.str("/metadata/namespace")), role.str("/name"));
    let mut out = vec![
        Detail::Title("Reference".into()),
        table(["Kind", "Name", "API Group"], [[kind, name, group]].into_iter()),
        Detail::Title("Bindings".into()),
    ];
    let rows = b.list("/subjects").iter().map(|s| {
        let [kind, mut name] = cells(s, ["/kind", "/name"]);
        let namespace = s.str("/namespace");
        if s.str("/kind") == "ServiceAccount" {
            name = linked("v1", "ServiceAccount", Some(namespace), s.str("/name"));
        }
        [kind, name, linked("v1", "Namespace", None, namespace)]
    });
    out.push(Detail::Subjects(rows.collect()));
    out
}

/// `1 - 10`
fn ranges(list: &[Value]) -> Vec<String> {
    list.iter().map(|r| format!("{} - {}", r.int("/min"), r.int("/max"))).collect()
}

pub fn psp(p: &Value) -> Vec<Detail> {
    let spec = p.at("/spec");
    let list = |name: &'static str, path: &str| if_present(name, spec, path);
    let names = |name: &'static str, path: &str, key: &str| spec.has(path).then(|| item(name, words(super::all(spec, path, key).join(", "))));
    let flag = |name: &'static str, path: &str| Some(item(name, yes_no(spec.flag(path))));
    let mut out: Vec<_> = [
        list("Allowed Capabilities", "/allowedCapabilities"),
        list("Volumes", "/volumes"),
        names("Allowed CSI Drivers", "/allowedCSIDrivers", "/name"),
        names("Allowed Flex Volumes", "/allowedFlexVolumes", "/driver"),
        list("Allowed Proc Mount Types", "/allowedProcMountTypes"),
        list("Allowed Unsafe Sysctls", "/allowedUnsafeSysctls"),
        list("Forbidden Sysctls", "/forbiddenSysctls"),
        flag("Allow Privilege Escalation", "/allowPrivilegeEscalation"),
        flag("Privileged", "/privileged"),
        flag("Read-only Root Filesystem", "/readOnlyRootFilesystem"),
        list("Default Add Capabilities", "/defaultAddCapabilities"),
        list("Required Drop Capabilities", "/requiredDropCapabilities"),
        flag("Host IPC", "/hostIPC"),
        flag("Host Network", "/hostNetwork"),
        flag("Host PID", "/hostPID"),
        badge_list("Host Ports (Min-Max)", ranges(spec.list("/hostPorts"))),
    ]
    .into_iter()
    .flatten()
    .collect();
    if spec.has("/allowedHostPaths") {
        let rows = spec.list("/allowedHostPaths").iter().map(|h| [words(h.str("/pathPrefix")), yes_no(h.flag("/readOnly"))]);
        out.extend([Detail::Title("Allowed Host Paths".into()), table(["Path Prefix", "Read-only"], rows)]);
    }
    for (title, path) in [("Fs Group", "/fsGroup"), ("Run As Group", "/runAsGroup"), ("Run As User", "/runAsUser"), ("Supplemental Groups", "/supplementalGroups")] {
        if spec.has(path) {
            out.extend([Detail::Title(title.into()), field("Rule", spec.at(path), "/rule")]);
            out.extend(badge_list("Ranges (Min-Max)", ranges(spec.at(path).list("/ranges"))));
        }
    }
    let class = spec.at("/runtimeClass");
    if !class.is_null() {
        let or_dash = |path: &str| plain(Some(text(class.at(path))).filter(|t| !t.is_empty()).unwrap_or_else(|| "-".into()));
        out.extend([
            Detail::Title("Runtime Class".into()),
            item("Allowed Runtime Class Names", or_dash("/allowedRuntimeClassNames")),
            item("Default Runtime Class Name", or_dash("/defaultRuntimeClassName")),
        ]);
    }
    let linux = spec.at("/seLinux");
    if !linux.is_null() {
        out.extend([Detail::Title("Se Linux".into()), field("Rule", linux, "/rule")]);
        let options = linux.at("/seLinuxOptions");
        if !options.is_null() {
            out.extend([field("Level", options, "/level"), field("Role", options, "/role"), field("Type", options, "/type"), field("User", options, "/user")]);
        }
    }
    out
}

fn name_items(name: &x509::Name) -> impl Iterator<Item = Detail> {
    [("Common Name", "CN"), ("Organization", "O")].into_iter().filter_map(|(title, key)| {
        let values: Vec<_> = name.iter().filter(|(k, _)| k == key).map(|(_, v)| v.as_str()).collect();
        (!values.is_empty()).then(|| item(title, plain(values.join(", "))))
    })
}

fn alt_names(names: &x509::AltNames) -> impl Iterator<Item = Detail> {
    let all = [("DNS Names", &names.dns), ("IP Addresses", &names.ips), ("Email Addresses", &names.emails), ("URIs", &names.uris)];
    all.into_iter().filter(|(_, list)| !list.is_empty()).map(|(title, list)| item(title, plain(list.join(", "))))
}

/// The section for the certificates in values that are base64.
pub fn certificates<'a>(values: impl Iterator<Item = (&'a str, &'a str)>) -> Vec<Detail> {
    let mut out = Vec::new();
    for (key, value) in values {
        let chain = decode(value).map(|pem| x509::certificates(&pem)).unwrap_or_default();
        for (ix, one) in chain.iter().enumerate() {
            out.push(Detail::Subtitle(if chain.len() > 1 { format!("{key} ({}/{})", ix + 1, chain.len()) } else { key.to_owned() }, None));
            out.extend(name_items(&one.subject));
            let issuer = one.issuer.iter().find(|(k, _)| k == "CN").map(|(_, v)| v.clone());
            let issuer = issuer.unwrap_or_else(|| one.issuer.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", "));
            out.extend((!issuer.is_empty()).then(|| item("Issuer", plain(issuer))));
            out.extend(alt_names(&one.names));
            out.push(item("Serial Number", plain(one.serial.clone())));
            out.push(item("Not Before", plain(format::local_time(one.not_before))));
            out.push(item("Expires", vec![Part::Expiry(one.not_after)]));
            out.extend(one.public_key.clone().map(|key| item("Public Key", plain(key))));
            out.push(item("SHA-256 Fingerprint", plain(one.fingerprint.clone())));
        }
    }
    if !out.is_empty() {
        out.insert(0, Detail::Title("Certificates".into()));
    }
    out
}

pub fn csr(c: &Value) -> Vec<Detail> {
    let spec = c.at("/spec");
    let mut out = vec![field("Signer", spec, "/signerName")];
    out.extend(spec.at("/expirationSeconds").as_i64().map(|s| item("Requested Duration", plain(format::age(s)))));
    out.extend(badge_list("Usages", spec.texts("/usages")));
    out.push(item("State", from_cell(csr_state(c))));
    out.extend(conditions(c, &[]));
    if ["/username", "/uid", "/groups", "/extra"].iter().any(|path| filled(spec.at(path))) {
        out.push(Detail::Title("Requestor".into()));
        out.extend(if_filled("Username", spec, "/username"));
        out.extend(if_filled("UID", spec, "/uid"));
        out.extend(badge_list("Groups", spec.texts("/groups")));
        out.extend(spec.pairs("/extra").map(|(key, values)| Detail::Item(key.clone().into(), badges(values.texts("")))));
    }
    out.push(Detail::Title("Request".into()));
    match decode(spec.str("/request")).and_then(|pem| x509::request(&pem)) {
        None => out.push(item("Request", plain("This is not a PEM text with a certificate request."))),
        Some(request) => {
            let all = request.subject.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ");
            let has_more = request.subject.iter().any(|(k, _)| k != "CN" && k != "O");
            out.extend(name_items(&request.subject));
            out.extend(has_more.then(|| item("Subject", plain(all))));
            out.extend(alt_names(&request.names));
            out.extend(request.public_key.map(|key| item("Public Key", plain(key))));
        }
    }
    out.extend(certificates([("Issued certificate", c.str("/status/certificate"))].into_iter()));
    out
}
