use serde_json::Value;

use super::{
    all_or_badges, badge_list, cells, conditions, field, filled, if_filled, if_present, lines, linked_with_kind, pair, requirements, selector_badges,
    start_case, table, time_field, tolerations, words,
};
use crate::details::{Detail, Part, badges, decode, item, plain};
use crate::format;
use crate::json::{Json, text};
use crate::kinds::cells::{condition_tone, hpa_metrics, metric_source};

fn number(name: &'static str, object: &Value, path: &str) -> Detail {
    item(name, plain(object.int(path).to_string()))
}

pub fn config_map(c: &Value) -> Vec<Detail> {
    let mut data = c.pairs("/data").map(|(key, value)| Detail::ConfigValue { key: key.clone(), value: text(value) }).peekable();
    let title = data.peek().map(|_| Detail::Title("Data".into()));
    let certificates = super::access::certificates(c.pairs("/data").map(|(key, value)| (key.as_str(), text(value))));
    certificates.into_iter().chain(title).chain(data).collect()
}

pub fn secret(s: &Value) -> Vec<Detail> {
    let mut data = s.pairs("/data").map(|(key, value)| Detail::SecretValue { key: key.clone(), base64: text(value) }).peekable();
    let title = data.peek().map(|_| Detail::Title("Data".into()));
    let certificates = super::access::certificates(s.pairs("/data").filter_map(|(key, value)| Some((key.as_str(), decode(value.str(""))?))));
    [field("Type", s, "/type")].into_iter().chain(certificates).chain(title).chain(data).collect()
}

pub fn resource_quota(q: &Value) -> Vec<Detail> {
    let used = q.at("/status/used");
    let quotas = q.pairs("/status/hard").filter(|(_, hard)| !hard.is_null()).map(|(name, hard)| {
        let (used, hard) = (used.get(name).map_or_else(|| "0".into(), text), text(hard));
        let usage = match (format::quantity(&used), format::quantity(&hard)) {
            (Some(_), Some(0.)) => " (100%)".into(),
            (Some(used), Some(hard)) => format!(" ({}%)", (used / hard * 10_000.).round() / 100.),
            _ => String::new(),
        };
        plain(format!("{name}: {used} / {hard}{usage}"))
    });
    let mut out = vec![item("Quotas", lines(quotas))];
    let scopes = q.list("/spec/scopeSelector/matchExpressions");
    if !scopes.is_empty() {
        out.push(Detail::Title("Scope Selector".into()));
        out.push(table(["Operator", "Scope name", "Values"], scopes.iter().map(|s| cells(s, ["/operator", "/scopeName", "/values"]))));
    }
    out
}

pub fn limit_range(l: &Value) -> Vec<Detail> {
    let mut out = Vec::new();
    let compute: &[&str] = &["cpu", "memory", "ephemeral-storage"];
    for (title, kind, resources) in [
        ("Container Limits", "Container", compute),
        ("Pod Limits", "Pod", compute),
        ("Persistent Volume Claim Limits", "PersistentVolumeClaim", &["storage"]),
    ] {
        let limits: Vec<_> = l.list("/spec/limits").iter().filter(|limit| limit.str("/type") == kind).collect();
        if limits.is_empty() {
            continue;
        }
        out.push(Detail::Title(title.into()));
        for resource in resources {
            let limit = |limit: &&Value| {
                ["min", "max", "default", "defaultRequest", "maxLimitRequestRatio"]
                    .into_iter()
                    .filter_map(|part| Some((part, limit.get(part)?.get(resource).filter(|v| filled(v))?)))
                    .map(|(part, amount)| format!("{part}:{}", text(amount)))
                    .collect::<Vec<_>>()
            };
            out.push(item(resource, badges(limits.iter().flat_map(limit).collect())));
        }
    }
    out
}

