use serde_json::Value;

use super::{
    all, badge_list, conditions, duration, field, filled, from_cell, if_filled, if_present, linked, lines, named, namespace, pair, placement, pod_columns,
    query, selector_badges, tip,
};
use crate::details::{metrics, Detail, Part, Port, Related, Source, badges, item, link, plain};
use crate::format;
use crate::json::{Json, printer_column, text};
use crate::kinds::cells;
use crate::model::{ObjectRef, Tone};

const TEMPLATE: &str = "/spec/template/spec";

fn node_selector(object: &Value) -> Option<Detail> {
    let labels = object.at(TEMPLATE).labels("/nodeSelector");
    (!labels.is_empty()).then(|| item("Node Selector", badges(labels)))
}

fn images(object: &Value, paths: &[&str]) -> Option<Detail> {
    let images: Vec<_> = paths.iter().flat_map(|p| object.at(TEMPLATE).list(p)).map(|c| plain(c.str("/image"))).collect();
    (!images.is_empty()).then(|| item("Images", lines(images)))
}

/// The pods that a workload owns directly.
fn own_pods(object: &Value) -> Detail {
    Detail::Related(Related {
        title: "Pods".into(),
        kind: "Pod",
        namespace: namespace(object),
        labels: query(object.at("/spec/selector")),
        owner: Some(object.str("/metadata/uid").into()),
        columns: pod_columns(true),
        ..Related::default()
    })
}

fn terminating(object: &Value) -> String {
    match object.int("/status/terminatingReplicas") {
        n if n > 0 => format!(", {n} terminating"),
        _ => String::new(),
    }
}

pub fn deployment(d: &Value) -> Vec<Detail> {
    let status = |key: &str| d.at("/status").int(key);
    let replicas = format!(
        "{} desired, {} updated, {} total, {} available, {} unavailable{}",
        d.int("/spec/replicas"),
        status("/updatedReplicas"),
        status("/replicas"),
        status("/availableReplicas"),
        status("/unavailableReplicas"),
        terminating(d),
    );
    let mut out = vec![item("Replicas", plain(replicas))];
    out.extend(selector_badges(d.at("/spec/selector")));
    out.extend(node_selector(d));
    out.push(field("Strategy Type", d, "/spec/strategy/type"));
    out.extend(conditions(d, &[]));
    out.extend(placement(d.at(TEMPLATE)));
    let labels = query(d.at("/spec/selector"));
    // An empty selector would list all the pods of the namespace.
    if !labels.is_empty() {
        out.push(Detail::Related(Related {
            title: "Deploy Revisions".into(),
            group: "apps",
            kind: "ReplicaSet",
            namespace: namespace(d),
            labels: labels.clone(),
            owner: Some(d.str("/metadata/uid").into()),
            columns: &["name", "namespace", "desired", "current", "ready", "age"],
            ..Related::default()
        }));
        out.push(Detail::Related(Related {
            title: "Pods".into(),
            kind: "Pod",
            namespace: namespace(d),
            labels,
            columns: pod_columns(true),
            ..Related::default()
        }));
    }
    out
}

pub fn daemon_set(d: &Value) -> Vec<Detail> {
    let mut out = Vec::new();
    out.extend(selector_badges(d.at("/spec/selector")));
    out.extend(node_selector(d));
    out.extend(images(d, &["/containers", "/initContainers"]));
    out.push(field("Strategy Type", d, "/spec/updateStrategy/type"));
    out.extend(placement(d.at(TEMPLATE)));
    out.push(own_pods(d));
    out
}

pub fn stateful_set(s: &Value) -> Vec<Detail> {
    let mut out = Vec::new();
    out.extend(selector_badges(s.at("/spec/selector")));
    out.extend(node_selector(s));
    out.extend(images(s, &["/containers"]));
    if s.has("/spec/ordinals") {
        out.push(item("Start Ordinal", plain(s.int("/spec/ordinals/start").to_string())));
    }
    if !s.list("/spec/volumeClaimTemplates").is_empty() {
        let policy = |key| s.at("/spec/persistentVolumeClaimRetentionPolicy").at(key).as_str().unwrap_or("Retain");
        let policy = format!("{} when deleted, {} when scaled", policy("/whenDeleted"), policy("/whenScaled"));
        out.push(item("PVC Retention Policy", plain(policy)));
    }
    out.extend(placement(s.at(TEMPLATE)));
    out.push(own_pods(s));
    out
}