pub fn hpa(h: &Value) -> Vec<Detail> {
    let spec = h.at("/spec");
    let own = h.at("/metadata/namespace").as_str();
    let mut out = vec![
        item("Reference", linked_with_kind(spec.at("/scaleTargetRef"), own)),
        number("Min Pods", spec, "/minReplicas"),
        number("Max Pods", spec, "/maxReplicas"),
        number("Replicas", h, "/status/currentReplicas"),
    ];
    out.extend(conditions(h, &[]));
    let mut rows: Vec<_> = spec.list("/metrics").iter().zip(hpa_metrics(h)).map(|(metric, values)| [metric_name(metric, own), plain(values)]).collect();
    // Only `autoscaling/v1` has this field.
    if let Some(target) = spec.at("/targetCPUUtilizationPercentage").as_i64().filter(|t| *t != 0) {
        let current = h.at("/status/currentCPUUtilizationPercentage").as_i64().map_or("unknown".into(), |c| format!("{c}%"));
        rows = vec![[plain("CPU Utilization percentage"), plain(format!("{current} / {target}%"))]];
    }
    if !rows.is_empty() {
        out.extend([Detail::Title("Metrics".into()), table(["Name", "Current / Target"], rows.into_iter())]);
    }
    let behavior = spec.at("/behavior");
    if behavior.has("/scaleUp") || behavior.has("/scaleDown") {
        out.push(Detail::Title("Behavior".into()));
        for (title, path) in [("Scale Up", "/scaleUp"), ("Scale Down", "/scaleDown")] {
            let rules = behavior.at(path);
            if rules.is_null() {
                continue;
            }
            out.push(Detail::Subtitle(title.into(), None));
            if rules.has("/stabilizationWindowSeconds") {
                out.push(item("Stabilization Window", plain(format!("{}s", rules.int("/stabilizationWindowSeconds")))));
            }
            out.extend(if_present("Select Policy", rules, "/selectPolicy"));
            out.extend(if_present("Tolerance", rules, "/tolerance"));
            let policies = rules.list("/policies");
            if !policies.is_empty() {
                let rows = policies.iter().map(|p| {
                    let [kind, value] = cells(p, ["/type", "/value"]);
                    [kind, value, plain(format!("{}s", p.int("/periodSeconds")))]
                });
                out.push(table(["Type", "Value", "Period"], rows));
            }
        }
    }
    out
}

fn metric_name(metric: &Value, namespace: Option<&str>) -> Vec<Part> {
    let source = metric_source(metric);
    let name = if filled(source.at("/metricName")) { source.str("/metricName") } else { source.str("/metric/name") };
    match metric.str("/type") {
        "Resource" | "ContainerResource" => plain(format!("Resource {} on Pods", source.str("/name"))),
        "Pods" => plain(format!("{name} on Pods")),
        "Object" => {
            let mut parts = plain(format!("{name} on "));
            parts.extend(linked_with_kind(source.at("/describedObject"), namespace));
            parts
        }
        "External" => {
            let selector = if source.has("/metricSelector") { source.at("/metricSelector") } else { source.at("/metric/selector") };
            if selector.is_null() { plain(name) } else { plain(format!("{name} on {selector}")) }
        }
        _ => plain("unknown"),
    }
}

/// `Cpu: 25m`, one line for each resource.
fn amounts(name: &'static str, object: &Value, path: &str) -> Option<Detail> {
    object.has(path).then(|| item(name, lines(object.pairs(path).map(|(key, value)| plain(format!("{}: {}", start_case(key), text(value)))))))
}

pub fn vpa(v: &Value) -> Vec<Detail> {
    let (spec, status) = (v.at("/spec"), v.at("/status"));
    let recommender = spec.list("/recommenders").first().map_or("default", |r| r.str("/name"));
    let container = |of: &Value| of.at("/containerName").as_str().unwrap_or("<unknown>").to_owned();
    let or = |name: &'static str, object: &Value, path: &str, default: &str| item(name, plain(object.at(path).as_str().unwrap_or(default)));
    let mut out = vec![item("Reference", linked_with_kind(spec.at("/targetRef"), v.at("/metadata/namespace").as_str())), item("Recommender", words(recommender))];
    if !status.is_null() {
        out.push(Detail::Title("Status".into()));
        let ready = status.list("/conditions").iter().filter(|c| c.str("/status") == "True").map(|c| {
            let why = if filled(c.at("/message")) { c.str("/message") } else { c.str("/reason") };
            Part::Badge(c.str("/type").into(), condition_tone(c.str("/type")), format!("{why} ({})", c.str("/lastTransitionTime")))
        });
        out.push(item("Status", ready.collect()));
        for r in status.list("/recommendation/containerRecommendations") {
            out.push(Detail::Title(format!("Container Recommendation for {}", container(r)).into()));
            for (name, path) in [("target", "/target"), ("lowerBound", "/lowerBound"), ("upperBound", "/upperBound"), ("uncappedTarget", "/uncappedTarget")] {
                out.extend(amounts(name, r, path));
            }
        }
    }
    let update = spec.at("/updatePolicy");
    if !update.is_null() {
        out.extend([Detail::Title("Update Policy".into()), or("updateMode", update, "/updateMode", "Auto"), field("minReplicas", update, "/minReplicas")]);
    }
    for p in spec.list("/resourcePolicy/containerPolicies") {
        out.push(Detail::Title(format!("Container Policy for {}", container(p)).into()));
        out.push(or("mode", p, "/mode", "Auto"));
        out.extend(amounts("minAllowed", p, "/minAllowed"));
        out.extend(amounts("maxAllowed", p, "/maxAllowed"));
        let controlled = text(p.at("/controlledResources"));
        out.push(item("controlledResources", plain(if controlled.is_empty() { "cpu, memory".into() } else { controlled })));
        out.push(or("controlledValues", p, "/controlledValues", "RequestsAndLimits"));
    }
    out
}