pub fn replica_set(r: &Value) -> Vec<Detail> {
    let mut out = Vec::new();
    out.extend(selector_badges(r.at("/spec/selector")));
    out.extend(node_selector(r));
    out.extend(images(r, &["/containers"]));
    let replicas = format!("{} current / {} desired{}", r.int("/status/availableReplicas"), r.int("/status/replicas"), terminating(r));
    out.push(item("Replicas", plain(replicas)));
    out.extend(placement(r.at(TEMPLATE)));
    out.push(own_pods(r));
    out
}

pub fn replication_controller(r: &Value) -> Vec<Detail> {
    vec![
        Detail::Title("Spec".into()),
        item("Replicas", plain(r.int("/spec/replicas").to_string())),
        item("Selectors", badges(r.labels("/spec/selector"))),
        Detail::Title("Status".into()),
        field("Replicas", r, "/status/replicas"),
        field("Available Replicas", r, "/status/availableReplicas"),
        field("Labeled Replicas", r, "/status/fullyLabeledReplicas"),
        field("Controller Generation", r, "/status/observedGeneration"),
        item("Minimum Pod Readiness", plain(format!("{} seconds", r.int("/spec/minReadySeconds")))),
    ]
}

fn backoff_limit(spec: &Value) -> Option<Detail> {
    // The API server sets the largest int32 when `backoffLimitPerIndex` is set.
    let limit = spec.at("/backoffLimit");
    let limit = if limit.as_i64() == Some(i64::from(i32::MAX)) { "unlimited".into() } else { text(limit) };
    spec.has("/backoffLimit").then(|| item("Backoff Limit", plain(limit)))
}

fn seconds_if_present(name: &'static str, object: &Value, path: &str) -> Option<Detail> {
    object.has(path).then(|| item(name, plain(duration(object.int(path)))))
}

fn seconds_if_filled(name: &'static str, object: &Value, path: &str) -> Option<Detail> {
    filled(object.at(path)).then(|| item(name, plain(duration(object.int(path)))))
}

fn failure_rule(rule: &Value) -> Vec<Part> {
    let mut requirements = Vec::new();
    if rule.has("/onExitCodes") {
        let codes = rule.at("/onExitCodes");
        let operator = if codes.str("/operator") == "NotIn" { "not in" } else { "in" };
        let container = match codes.str("/containerName") {
            "" => String::new(),
            name => format!(" of container {name}"),
        };
        requirements.push(format!("exit code{container} {operator} {}", text(codes.at("/values"))));
    }
    let on: Vec<_> = rule.list("/onPodConditions").iter().map(|c| format!("{}={}", c.str("/type"), c.str("/status"))).collect();
    if !on.is_empty() {
        requirements.push(format!("pod condition {}", on.join(" or ")));
    }
    vec![Part::Badge(rule.str("/action").into(), Tone::Plain, String::new()), Part::Text(requirements.join(", "))]
}

fn success_rule(rule: &Value) -> Vec<Part> {
    let known = [("succeeded indexes", "/succeededIndexes"), ("succeeded count", "/succeededCount")];
    let requirements: Vec<_> = known.iter().filter(|(_, p)| rule.has(p)).map(|(name, p)| format!("{name} {}", text(rule.at(p)))).collect();
    plain(requirements.join(", "))
}

pub fn job(j: &Value) -> Vec<Detail> {
    let (spec, status) = (j.at("/spec"), j.at("/status"));
    let mut out = Vec::new();
    out.extend(selector_badges(spec.at("/selector")));
    out.extend(node_selector(j));
    out.push(item(
        "Status",
        from_cell(cells::job_status(j)).into_iter().map(|p| if let Part::Status(t, tone) = p { Part::Badge(t.clone(), tone, t) } else { p }).collect(),
    ));
    out.push(field("Parallelism", spec, "/parallelism"));
    out.push(item("Completions", plain(spec.int("/completions").to_string())));
    out.extend(if_filled("Completion Mode", spec, "/completionMode"));
    out.push(item("Resumed", vec![Part::Bool(!spec.flag("/suspend"))]));
    out.extend(backoff_limit(spec));
    out.extend(if_present("Backoff Limit Per Index", spec, "/backoffLimitPerIndex"));
    out.extend(if_present("Max Failed Indexes", spec, "/maxFailedIndexes"));
    for (name, path, describe) in [
        ("Pod Failure Policy", "/podFailurePolicy/rules", failure_rule as fn(&Value) -> Vec<Part>),
        ("Success Policy", "/successPolicy/rules", success_rule),
    ] {
        let rules = spec.list(path);
        if !rules.is_empty() {
            out.push(item(name, lines(rules.iter().map(describe))));
        }
    }
    out.extend(if_filled("Pod Replacement Policy", spec, "/podReplacementPolicy"));
    out.extend(if_filled("Managed By", spec, "/managedBy"));
    out.extend(seconds_if_present("TTL Seconds After Finished", spec, "/ttlSecondsAfterFinished"));
    let (started, completed) = (status.time("/startTime"), status.time("/completionTime"));
    out.extend(started.map(|t| item("Start Time", vec![Part::Time(t)])));
    out.extend(completed.map(|t| item("Completed At", vec![Part::Time(t)])));
    if let (Some(from), Some(to)) = (started, completed) {
        out.push(item("Duration", plain(format::age(to.saturating_sub(from)))));
    }
    out.extend(seconds_if_filled("Active Deadline Seconds", spec, "/activeDeadlineSeconds"));
    let ready = if status.has("/ready") { format!(" ({} Ready)", status.int("/ready")) } else { String::new() };
    let mut pods = format!("{} Active{ready} / {} Succeeded / {} Failed", status.int("/active"), status.int("/succeeded"), status.int("/failed"));
    if status.has("/terminating") {
        pods.push_str(&format!(" / {} Terminating", status.int("/terminating")));
    }
    out.push(item("Pods Statuses", plain(pods)));
    out.extend(if_filled("Completed Indexes", status, "/completedIndexes"));
    out.extend(if_filled("Failed Indexes", status, "/failedIndexes"));
    out.extend(placement(j.at(TEMPLATE)));
    out.extend(conditions(j, &[]));
    out.push(own_pods(j));
    out
}

pub fn cron_job(c: &Value) -> Vec<Detail> {
    let spec = c.at("/spec");
    let schedule = spec.str("/schedule").split_whitespace().collect::<Vec<_>>().join(" ");
    let never = if cells::never_runs(&schedule) { ", never ran" } else { "" };
    let mut out = vec![item("Schedule", plain(format!("{schedule} ({}{never})", crate::cron::describe(&schedule)))), field("Timezone", spec, "/timeZone")];
    out.extend(seconds_if_filled("Starting Deadline Seconds", spec, "/startingDeadlineSeconds"));
    out.extend(if_filled("Concurrency Policy", spec, "/concurrencyPolicy"));
    out.push(item("Resumed", vec![Part::Bool(!spec.flag("/suspend"))]));
    out.extend(if_filled("Successful Jobs History Limit", spec, "/successfulJobsHistoryLimit"));
    out.extend(if_filled("Failed Jobs History Limit", spec, "/failedJobsHistoryLimit"));
    out.extend(c.time("/status/lastScheduleTime").map(|t| item("Last Schedule", vec![Part::Time(t)])));
    out.extend(c.time("/status/lastSuccessfulTime").map(|t| item("Last Successful Run", vec![Part::Time(t)])));
    out.push(item("Active", plain(c.list("/status/active").len().to_string())));
    if spec.has("/jobTemplate") {
        let job = spec.at("/jobTemplate/spec");
        out.push(Detail::Title("Template".into()));
        out.extend(if_present("Parallelism", job, "/parallelism"));
        out.extend(if_present("Completions", job, "/completions"));
        out.extend(if_filled("Completion Mode", job, "/completionMode"));
        out.push(item("Resumed", vec![Part::Bool(!job.flag("/suspend"))]));
        out.extend(backoff_limit(job));
        out.extend(seconds_if_present("TTL Seconds After Finished", job, "/ttlSecondsAfterFinished"));
        out.extend(seconds_if_filled("Active Deadline Seconds", job, "/activeDeadlineSeconds"));
    }
    out.push(Detail::Related(Related {
        title: "Jobs".into(),
        group: "batch",
        kind: "Job",
        namespace: namespace(c),
        owner: Some(c.str("/metadata/uid").into()),
        columns: &["name", "status", "duration", "age"],
        ..Related::default()
    }));
    out
}