pub fn pdb(p: &Value) -> Vec<Detail> {
    let spec = p.at("/spec");
    let or_none = |name: &'static str, path: &str| item(name, plain(if spec.has(path) { text(spec.at(path)) } else { "N/A".into() }));
    let eviction = match spec.str("/unhealthyPodEvictionPolicy") {
        "" => "IfHealthyBudget (default)",
        policy => policy,
    };
    let mut out: Vec<_> = selector_badges(spec.at("/selector")).into_iter().collect();
    out.extend([
        or_none("Min Available", "/minAvailable"),
        or_none("Max Unavailable", "/maxUnavailable"),
        number("Current Healthy", p, "/status/currentHealthy"),
        number("Desired Healthy", p, "/status/desiredHealthy"),
        item("Unhealthy Pod Eviction Policy", plain(eviction)),
    ]);
    out.extend(conditions(p, &[]));
    out
}

pub fn priority_class(p: &Value) -> Vec<Detail> {
    vec![field("Description", p, "/description"), field("Value", p, "/value"), item("Global Default", plain(p.flag("/globalDefault").to_string()))]
}

pub fn runtime_class(r: &Value) -> Vec<Detail> {
    let mut out = vec![field("Handler", r, "/handler")];
    let fixed: Vec<_> = r.pairs("/overhead/podFixed").map(pair).collect();
    if !fixed.is_empty() {
        out.push(item("Pod Fixed", plain(fixed.join(", "))));
    }
    out.extend(badge_list("Node Selector", r.pairs("/scheduling/nodeSelector").map(pair).collect()));
    out.extend(tolerations(r.list("/scheduling/tolerations")));
    out
}

pub fn lease(l: &Value) -> Vec<Detail> {
    let spec = l.at("/spec");
    let mut out = vec![field("Holder Identity", spec, "/holderIdentity"), field("Lease Duration Seconds", spec, "/leaseDurationSeconds")];
    out.extend(if_present("Lease Transitions", spec, "/leaseTransitions"));
    if filled(spec.at("/acquireTime")) {
        out.push(time_field("Acquire Time", spec, "/acquireTime"));
    }
    out.push(time_field("Renew Time", spec, "/renewTime"));
    out
}

/// The rules that say which requests a webhook or a policy sees.
fn admission_rules(name: &'static str, rules: &[Value]) -> Detail {
    let rules = rules.iter().flat_map(|rule| {
        let groups: Vec<_> = rule.texts("/apiGroups").into_iter().map(|g| if g.is_empty() { "core".into() } else { g }).collect();
        let mut out = vec![plain(format!("API Groups: {}", groups.join(", ")))];
        out.extend([("API Versions", "/apiVersions"), ("Operations", "/operations")].map(|(name, path)| plain(format!("{name}: {}", text(rule.at(path))))));
        let rest = [("Resources", "/resources"), ("Resource Names", "/resourceNames"), ("Scope", "/scope")];
        out.extend(rest.iter().filter(|(_, path)| filled(rule.at(path))).map(|(name, path)| plain(format!("{name}: {}", text(rule.at(path))))));
        out
    });
    item(name, lines(rules))
}