pub fn pod(pod: &Value) -> Vec<Detail> {
    let (spec, status) = (pod.at("/spec"), pod.at("/status"));
    let own = pod.str("/metadata/namespace");
    let mut out = vec![item("Status", from_cell(cells::status(cells::pod_status(pod), cells::POD_STATUS)))];
    if spec.str("/schedulerName") != "default-scheduler" {
        out.extend(if_filled("Scheduler", spec, "/schedulerName"));
    }
    out.extend(badge_list("Scheduling Gates", all(spec, "/schedulingGates", "/name")));
    let to = |name: &'static str, version: &str, kind: &str, path: &str| {
        filled(spec.at(path)).then(|| item(name, linked(version, kind, Some(own), spec.str(path))))
    };
    out.extend(to("Node", "v1", "Node", "/nodeName"));
    for (name, many, one) in [("Host IPs", "/hostIPs", "/hostIP"), ("Pod IPs", "/podIPs", "/podIP")] {
        let mut ips = all(status, many, "/ip");
        if ips.is_empty() && filled(status.at(one)) {
            ips.push(status.str(one).into());
        }
        out.extend(badge_list(name, ips));
    }
    out.extend(to("Service Account", "v1", "ServiceAccount", "/serviceAccountName"));
    out.extend(to("Priority Class", "scheduling.k8s.io/v1", "PriorityClass", "/priorityClassName"));
    out.push(field("QoS Class", status, "/qosClass"));
    out.extend(to("Runtime Class", "node.k8s.io/v1", "RuntimeClass", "/runtimeClassName"));
    out.push(item("Termination Grace Period", plain(duration(spec.at("/terminationGracePeriodSeconds").as_i64().unwrap_or(30)))));
    out.extend(badge_list("Node Selector", spec.pairs("/nodeSelector").map(pair).collect()));
    out.extend(placement(spec));
    // Without resources in the spec of the pod, the status holds the sum of its containers.
    let applied = if spec.has("/resources") { status } else { &Value::Null };
    out.extend(resources(spec.at("/resources"), applied, spec.at("/overhead")));
    let resize: Vec<_> = status
        .list("/conditions")
        .iter()
        .filter(|c| matches!(c.str("/type"), "PodResizePending" | "PodResizeInProgress") && c.str("/status") == "True")
        .map(|c| {
            let mut line = String::from(if c.str("/type") == "PodResizePending" { "Pending" } else { "In Progress" });
            if filled(c.at("/reason")) {
                line.push_str(&format!(" ({})", c.str("/reason")));
            }
            if filled(c.at("/message")) {
                line.push_str(&format!(": {}", c.str("/message")));
            }
            plain(line)
        })
        .collect();
    if !resize.is_empty() {
        out.push(item("Resize", lines(resize)));
    }
    let secrets: Vec<_> = all(spec, "/volumes", "/secret/secretName").iter().map(|name| vec![link("v1", "Secret", Some(own), name)]).collect();
    if !secrets.is_empty() {
        out.push(item("Secrets", lines(secrets)));
    }
    out.extend(conditions(pod, &[]));

    let default = pod.at("/metadata/annotations").get("kubectl.kubernetes.io/default-container").and_then(Value::as_str);
    let names = || cells::CONTAINERS.iter().flat_map(|(path, _)| pod.list(path)).map(|c| c.str("/name"));
    let default = names().find(|n| Some(*n) == default).or_else(|| names().next());
    for (group, title) in [(1, "Init Containers"), (0, "Containers"), (2, "Ephemeral Containers")] {
        let Some((path, statuses)) = cells::CONTAINERS.get(group) else { continue };
        let containers = pod.list(path);
        if containers.is_empty() && group != 0 {
            continue;
        }
        out.push(Detail::Title(title.into()));
        if group == 2 {
            out.push(item("", plain("Stopped ephemeral containers remain listed until the pod is deleted.")));
        }
        for container in containers {
            let name = container.str("/name");
            let status = pod.list(statuses).iter().find(|s| s.str("/name") == name).unwrap_or(&Value::Null);
            out.extend(self::container(pod, container, status, group, default == Some(name)));
        }
    }
    out.extend(super::volumes::of(pod));
    out
}

fn container(pod: &Value, container: &Value, status: &Value, group: usize, default: bool) -> Vec<Detail> {
    let brick = cells::brick(container, status, group);
    let tone = brick.tone;
    let name = container.str("/name");
    let mut out = vec![Detail::Subtitle(format!("{name}{}", if default { " (default)" } else { "" }), Some(brick))];
    if group == 0 {
        out.push(metrics::of_container(pod, name));
    }
    out.extend(if_filled("Target Container", container, "/targetContainerName"));
    if !status.is_null() {
        out.push(item("Status", vec![Part::Status(container_state(container, status, group), tone)]));
    }
    let last = cells::state_name(status.at("/lastState"));
    if !last.is_empty() {
        let ended = status.at("/lastState/terminated");
        let mut parts = Vec::new();
        if !ended.is_null() {
            parts.push(plain(last));
            parts.push(plain(format!("Reason: {} - exit code: {}", ended.str("/reason"), ended.int("/exitCode"))));
            for (name, path) in [("Started: ", "/startedAt"), ("Finished: ", "/finishedAt")] {
                parts.extend(ended.time(path).map(|t| vec![Part::Text(name.into()), Part::Time(t)]));
            }
        }
        out.push(item("Last Status", lines(parts)));
    }
    let image = container.str("/image");
    out.push(item("Image", if image.is_empty() { Vec::new() } else { vec![tip(image, status.str("/imageID"))] }));
    if container.str("/imagePullPolicy") != "IfNotPresent" {
        out.extend(if_filled("ImagePullPolicy", container, "/imagePullPolicy"));
    }
    if group == 0 {
        out.extend(if_filled("Restart Policy", container, "/restartPolicy"));
    }
    let ports = container.list("/ports");
    if !ports.is_empty() {
        out.push(item("Ports", lines(ports.iter().map(|p| vec![container_port(pod, p)]))));
    }
    out.push(item("Environment", environment(pod, container)));
    let mounts = container.list("/volumeMounts").iter().map(|m| {
        plain(format!("{} from {} ({})", m.str("/mountPath"), m.str("/name"), if m.flag("/readOnly") { "ro" } else { "rw" }))
    });
    if mounts.len() > 0 {
        out.push(item("Mounts", lines(mounts)));
    }
    for (name, path) in [("Liveness", "/livenessProbe"), ("Readiness", "/readinessProbe"), ("Startup", "/startupProbe")] {
        out.extend(badge_list(name, probe(container, container.at(path))));
    }
    for (name, path) in [("Post Start", "/lifecycle/postStart"), ("Pre Stop", "/lifecycle/preStop")] {
        out.extend(badge_list(name, handler(container, container.at(path))));
    }
    let (wanted, effective) = (container.str("/lifecycle/stopSignal"), status.str("/stopSignal"));
    let signal = match (wanted, effective) {
        ("", signal) | (signal, "") => signal.to_owned(),
        (wanted, effective) if wanted != effective => format!("{wanted} (effective: {effective})"),
        (signal, _) => signal.to_owned(),
    };
    // Every container without a setting gets SIGTERM, so it says nothing.
    if !signal.is_empty() && signal != "SIGTERM" {
        out.push(item("Stop Signal", plain(signal)));
    }
    for (name, path) in [("Command", "/command"), ("Arguments", "/args")] {
        if container.has(path) {
            out.push(item(name, plain(container.texts(path).join(" "))));
        }
    }
    out.extend(resources(container.at("/resources"), status, &Value::Null));
    let policies = container.list("/resizePolicy").iter().map(|p| format!("{}={}", p.str("/resourceName"), p.str("/restartPolicy"))).collect();
    out.extend(badge_list("Resize Policy", policies));
    out
}

fn container_state(container: &Value, status: &Value, group: usize) -> String {
    let mut state = cells::state_name(status.at("/state")).to_owned();
    state.push_str(match group {
        1 if container.str("/restartPolicy") == "Always" => ", sidecar",
        1 => ", init",
        2 => ", ephemeral",
        _ => "",
    });
    if status.int("/restartCount") > 0 {
        state.push_str(", restarted");
    }
    if status.flag("/ready") {
        state.push_str(", ready");
    }
    let ended = status.at("/state/terminated");
    if !ended.is_null() {
        state.push_str(&format!(" - {} (exit code: {})", ended.str("/reason"), ended.int("/exitCode")));
    }
    state
}