pub fn webhooks(w: &Value) -> Vec<Detail> {
    let list = w.list("/webhooks");
    let mut out = vec![field("API version", w, "/apiVersion"), Detail::Title("Webhooks".into())];
    if list.is_empty() {
        out.push(item("", plain("No webhooks set")));
    }
    for hook in list {
        let service = hook.at("/clientConfig/service");
        let client = [("Name", "/name"), ("Namespace", "/namespace")].map(|(name, path)| plain(format!("{name}: {}", service.str(path))));
        let selector = |name, path: &str| item(name, if hook.has(path) { badges(requirements(hook.at(path))) } else { Vec::new() });
        out.extend([
            field("Name", hook, "/name"),
            item("Client Config", if filled(service.at("/name")) { lines(client) } else { Vec::new() }),
            field("Match Policy", hook, "/matchPolicy"),
            field("Failure Policy", hook, "/failurePolicy"),
            field("Admission Review Versions", hook, "/admissionReviewVersions"),
        ]);
        out.extend(if_filled("Reinvocation Policy", hook, "/reinvocationPolicy"));
        out.extend([
            field("Side Effects", hook, "/sideEffects"),
            field("Timeout Seconds", hook, "/timeoutSeconds"),
            selector("Namespace Selector", "/namespaceSelector"),
            selector("Object Selector", "/objectSelector"),
            admission_rules("Rules", hook.list("/rules")),
        ]);
    }
    out
}

/// A list of named expressions under a title, or nothing when it is empty.
fn expressions(title: &'static str, list: &[Value], name: &str, expression: &str) -> Vec<Detail> {
    let title = (!list.is_empty()).then(|| Detail::Title(title.into()));
    title.into_iter().chain(list.iter().map(|e| field(text(e.at(name)), e, expression))).collect()
}

fn matched_resources(title: &'static str, resources: &Value) -> Vec<Detail> {
    if resources.is_null() {
        return Vec::new();
    }
    let mut out = vec![Detail::Title(title.into())];
    out.extend(if_filled("Match Policy", resources, "/matchPolicy"));
    for (name, path) in [("Namespace Selector", "/namespaceSelector"), ("Object Selector", "/objectSelector")] {
        if resources.has(path) {
            out.push(item(name, all_or_badges(resources.at(path))));
        }
    }
    out.push(admission_rules("Resource Rules", resources.list("/resourceRules")));
    out
}

pub fn admission_policy(p: &Value) -> Vec<Detail> {
    let spec = p.at("/spec");
    let mutating = p.str("/kind") == "MutatingAdmissionPolicy";
    let mut out = vec![field("API version", p, "/apiVersion"), field("Failure Policy", spec, "/failurePolicy")];
    if mutating {
        out.push(field("Reinvocation Policy", spec, "/reinvocationPolicy"));
    }
    if spec.has("/paramKind") {
        let kind: Vec<_> = [spec.str("/paramKind/apiVersion"), spec.str("/paramKind/kind")].into_iter().filter(|t| !t.is_empty()).collect();
        out.push(item("Param Kind", words(kind.join("/"))));
    }
    out.extend(expressions("Match Conditions", spec.list("/matchConditions"), "/name", "/expression"));
    out.extend(expressions("Variables", spec.list("/variables"), "/name", "/expression"));
    let (title, path, none) =
        if mutating { ("Mutations", "/mutations", "No mutations set") } else { ("Validations", "/validations", "No validations set") };
    out.push(Detail::Title(title.into()));
    if spec.list(path).is_empty() {
        out.push(item("", plain(none)));
    }
    for rule in spec.list(path) {
        if mutating {
            out.push(field("Patch Type", rule, "/patchType"));
            out.extend(if_filled("Expression", rule, "/applyConfiguration/expression"));
            out.extend(if_filled("Expression", rule, "/jsonPatch/expression"));
        } else {
            out.push(field("Expression", rule, "/expression"));
            out.extend(if_filled("Message", rule, "/message"));
            out.extend(if_filled("Message Expression", rule, "/messageExpression"));
            out.extend(if_filled("Reason", rule, "/reason"));
        }
    }
    out.extend(expressions("Audit Annotations", spec.list("/auditAnnotations"), "/key", "/valueExpression"));
    out.extend(matched_resources("Match Constraints", spec.at("/matchConstraints")));
    out
}

pub fn admission_binding(b: &Value) -> Vec<Detail> {
    let spec = b.at("/spec");
    let mut out = vec![field("API version", b, "/apiVersion"), field("Policy Name", spec, "/policyName")];
    if b.str("/kind") == "ValidatingAdmissionPolicyBinding" {
        out.push(field("Validation Actions", spec, "/validationActions"));
    }
    let param = spec.at("/paramRef");
    if !param.is_null() {
        out.push(Detail::Title("Param Ref".into()));
        out.extend(if_filled("Name", param, "/name"));
        out.extend(if_filled("Namespace", param, "/namespace"));
        out.extend(if_filled("Parameter Not Found Action", param, "/parameterNotFoundAction"));
    }
    out.extend(matched_resources("Match Resources", spec.at("/matchResources")));
    out
}