/// A port with a button to forward it, or only its text when it cannot be forwarded.
pub fn port(owner: &Value, kind: &str, port: &Value, protocol: &str, label: String) -> Part {
    match u16::try_from(port.as_i64().unwrap_or_default()) {
        Ok(port) if port > 0 && protocol == "TCP" => Part::Port(Port {
            target: ObjectRef {
                api_version: "v1".into(),
                kind: kind.into(),
                namespace: namespace(owner).map(Into::into),
                name: owner.str("/metadata/name").into(),
            },
            port,
            protocol: protocol.into(),
            label,
        }),
        _ => Part::Text(label),
    }
}

fn container_port(pod: &Value, p: &Value) -> Part {
    let protocol = p.at("/protocol").as_str().unwrap_or("TCP");
    let host = match p.int("/hostPort") {
        0 => String::new(),
        host => format!("{}:{host} → ", p.at("/hostIP").as_str().unwrap_or("0.0.0.0")),
    };
    let label = format!("{}{host}{}/{protocol}", named(p), text(p.at("/containerPort")));
    port(pod, "Pod", p.at("/containerPort"), protocol, label)
}

fn probe(container: &Value, probe: &Value) -> Vec<String> {
    if probe.is_null() {
        return Vec::new();
    }
    let mut out = handler(container, probe);
    out.extend([
        format!("delay={}s", probe.int("/initialDelaySeconds")),
        format!("timeout={}s", probe.int("/timeoutSeconds")),
        format!("period={}s", probe.int("/periodSeconds")),
        format!("#success={}", probe.int("/successThreshold")),
        format!("#failure={}", probe.int("/failureThreshold")),
    ]);
    out
}

/// What a probe or a lifecycle hook does.
fn handler(container: &Value, handler: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let http = handler.at("/httpGet");
    if !http.is_null() {
        let port = http.at("/port");
        let by_name = container.list("/ports").iter().find(|p| port.is_string() && p.at("/name") == port).map(|p| p.at("/containerPort"));
        let scheme = http.at("/scheme").as_str().unwrap_or("HTTP").to_lowercase();
        out.push("http-get".into());
        out.push(format!("{scheme}://{}:{}{}", http.str("/host"), text(by_name.unwrap_or(port)), http.str("/path")));
    }
    if handler.has("/exec/command") {
        out.push(format!("exec [{}]", handler.texts("/exec/command").join(" ")));
    }
    if filled(handler.at("/tcpSocket/port")) {
        out.push(format!("tcp-socket :{}", text(handler.at("/tcpSocket/port"))));
    }
    let grpc = handler.at("/grpc");
    if !grpc.is_null() {
        out.push(format!("grpc :{}", text(grpc.at("/port"))));
        out.extend(["service", "mode"].iter().filter(|k| filled(grpc.at(&format!("/{k}")))).map(|k| format!("{k}={}", grpc.str(&format!("/{k}")))));
    }
    if handler.has("/sleep") {
        out.push(format!("sleep {}s", handler.int("/sleep/seconds")));
    }
    out
}

fn environment(pod: &Value, container: &Value) -> Vec<Part> {
    let own = Some(pod.str("/metadata/namespace"));
    let mut variables: Vec<_> = container.list("/env").iter().collect();
    variables.sort_by_key(|v| v.str("/name"));
    let variables = variables.into_iter().map(|v| {
        let from = v.at("/valueFrom");
        let (field, resource) = (from.at("/fieldRef"), from.at("/resourceFieldRef"));
        let (secret, config) = (from.at("/secretKeyRef"), from.at("/configMapKeyRef"));
        let value = if filled(v.at("/value")) {
            Part::Text(text(v.at("/value")))
        } else if !field.is_null() {
            let path = field.str("/fieldPath");
            let value = match path {
                "status.podIPs" => all(pod, "/status/podIPs", "/ip").join(","),
                "status.hostIPs" => all(pod, "/status/hostIPs", "/ip").join(","),
                path => printer_column(pod, path),
            };
            Part::Text(if value.is_empty() { format!("fieldRef({path})") } else { value })
        } else if !resource.is_null() {
            Part::Text(resource_value(pod, container, resource))
        } else if filled(secret.at("/name")) {
            reference("Secret", own, secret.str("/name"), Some(secret.str("/key")), "")
        } else if filled(config.at("/name")) {
            reference("ConfigMap", own, config.str("/name"), Some(config.str("/key")), "")
        } else {
            Part::Text(String::new())
        };
        vec![Part::Text(format!("{} : ", v.str("/name"))), value]
    });
    let sources = container.list("/envFrom").iter().filter_map(|from| {
        let (kind, name) = [("ConfigMap", "/configMapRef/name"), ("Secret", "/secretRef/name")].into_iter().find(|(_, path)| filled(from.at(path)))?;
        let name = from.str(name);
        Some(vec![reference(kind, own, name, None, from.str("/prefix"))])
    });
    lines(variables.chain(sources))
}

fn reference(kind: &str, namespace: Option<&str>, name: &str, key: Option<&str>, prefix: &str) -> Part {
    let label = match key {
        Some(key) if kind == "Secret" => format!("secret({name})[{key}]"),
        Some(key) => format!("configMapKeyRef({name})[{key}]"),
        None => format!("{prefix}* : {kind}({name})"),
    };
    match link("v1", kind, namespace, name) {
        Part::Link(_, object) => Part::Value(Source { object, key: key.map(Into::into), prefix: prefix.into(), label }),
        other => other,
    }
}

/// The value the kubelet gives to the variable: a resource of a container in units of the divisor, rounded up.
fn resource_value(pod: &Value, own: &Value, from: &Value) -> String {
    let (name, resource, divisor) = (from.str("/containerName"), from.str("/resource"), text(from.at("/divisor")));
    let container = if name.is_empty() {
        Some(own)
    } else {
        cells::CONTAINERS.iter().flat_map(|(path, _)| pod.list(path)).find(|c| c.str("/name") == name)
    };
    let amount = resource
        .split_once('.')
        .and_then(|(list, key)| container?.at("/resources").get(list)?.get(key))
        .and_then(|amount| format::quantity(&text(amount)))
        .filter(|amount| *amount != 0.);
    let unit = format::quantity(&divisor).filter(|d| *d > 0.);
    match amount {
        Some(amount) => {
            let value = amount / unit.unwrap_or(1.);
            // 250m / 1m is not exactly 250 in binary.
            let whole = if (value - value.round()).abs() < 1e-6 { value.round() } else { value.ceil() };
            format!("{whole:.0}")
        }
        None => {
            let of = if name.is_empty() { String::new() } else { format!("{name}: ") };
            let divisor = if unit.is_some_and(|d| d != 1.) { format!(" / {divisor}") } else { String::new() };
            format!("resourceFieldRef({of}{resource}{divisor})")
        }
    }
}

/// Requests and limits. What the node applied is shown only where it differs from the spec.
fn resources(spec: &Value, status: &Value, overhead: &Value) -> Vec<Detail> {
    let (requests, limits) = (spec.at("/requests"), spec.at("/limits"));
    let (applied, allocated) = (status.at("/resources"), status.at("/allocatedResources"));
    let row = |name, list: &Value, shown: bool| if shown { badge_list(name, list.labels("")) } else { None };
    let is_known = same_resources(&[requests, overhead], allocated) || applied.has("/requests") && same_resources(&[applied.at("/requests")], allocated);
    let show_allocated = !allocated.is_null() && !is_known;
    [
        row("Requests", requests, true),
        row("Allocated Requests", allocated, show_allocated),
        row("Applied Requests", applied.at("/requests"), !applied.is_null() && !same_resources(&[requests], applied.at("/requests"))),
        row("Limits", limits, true),
        row("Applied Limits", applied.at("/limits"), !applied.is_null() && !same_resources(&[limits], applied.at("/limits"))),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// `1` and `1000m` are the same amount.
fn same_resources(expected: &[&Value], actual: &Value) -> bool {
    // The error is the text of a quantity that is not a number.
    let sum = |lists: &[&Value], name: &str| {
        lists.iter().filter_map(|l| l.get(name)).map(text).try_fold(0., |sum, amount| format::quantity(&amount).map(|n| sum + n).ok_or(amount))
    };
    let mut names = expected.iter().copied().chain([actual]).flat_map(|l| l.pairs("")).map(|(name, _)| name);
    names.all(|name| match (sum(expected, name), sum(&[actual], name)) {
        (Ok(a), Ok(b)) => (a - b).abs() <= 1e-9 * a.abs().max(b.abs()),
        (a, b) => a == b,
    })
}
