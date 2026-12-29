use serde_json::{Value, json};

use super::{Detail, Part, of};
use crate::kinds::{KINDS, find};
use crate::model::Tone;

/// The parts of the first item with this name, as text.
fn shown(details: &[Detail], name: &str) -> String {
    let parts = details.iter().find_map(|d| matches!(d, Detail::Item(n, _) if n == name).then(|| if let Detail::Item(_, parts) = d { print(parts) } else { String::new() }));
    parts.unwrap_or_else(|| "<none>".into())
}

fn print(parts: &[Part]) -> String {
    parts
        .iter()
        .map(|part| match part {
            Part::Text(t) | Part::Url(t) => t.clone(),
            Part::Status(t, tone) => format!("{t}<{tone:?}>"),
            Part::Badge(t, ..) | Part::Annotation(t) => format!("[{t}]"),
            Part::Link(t, to) => format!("{t}->{}/{}/{}", to.kind, to.namespace.as_deref().unwrap_or(""), to.name),
            Part::Time(t) => format!("@{t}"),
            Part::Bool(b) => b.to_string(),
            Part::Port(p) => format!("<{}:{}>", p.port, p.label),
            Part::Expiry(t) => format!("until @{t}"),
            Part::Value(s) => format!("{}->{}/{}/{}", s.label, s.object.kind, s.object.namespace.as_deref().unwrap_or(""), s.object.name),
            Part::LineBreak => "|".into(),
        })
        .collect()
}

fn related(details: &[Detail]) -> Vec<&super::Related> {
    details.iter().filter_map(|d| if let Detail::Related(r) = d { Some(r) } else { None }).collect()
}

fn tables(details: &[Detail]) -> Vec<Vec<Vec<String>>> {
    let row = |r: &[Vec<Part>]| r.iter().map(|c| print(c)).collect();
    let table = |d: &Detail| match d {
        Detail::Table { rows, .. } => Some(rows.iter().map(|r| row(r)).collect()),
        Detail::Subjects(rows) => Some(rows.iter().map(|r| row(r)).collect()),
        _ => None,
    };
    details.iter().filter_map(table).collect()
}

fn pod() -> Value {
    json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": "web-0", "namespace": "shop", "uid": "u1", "creationTimestamp": "2026-01-01T00:00:00Z", "labels": {"app.io/name": "web"},
            "annotations": {"kubectl.kubernetes.io/last-applied-configuration": "{\"kind\":\"Pod\"}", "a": "b"},
            "ownerReferences": [{"apiVersion": "v1", "kind": "Node", "name": "n1"}],
            "managedFields": [{"manager": "kubelet", "operation": "Update", "subresource": "status", "apiVersion": "v1", "time": "2026-01-01T00:00:00Z", "fieldsV1": {"f:status": {}}},
                {"manager": "kubelet", "operation": "Update", "apiVersion": "v1"}, {"manager": "", "operation": "Update"}]},
        "spec": {
            "nodeName": "n1", "serviceAccountName": "default", "nodeSelector": {"disk": "ssd"},
            "tolerations": [{"key": "a", "operator": "Exists", "effect": "NoExecute", "tolerationSeconds": 300}],
            "affinity": {"nodeAffinity": {}},
            "topologySpreadConstraints": [{"topologyKey": "zone", "maxSkew": 1, "whenUnsatisfiable": "DoNotSchedule", "labelSelector": {}}],
            "initContainers": [{"name": "proxy", "image": "proxy:1", "restartPolicy": "Always"}],
            "containers": [{
                "name": "web", "image": "web:1", "imagePullPolicy": "Always", "command": ["sh", "-c"], "args": ["run"],
                "ports": [{"name": "http", "containerPort": 8080}, {"containerPort": 53, "protocol": "UDP"}, {"containerPort": 99999}],
                "env": [
                    {"name": "Z", "value": "last"},
                    {"name": "A_IP", "valueFrom": {"fieldRef": {"fieldPath": "status.podIPs"}}},
                    {"name": "B_LABEL", "valueFrom": {"fieldRef": {"fieldPath": "metadata.labels['app.io/name']"}}},
                    {"name": "C_CPU", "valueFrom": {"resourceFieldRef": {"resource": "limits.cpu", "divisor": "1m"}}},
                    {"name": "D_MEM", "valueFrom": {"resourceFieldRef": {"resource": "limits.memory", "divisor": "1Mi"}}},
                    {"name": "E_SECRET", "valueFrom": {"secretKeyRef": {"name": "db", "key": "password"}}},
                    {"name": "F_CONFIG", "valueFrom": {"configMapKeyRef": {"name": "cm", "key": "k"}}}],
                "envFrom": [{"prefix": "P_", "secretRef": {"name": "all"}}],
                "volumeMounts": [{"name": "data", "mountPath": "/data", "readOnly": true}],
                "livenessProbe": {"httpGet": {"path": "/live", "port": "http"}, "periodSeconds": 10},
                "readinessProbe": {"grpc": {"port": 9000, "service": "s"}},
                "lifecycle": {"preStop": {"sleep": {"seconds": 5}}, "stopSignal": "SIGQUIT"},
                "resources": {"requests": {"cpu": "1", "nvidia.com/gpu": "1"}, "limits": {"cpu": "250m", "memory": "64Mi"}}}],
            "ephemeralContainers": [{"name": "debug", "image": "busybox", "targetContainerName": "web"}],
            "volumes": [
                {"name": "data", "persistentVolumeClaim": {"claimName": "claim"}},
                {"name": "cert", "secret": {"secretName": "tls", "defaultMode": 256}},
                {"name": "tmp", "emptyDir": {}},
                {"name": "token", "projected": {"defaultMode": 420, "sources": [{"serviceAccountToken": {"path": "t"}}, {"configMap": {"name": "ca", "items": [{"key": "a", "path": "b", "mode": 420}]}}]}},
                {"name": "odd", "new": {}}]},
        "status": {
            "phase": "Running", "podIPs": [{"ip": "10.0.0.1"}, {"ip": "fd::1"}],
            "conditions": [
                {"type": "Ready", "status": "False", "lastTransitionTime": "2026-01-01T00:00:00Z", "reason": "NotYet"},
                {"type": "Initialized", "status": "True", "lastTransitionTime": "2026-01-02T00:00:00Z"},
                {"type": "PodScheduled", "status": "True", "lastTransitionTime": "2026-01-01T00:00:00Z"}],
            "containerStatuses": [{"name": "web", "ready": true, "restartCount": 2, "imageID": "web@sha256:1", "state": {"running": {}},
                "lastState": {"terminated": {"reason": "OOMKilled", "exitCode": 137, "startedAt": "2026-01-01T00:00:00Z"}},
                "allocatedResources": {"cpu": "1000m", "nvidia.com/gpu": "1"},
                "resources": {"requests": {"cpu": "1", "nvidia.com/gpu": "1"}, "limits": {"cpu": "500m", "memory": "64Mi"}}}],
            "ephemeralContainerStatuses": [{"name": "debug", "state": {"terminated": {"reason": "Done", "exitCode": 0}}}]},
    })
}

fn service() -> Value {
    json!({
        "apiVersion": "v1", "kind": "Service", "metadata": {"name": "web", "namespace": "shop", "uid": "u2"},
        "spec": {"type": "LoadBalancer", "selector": {"app": "web"}, "clusterIP": "10.1.1.1", "sessionAffinityConfig": {"clientIP": {"timeoutSeconds": 10800}},
            "ports": [{"name": "https", "port": 443, "targetPort": "tls", "nodePort": 30443}, {"port": 53, "protocol": "UDP"}]},
        "status": {"loadBalancer": {"ingress": [{"ip": "1.2.3.4", "ports": [{"port": 443, "error": "x"}]}], "conditions": [{"type": "Ok"}]}},
    })
}

fn deployment() -> Value {
    json!({
        "apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": "web", "namespace": "shop", "uid": "u3"},
        "spec": {"replicas": 3, "strategy": {"type": "RollingUpdate"},
            "selector": {"matchLabels": {"app": "web"}, "matchExpressions": [
                {"key": "tier", "operator": "In", "values": ["a", "b"]}, {"key": "old", "operator": "DoesNotExist"}, {"key": "x", "operator": "Exists"}]}},
        "status": {"updatedReplicas": 1, "replicas": 3, "availableReplicas": 2, "unavailableReplicas": 1, "terminatingReplicas": 1},
    })
}

fn cron_job() -> Value {
    json!({
        "apiVersion": "batch/v1", "kind": "CronJob", "metadata": {"name": "sync", "namespace": "shop", "uid": "u4"},
        "spec": {"schedule": "0  0 31 2 *", "suspend": true, "successfulJobsHistoryLimit": 0, "failedJobsHistoryLimit": 1, "startingDeadlineSeconds": 7260,
            "jobTemplate": {"spec": {"backoffLimit": 2147483647, "ttlSecondsAfterFinished": 0}}},
    })
}

fn role_binding() -> Value {
    json!({
        "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "RoleBinding", "metadata": {"name": "rb", "namespace": "shop"},
        "roleRef": {"apiGroup": "rbac.authorization.k8s.io", "kind": "ClusterRole", "name": "view"},
        "subjects": [{"kind": "ServiceAccount", "name": "bot", "namespace": "ci"}, {"kind": "User", "name": "ann"}],
    })
}

fn hpa() -> Value {
    json!({
        "apiVersion": "autoscaling/v2", "kind": "HorizontalPodAutoscaler", "metadata": {"name": "h", "namespace": "shop"},
        "spec": {"scaleTargetRef": {"apiVersion": "apps/v1", "kind": "Deployment", "name": "web"}, "minReplicas": 1, "maxReplicas": 5,
            "metrics": [
                {"type": "Resource", "resource": {"name": "cpu", "target": {"type": "Utilization", "averageUtilization": 80}}},
                {"type": "Object", "object": {"metric": {"name": "rps"}, "describedObject": {"apiVersion": "v1", "kind": "Service", "name": "web"}, "target": {"value": "10"}}}],
            "behavior": {"scaleDown": {"stabilizationWindowSeconds": 60, "policies": [{"type": "Pods", "value": 1, "periodSeconds": 15}]}}},
        "status": {"currentReplicas": 2, "currentMetrics": [{"type": "Resource", "resource": {"name": "cpu", "current": {"averageUtilization": 40}}}]},
    })
}

fn network_policy() -> Value {
    json!({
        "apiVersion": "networking.k8s.io/v1", "kind": "NetworkPolicy", "metadata": {"name": "np", "namespace": "shop"},
        "spec": {"podSelector": {}, "ingress": [{
            "ports": [{"port": 80, "endPort": 90}, {"protocol": "UDP"}],
            "from": [
                {"ipBlock": {"cidr": "10.0.0.0/8", "except": ["10.1.0.0/16"]}},
                {"namespaceSelector": {}, "podSelector": {"matchLabels": {"app": "web"}, "matchExpressions": [{"key": "t", "operator": "In", "values": ["a", "b"]}]}}]}]},
    })
}

/// Panels that no other test looks at. They take part in the hostile test only.
fn others() -> Vec<Value> {
    vec![
        json!({"apiVersion": "v1", "kind": "Node", "spec": {"taints": [{"key": "a", "value": "b", "effect": "NoSchedule"}]}, "status": {
            "addresses": [{"type": "InternalIP", "address": "1"}], "capacity": {"memory": "1Ki", "cpu": "2"}, "nodeInfo": {"osImage": "x"},
            "images": [{"names": ["a@sha256:1", "a:1"], "sizeBytes": 5}]}}),
        json!({"apiVersion": "v1", "kind": "Event", "type": "Warning", "involvedObject": {"kind": "Pod", "name": "p"}, "source": {"component": "c"}}),
        json!({"apiVersion": "v1", "kind": "ResourceQuota", "status": {"hard": {"pods": "0", "limits.cpu": "2"}, "used": {"limits.cpu": "500m"}},
            "spec": {"scopeSelector": {"matchExpressions": [{"operator": "In", "scopeName": "s", "values": ["v"]}]}}}),
        json!({"apiVersion": "v1", "kind": "LimitRange", "spec": {"limits": [{"type": "Container", "max": {"cpu": "1"}}]}}),
        json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim", "spec": {"selector": {"matchExpressions": [{"key": "a", "operator": "Exists"}]}},
            "status": {"allocatedResourceStatuses": {"storage": "NodeResizeInfeasible"}, "conditions": [{"type": "Unused", "status": "False"}]}}),
        json!({"apiVersion": "v1", "kind": "PersistentVolume", "spec": {"nfs": {"server": "s"}, "flexVolume": {"options": {"fsType": "x"}}, "claimRef": {"name": "c"}}}),
        json!({"apiVersion": "storage.k8s.io/v1", "kind": "VolumeAttachment", "spec": {"source": {"inlineVolumeSpec": {"capacity": {"storage": "1"}, "csi": {"driver": "d"}}}},
            "status": {"attachmentMetadata": {"a": "b"}, "attachError": {"message": "m", "errorCode": 5}}}),
        json!({"apiVersion": "batch/v1", "kind": "Job", "spec": {"podFailurePolicy": {"rules": [{"action": "Ignore", "onExitCodes": {"values": [1]}, "onPodConditions": [{"type": "a"}]}]},
            "successPolicy": {"rules": [{"succeededCount": 1}]}}, "status": {"startTime": "2026-01-01T00:00:00Z", "completionTime": "2026-01-01T00:01:00Z"}}),
        json!({"apiVersion": "networking.k8s.io/v1", "kind": "Ingress", "spec": {"tls": [{"secretName": "s"}], "defaultBackend": {"service": {"name": "d", "port": {"number": 1}}},
            "rules": [{"host": "a.b", "http": {"paths": [{"path": "/x", "backend": {"service": {"name": "s", "port": {"number": 80}}}}]}}]}}),
        json!({"apiVersion": "discovery.k8s.io/v1", "kind": "EndpointSlice", "endpoints": [{"addresses": ["1"], "conditions": {"ready": true}, "targetRef": {"kind": "Pod", "name": "p"}}], "ports": [{"port": 1}]}),
        json!({"apiVersion": "v1", "kind": "Endpoints", "subsets": [{"addresses": [{"ip": "1"}], "ports": [{"port": 1}]}]}),
        json!({"apiVersion": "autoscaling.k8s.io/v1", "kind": "VerticalPodAutoscaler", "spec": {"resourcePolicy": {"containerPolicies": [{"minAllowed": {"cpu": "1"}}]}},
            "status": {"recommendation": {"containerRecommendations": [{"target": {"cpu": "1"}}]}}}),
        json!({"apiVersion": "admissionregistration.k8s.io/v1", "kind": "MutatingWebhookConfiguration", "webhooks": [{"rules": [{"apiGroups": [""]}], "clientConfig": {"service": {"name": "s"}}}]}),
        json!({"apiVersion": "admissionregistration.k8s.io/v1", "kind": "ValidatingAdmissionPolicy", "spec": {"variables": [{"name": "a", "expression": "b"}], "validations": [{"expression": "e"}],
            "matchConstraints": {"namespaceSelector": {}, "resourceRules": [{"apiGroups": ["apps"]}]}}}),
        json!({"apiVersion": "apiextensions.k8s.io/v1", "kind": "CustomResourceDefinition", "spec": {"group": "g", "names": {"plural": "things", "kind": "Thing"},
            "versions": [{"name": "v1", "served": true, "storage": true, "schema": {}, "additionalPrinterColumns": [{"name": "A", "jsonPath": ".a"}]}]}}),
        json!({"apiVersion": "policy/v1beta1", "kind": "PodSecurityPolicy", "spec": {"hostPorts": [{"min": 1, "max": 2}], "allowedHostPaths": [{}], "fsGroup": {"ranges": [{"min": 1}]}, "runtimeClass": {}, "seLinux": {"seLinuxOptions": {}}}}),
        json!({"apiVersion": "certificates.k8s.io/v1", "kind": "CertificateSigningRequest", "spec": {"expirationSeconds": 60, "groups": ["g"], "extra": {"k": ["v"]}}}),
    ]
}

/// All the paths of a value, except those that choose the panel.
fn paths(value: &Value, at: String, out: &mut Vec<String>) {
    let children: Vec<_> = match value {
        Value::Object(map) => map.iter().map(|(k, v)| (k.replace('~', "~0").replace('/', "~1"), v)).collect(),
        Value::Array(list) => list.iter().enumerate().map(|(i, v)| (i.to_string(), v)).collect(),
        _ => Vec::new(),
    };
    for (key, child) in children {
        paths(child, format!("{at}/{key}"), out);
    }
    if !matches!(at.as_str(), "/kind" | "/apiVersion") {
        out.push(at);
    }
}

/// The app looks these columns up by their ids.
fn check_columns(details: &[Detail]) {
    for r in related(details) {
        let kind = find(r.group, r.kind).unwrap_or_else(|| panic!("no kind {}/{}", r.group, r.kind));
        for column in r.columns.iter().chain(r.cell.iter().map(|(column, _)| column)) {
            assert!(kind.column(column).is_some(), "{} has no column {column}", r.kind);
        }
    }
}

#[test]
fn hostile_objects_do_not_panic() {
    let hostile = [json!(null), json!(true), json!(-1), json!(1.5e300), json!(i64::MIN), json!("x"), json!(""), json!([]), json!({}), json!([null, 1, "x", [], {}]), json!({"a/b": [{}], "": null})];
    for value in &hostile {
        of(value);
    }
    for kind in KINDS.iter() {
        for value in &hostile {
            let mut object = json!({"apiVersion": kind.api.api_version, "kind": kind.api.kind});
            check_columns(&of(&object));
            for key in ["metadata", "spec", "status", "data", "webhooks", "rules", "subjects", "roleRef", "endpoints", "ports", "subsets", "parameters", "scheduling", "overhead"] {
                object[key] = value.clone();
            }
            of(&object);
        }
    }
    let mut full = vec![pod(), service(), deployment(), cron_job(), role_binding(), hpa(), network_policy()];
    full.extend(others());
    full.extend(gateway_api());
    for object in &full {
        let kind = object["kind"].as_str().unwrap();
        assert!(of(object).len() > 1, "{kind} has no panel");
        check_columns(&of(object));
        let mut all = Vec::new();
        paths(object, String::new(), &mut all);
        for path in all {
            for value in &hostile {
                let mut broken = object.clone();
                *broken.pointer_mut(&path).unwrap() = value.clone();
                of(&broken);
            }
        }
    }
}

#[test]
fn the_keys_of_managed_fields_have_no_quotes() {
    let fields = json!({"f:spec": {"f:containers": {"k:{\"name\":\"web\"}": {".": {}, "f:image": {}}}, "f:finalizers": {"v:\"a: b\"": {}, "v:\"a #b\"": {}, "v:\"c\"": {}, "f:": {}}}});
    let text = super::plain_keys(&super::yaml(&fields));
    assert!(text.starts_with("f:spec:\n  f:containers:\n    k:{\"name\":\"web\"}:\n"), "{text}");
    // It is still YAML with the same keys.
    assert_eq!(serde_saphyr::from_str::<Value>(&text).unwrap(), fields, "{text}");
}

#[test]
fn pod_panel() {
    let details = of(&pod());
    let at = |name: &str| shown(&details, name);
    assert_eq!(at("Controlled By"), "Noden1->Node//n1");
    assert_eq!(at("Status"), "Running<Ok>");
    assert_eq!(at("Pod IPs"), "[10.0.0.1][fd::1]");
    assert_eq!(at("Service Account"), "default->ServiceAccount/shop/default");
    assert_eq!(at("Node Selector"), "[disk: ssd]");
    assert_eq!(at("Termination Grace Period"), "30s");
    assert_eq!(at("Conditions"), "[Initialized][Ready][PodScheduled]");
    let folds: Vec<_> = details.iter().filter_map(|d| if let Detail::Fold(name, _) = d { Some(name.as_str()) } else { None }).collect();
    assert_eq!(
        folds,
        ["Last Applied Configuration", "Tolerations (1)", "Affinities (1)", "Topology Spread Constraints (1)"]
    );
    let managed: Vec<_> = details.iter().filter_map(|d| if let Detail::ManagedFields(all) = d { Some(all) } else { None }).flatten().collect();
    assert_eq!(managed.iter().map(|m| (m.key.as_str(), m.label.as_str(), m.time)).collect::<Vec<_>>(), [
        ("kubelet: Update (status) v1", "kubelet: Update (status)", Some(1_767_225_600)),
        ("kubelet: Update v1", "kubelet: Update", None),
    ]);
    assert_eq!(managed[0].yaml.trim(), "f:status: {}");
    let Some(Detail::Item(_, conditions)) = details.iter().find(|d| matches!(d, Detail::Item(name, _) if name == "Conditions")) else { panic!() };
    assert!(matches!(&conditions[1], Part::Badge(_, Tone::Error, tip) if tip == "LastTransitionTime: 2026-01-01T00:00:00Z\nReason: NotYet\nStatus: False\nType: Ready"));

    let start = |name: &str| details.iter().position(|d| matches!(d, Detail::Subtitle(n, _) if n == name)).unwrap();
    let titles: Vec<_> = details.iter().filter_map(|d| if let Detail::Title(t) = d { Some(&**t) } else { None }).collect();
    assert_eq!(titles, ["Init Containers", "Containers", "Ephemeral Containers", "Volumes"]);
    let web = &details[start("web (default)")..start("debug")];
    let at = |name: &str| shown(web, name);
    assert_eq!(at("Status"), "running, restarted, ready<Ok>");
    assert_eq!(at("Last Status"), "terminated|Reason: OOMKilled - exit code: 137|Started: @1767225600");
    assert_eq!(at("ImagePullPolicy"), "Always");
    assert_eq!(at("Ports"), "<8080:http: 8080/TCP>|53/UDP|99999/TCP");
    assert_eq!(
        at("Environment"),
        "A_IP : 10.0.0.1,fd::1|B_LABEL : web|C_CPU : 250|D_MEM : 64|E_SECRET : secret(db)[password]->Secret/shop/db\
         |F_CONFIG : configMapKeyRef(cm)[k]->ConfigMap/shop/cm|Z : last|P_* : Secret(all)->Secret/shop/all"
    );
    assert_eq!(at("Mounts"), "/data from data (ro)");
    assert_eq!(at("Liveness"), "[http-get][http://:8080/live][delay=0s][timeout=0s][period=10s][#success=0][#failure=0]");
    assert_eq!(at("Readiness"), "[grpc :9000][service=s][delay=0s][timeout=0s][period=0s][#success=0][#failure=0]");
    assert_eq!((at("Pre Stop").as_str(), at("Stop Signal").as_str(), at("Command").as_str()), ("[sleep 5s]", "SIGQUIT", "sh -c"));
    assert_eq!(at("Requests"), "[cpu=1][nvidia.com/gpu=1]");
    assert_eq!((at("Allocated Requests").as_str(), at("Applied Requests").as_str()), ("<none>", "<none>"));
    assert_eq!(at("Applied Limits"), "[cpu=500m][memory=64Mi]");
    assert_eq!(shown(&details[start("debug")..], "Status"), "terminated, ephemeral - Done (exit code: 0)<Terminated>");
    assert_eq!(shown(&details[start("debug")..], "Target Container"), "web");

    assert_eq!(shown(&details[start("data")..], "Name"), "claim->PersistentVolumeClaim/shop/claim");
    assert_eq!(shown(&details[start("cert")..], "Default File Mode"), "0o400");
    assert_eq!(shown(&details[start("tmp")..], "Medium"), "<node's default medium>");
    assert_eq!(shown(&details[start("token")..], "Expiration"), "3600s");
    assert_eq!(shown(&details[start("token")..], "Items"), "a⇢b (0o644)");
    assert_eq!(shown(&details[start("odd")..], ""), "Error! Unknown pod volume kind");
}

#[test]
fn the_certificates_of_an_ingress_are_links() {
    let ingress = json!({"apiVersion": "networking.k8s.io/v1", "kind": "Ingress", "metadata": {"name": "a", "namespace": "n"}, "spec": {"tls": [{"secretName": "s"}, {"hosts": ["a.b"]}]}});
    assert_eq!(shown(&of(&ingress), "TLS"), "s->Secret/n/s|");
}

#[test]
fn the_certificates_of_the_gateway_api_are_links() {
    let of_kind = |kind: &str, spec: Value| of(&json!({"apiVersion": "gateway.networking.k8s.io/v1", "kind": kind, "metadata": {"name": "a", "namespace": "n"}, "spec": spec}));
    let certificates = |details: &[Detail]| -> Vec<String> {
        details.iter().find_map(|d| if let Detail::Table { rows, .. } = d { Some(rows.iter().map(|r| r[2..].iter().map(|c| print(c)).collect::<Vec<_>>().join(" ")).collect()) } else { None }).unwrap_or_default()
    };
    let listeners = json!([
        {"name": "a", "port": 443, "protocol": "HTTPS", "tls": {"mode": "Terminate", "certificateRefs": [{"name": "s"}, {"kind": "Secret", "group": "", "name": "t", "namespace": "m"}, {"group": "x.io", "kind": "Vault", "name": "v"}]}},
        {"name": "b", "port": 8443, "protocol": "TLS", "tls": {"mode": "Passthrough"}},
        "?",
    ]);
    let gateway = of_kind("Gateway", json!({"listeners": listeners, "tls": {
        "backend": {"clientCertificateRef": {"name": "c"}},
        "frontend": {"default": {"validation": {"caCertificateRefs": [{"group": "", "kind": "ConfigMap", "name": "ca"}]}}, "perPort": [{"port": 8443, "tls": {"validation": {"caCertificateRefs": [{"kind": "ConfigMap", "name": "own"}]}}}]},
    }}));
    assert_eq!(certificates(&gateway), ["443/HTTPS Terminate s->Secret/n/s|t->Secret/m/t|v", "8443/TLS Passthrough ", "0/  "]);
    assert_eq!((shown(&gateway, "Client Certificate"), shown(&gateway, "Client CA")), ("c->Secret/n/c".into(), "ca->ConfigMap/n/ca|8443: own->ConfigMap/n/own".into()));
    let set = of_kind("ListenerSet", json!({"listeners": [{"port": 443, "protocol": "HTTPS", "tls": {"certificateRefs": [{"name": "s"}]}}]}));
    assert_eq!((certificates(&set), shown(&set, "Client CA")), (vec!["443/HTTPS  s->Secret/n/s".to_owned()], "<none>".into()));
    let policy = of_kind("BackendTLSPolicy", json!({"validation": {"hostname": "h", "caCertificateRefs": [{"group": "", "kind": "ConfigMap", "name": "ca"}]}}));
    assert_eq!((shown(&policy, "Hostname"), shown(&policy, "CA Certificates"), shown(&policy, "Well-Known CA")), ("h".into(), "ca->ConfigMap/n/ca".into(), "<none>".into()));
    assert!(certificates(&of_kind("Gateway", json!({"listeners": "?", "tls": []}))).is_empty());
}

/// One object of each kind of the Gateway API, with the fields that the panels read.
fn gateway_api() -> Vec<Value> {
    let object = |kind: &str, spec: Value, status: Value| json!({"apiVersion": "gateway.networking.k8s.io/v1", "kind": kind, "metadata": {"name": "a", "namespace": "n"}, "spec": spec, "status": status});
    let conditions = json!([{"type": "Accepted", "status": "True"}, {"type": "Conflicted", "status": "False"}, {"type": "Detached", "status": "True"}]);
    let state = json!([{"parentRef": {"name": "gw", "namespace": "n", "sectionName": "web"}, "controllerName": "x/y", "conditions": conditions}, {"parentRef": {"name": "default"}, "controllerName": "x/z"}]);
    let header = |name: &str| json!({"name": name, "value": "1"});
    let mirror = json!({"type": "RequestMirror", "requestMirror": {"backendRef": {"name": "copy", "port": 80}, "percent": 5}});
    vec![
        object("HTTPRoute", json!({
            "hostnames": ["a.b"],
            "parentRefs": [{"name": "gw", "sectionName": "web"}, {"group": "", "kind": "Service", "name": "mesh", "port": 80}],
            "rules": [
                {
                    "name": "main",
                    "matches": [{"method": "GET", "path": {"type": "Exact", "value": "/x"}, "headers": [{"name": "h", "value": "1"}], "queryParams": [{"name": "q", "type": "RegularExpression", "value": ".*"}]}, {}],
                    "filters": [
                        {"type": "RequestHeaderModifier", "requestHeaderModifier": {"set": [header("a")], "add": [header("b")], "remove": ["c"]}},
                        {"type": "ResponseHeaderModifier", "responseHeaderModifier": {"remove": ["d"]}},
                        {"type": "RequestRedirect", "requestRedirect": {"scheme": "https", "statusCode": 301, "path": {"type": "ReplaceFullPath", "replaceFullPath": "/y"}}},
                        {"type": "URLRewrite", "urlRewrite": {"hostname": "h", "path": {"type": "ReplacePrefixMatch", "replacePrefixMatch": "/"}}},
                        mirror,
                        {"type": "ExtensionRef", "extensionRef": {"group": "x.io", "kind": "Limit", "name": "l"}},
                        {"type": "CORS", "cors": {"maxAge": 5}},
                        {"type": "New"},
                    ],
                    "backendRefs": [{"name": "web", "port": 80, "weight": 90}, {"name": "api", "namespace": "m", "port": 81, "weight": 0, "filters": [mirror]}, {"group": "x.io", "kind": "Bucket", "name": "b"}],
                    "timeouts": {"request": "10s"},
                    "retry": {"attempts": 3, "codes": [500, 503]},
                    "sessionPersistence": {"type": "Cookie"},
                },
                {"backendRefs": [{"name": "one", "port": 80, "weight": 1}]},
                {"backendRefs": [{"name": "off", "port": 80, "weight": 0}]},
            ],
        }), json!({"parents": state})),
        object("GRPCRoute", json!({"rules": [{"matches": [{"method": {"service": "s", "method": "m"}}, {"method": {"type": "RegularExpression", "service": "s.*"}, "headers": [header("h")]}]}]}), json!({})),
        object("TCPRoute", json!({"rules": [{"backendRefs": [{"name": "db", "port": 5432}]}]}), json!({})),
        object("Gateway", json!({
            "gatewayClassName": "c", "defaultScope": "All", "addresses": [{"value": "9.9.9.9"}],
            "allowedListeners": {"namespaces": {"from": "Selector", "selector": {"matchLabels": {"t": "x"}}}},
            "infrastructure": {"labels": {"l": "1"}, "annotations": {"n": "2"}, "parametersRef": {"group": "x.io", "kind": "Config", "name": "p"}},
            "tls": {"frontend": {"default": {"validation": {"mode": "AllowValidOnly"}}, "perPort": [{"port": 8443, "tls": {"validation": {"mode": "AllowInsecureFallback"}}}]}},
            "listeners": [{"name": "one", "port": 80, "protocol": "HTTP"}, {"name": "two", "port": 443, "protocol": "HTTPS", "tls": {"options": {"o": "1"}},
                "allowedRoutes": {"namespaces": {"from": "Same"}, "kinds": [{"kind": "HTTPRoute"}]}, "filters": {"requests": [{"type": "ExternalAuth"}]}}],
        }), json!({"addresses": [{"value": "1.2.3.4"}, {"value": "a.b", "routability": "Public"}], "conditions": conditions,
            "listeners": [{"name": "two", "attachedRoutes": 7, "supportedKinds": [{"kind": "GRPCRoute"}], "conditions": conditions}]})),
        object("ListenerSet", json!({"parentRef": {"name": "gw"}, "listeners": [{"name": "one", "port": 80, "protocol": "HTTP"}]}), json!({})),
        object("GatewayClass", json!({"controllerName": "x/y", "description": "d", "parametersRef": {"group": "", "kind": "ConfigMap", "name": "p", "namespace": "m"}}), json!({"conditions": conditions, "supportedFeatures": [{"name": "Gateway"}]})),
        object("BackendTLSPolicy", json!({"targetRefs": [{"group": "", "kind": "Service", "name": "web", "sectionName": "https"}], "options": {"o": "1"},
            "validation": {"hostname": "h", "subjectAltNames": [{"type": "URI", "uri": "spiffe://a"}]}}), json!({"ancestors": [{"ancestorRef": {"name": "gw"}, "controllerName": "x/y", "conditions": conditions}]})),
        object("ReferenceGrant", json!({"from": [{"group": "gateway.networking.k8s.io", "kind": "HTTPRoute", "namespace": "m"}], "to": [{"group": "", "kind": "Service"}, {"group": "", "kind": "Secret", "name": "s"}]}), json!(null)),
    ]
}

/// A panel as lines of text.
fn whole(details: &[Detail]) -> String {
    let line = |d: &Detail| match d {
        Detail::Item(name, parts) => format!("{name}: {}", print(parts)),
        Detail::Title(title) => format!("# {title}"),
        Detail::Subtitle(title, _) => format!("## {title}"),
        Detail::Table { rows, .. } => rows.iter().map(|r| r.iter().map(|c| print(c)).collect::<Vec<_>>().join("; ")).collect::<Vec<_>>().join("\n"),
        Detail::Code(name, ..) => format!("yaml {name}"),
        Detail::Related(r) => format!("list {} {}", r.kind, r.claim.clone().or(r.cell.clone().map(|c| c.1)).unwrap_or_default()),
        other => format!("{other:?}"),
    };
    details.iter().map(line).collect::<Vec<_>>().join("\n")
}

#[test]
fn the_panels_of_the_gateway_api() {
    let all = gateway_api();
    // Every panel begins with the name and the namespace.
    let panel = |kind: &str| whole(&of(all.iter().find(|o| o["kind"] == kind).unwrap())).strip_prefix("Name: a\nNamespace: n->Namespace//n\n").unwrap().to_owned();
    assert_eq!(panel("HTTPRoute"), "\
Hostnames: [a.b]
# Parents
## Gateway: gw
Name: gw->Gateway/n/gw
Namespace: n->Namespace//n
Section: web
Controller: x/y
Conditions: [Accepted][Conflicted][Detached]
## Service: mesh
Name: mesh->Service/n/mesh
Namespace: n->Namespace//n
Port: 80
## Gateway: default
Name: default->Gateway/n/default
Namespace: n->Namespace//n
Controller: x/z
# Rules
## Rule 1: main
Matches: GET Exact /x, header h = 1, query q ~ .*|All requests
Filters: Request headers: set a: 1, add b: 1, remove c|Response headers: remove d|Redirect: status 301, scheme https, path → /y|Rewrite: host h, path prefix → /|Mirror: copy:80->Service/n/copy5%|Extension: Limit/l
yaml Filter CORS
yaml Filter New
Backends: web:80->Service/n/webweight 90|m/api:81->Service/m/apiweight 0|Bucket/bweight 1
Filtered Backend: m/api:81
Filters: Mirror: copy:80->Service/n/copy5%
Timeouts: [request: 10s]
Retry: [attempts: 3][codes: 500, 503]
yaml Session Persistence
## Rule 2
Matches: All requests
Backends: one:80->Service/n/one
## Rule 3
Matches: All requests
Backends: off:80->Service/n/offweight 0");
    assert_eq!(panel("GRPCRoute"), "# Rules\n## Rule 1\nMatches: Exact s/m|RegularExpression s.*/*, header h = 1");
    assert_eq!(panel("TCPRoute"), "# Rules\n## Rule 1\nBackends: db:5432->Service/n/db");
    let key = "gateway.networking.k8s.io/Gateway/n/a";
    assert_eq!(panel("Gateway"), format!("\
Class: c->GatewayClass//c
Addresses: 1.2.3.4|a.b Public
Requested Addresses: 9.9.9.9
Client Validation: AllowValidOnly|8443: AllowInsecureFallback
Default Scope: All
Allowed Listener Sets: Selector: t=x
Infrastructure Labels: [l=1]
Infrastructure Annotations: [n=2]
Infrastructure Parameters: Config/p
Conditions: [Accepted][Conflicted][Detached]
# Listeners
one; ; 80/HTTP; ; 
two; ; 443/HTTPS; ; 
## Listener: two
Allowed Namespaces: Same
Allowed Kinds: [HTTPRoute]
TLS Options: [o: 1]
yaml Filter ExternalAuth
Attached Routes: 7
Supported Kinds: [GRPCRoute]
Conditions: [Accepted][Conflicted][Detached]
list HTTPRoute {key}
list GRPCRoute {key}
list TLSRoute {key}
list TCPRoute {key}
list UDPRoute {key}
list ListenerSet {key}"));
    let set = panel("ListenerSet");
    assert!(set.starts_with("Parent: gw->Gateway/n/gw\n# Listeners\n") && set.ends_with("list UDPRoute gateway.networking.k8s.io/ListenerSet/n/a"), "{set}");
    assert_eq!(panel("GatewayClass"), "Controller: x/y\nDescription: d\nParameters: ConfigMap/p->ConfigMap/m/p\nConditions: [Accepted][Conflicted][Detached]\nSupported Features: [Gateway]\nlist Gateway a");
    assert_eq!(panel("BackendTLSPolicy"), "\
Targets: Service/web->Service/n/webhttps
Hostname: h
Subject Alt Names: [URI: spiffe://a]
Options: [o: 1]
# Status
## Gateway: gw
Name: gw->Gateway/n/gw
Namespace: n->Namespace//n
Controller: x/y
Conditions: [Accepted][Conflicted][Detached]");
    assert_eq!(panel("ReferenceGrant"), "# From\ngateway.networking.k8s.io; HTTPRoute; m->Namespace//m\n# To\n; Service; All\n; Secret; s->Secret/n/s");
    // `Conflicted` is good when it is false, and `Detached` is bad when it is true.
    let details = of(all.iter().find(|o| o["kind"] == "GatewayClass").unwrap());
    let badges = details.iter().find_map(|d| if let Detail::Item(name, parts) = d && name == "Conditions" { Some(parts) } else { None }).unwrap();
    let tones: Vec<_> = badges.iter().map(|b| if let Part::Badge(_, tone, _) = b { *tone } else { Tone::Ok }).collect();
    assert_eq!(tones, [Tone::Plain, Tone::Plain, Tone::Error]);
}

#[test]
fn certificates_of_a_config_map() {
    let details = |text: &str| of(&json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "a"}, "data": {"ca.crt": text}}));
    assert_eq!(shown(&details(include_str!("../../tests/data/certificate.pem")), "Common Name"), "example.test");
    assert!(!details("text").contains(&Detail::Title("Certificates".into())));
}

#[test]
fn certificates_of_a_secret_and_of_a_request() {
    let encode = |text: &str| super::encode(text.as_bytes().to_vec());
    let (certificate, request) = (encode(include_str!("../../tests/data/certificate.pem")), encode(include_str!("../../tests/data/request.pem")));
    let details = of(&json!({"apiVersion": "v1", "kind": "Secret", "type": "kubernetes.io/tls", "metadata": {"name": "a"}, "data": {"tls.crt": certificate, "tls.key": encode("x")}}));
    let at = |name: &str| shown(&details, name);
    assert!(details.contains(&Detail::Subtitle("tls.crt".into(), None)));
    assert_eq!((at("Common Name"), at("Issuer"), at("IP Addresses")), ("example.test".into(), "example.test".into(), "10.0.0.1, fd00::1".into()));
    assert!(at("Expires").starts_with("until @"));
    assert!(at("Public Key") == "ECDSA P-256" && at("SHA-256 Fingerprint").starts_with("83:E4:"));
    let mut csr = json!({"apiVersion": "certificates.k8s.io/v1", "kind": "CertificateSigningRequest", "metadata": {"name": "a"}, "spec": {"request": request}, "status": {"certificate": certificate}});
    let details = of(&csr);
    assert_eq!((shown(&details, "Subject"), shown(&details, "Public Key")), ("CN=ann, O=dev, L=X".into(), "RSA 2048".into()));
    assert!(details.contains(&Detail::Subtitle("Issued certificate".into(), None)));
    csr["spec"]["request"] = json!("####");
    assert!(shown(&of(&csr), "Request").contains("not a PEM text"));
}

#[test]
fn secret_values_stay_encoded() {
    let secret = json!({
        "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
        "metadata": {"name": "db", "annotations": {"kubectl.kubernetes.io/last-applied-configuration": r#"{"kind":"Secret","stringData":{"password":"hunter2"}}"#}},
        "data": {"password": "aHVudGVyMg=="},
    });
    let details = of(&secret);
    assert!(details.contains(&Detail::SecretValue { key: "password".into(), base64: "aHVudGVyMg==".into() }));
    assert!(!format!("{details:?}").contains("hunter2"));
    // Items of a list can come without their kind.
    let mut bare = secret;
    bare["kind"] = json!(null);
    assert!(!format!("{:?}", of(&bare)).contains("hunter2"));
}

#[test]
fn the_full_name_of_a_service() {
    let of = |corefile: &str| super::dns_name("web.shop.svc", Some(&json!({"data": {"Corefile": corefile}})));
    let known = |domain: &str| (format!("web.shop.svc.{domain}"), true);
    assert_eq!(of(".:53 {\n    errors\n    kubernetes cluster.local in-addr.arpa ip6.arpa {\n    }\n}"), known("cluster.local"));
    assert_eq!(of("# kubernetes old.zone\n.:53 {\n\tkubernetes k8s.example.com. {\n"), known("k8s.example.com"));
    let default = ("web.shop.svc.cluster.local".to_owned(), false);
    for corefile in ["", "kubernetes", "kubernetes {", "kubernetes {$ZONE} {", "kubernetes in-addr.arpa", "kubernetes ."] {
        assert_eq!(of(corefile), default, "{corefile}");
    }
    assert_eq!(super::dns_name("web.shop.svc", None), default);
}

#[test]
fn service_panel() {
    let mut object = service();
    let details = of(&object);
    assert_eq!(shown(&details, "Ports"), "<443:https: 30443 → 443 → tls/TCP>|53 → 53/UDP");
    assert_eq!(shown(&details, "External IPs"), "https://1.2.3.4");
    let full = format!("{}.{}.svc", object["metadata"]["name"].as_str().unwrap(), object["metadata"]["namespace"].as_str().unwrap());
    let is_named = |object: &Value| of(object).contains(&Detail::DnsName(full.clone()));
    assert!(is_named(&object));
    let mut other = object.clone();
    other["apiVersion"] = json!("serving.knative.dev/v1");
    assert!(!is_named(&other));
    assert_eq!(shown(&details, "Client IP Timeout"), "3h");
    assert_eq!(related(&details)[0].owner.as_deref(), Some("u2"));
    // Without a selector there are no pods to forward to.
    object["spec"]["selector"] = json!(null);
    assert_eq!(shown(&of(&object), "Ports"), "https: 30443 → 443 → tls/TCP|53 → 53/UDP");
}

#[test]
fn deployment_panel() {
    let mut object = deployment();
    let details = of(&object);
    assert_eq!(shown(&details, "Replicas"), "3 desired, 1 updated, 3 total, 2 available, 1 unavailable, 1 terminating");
    let lists = related(&details);
    let found: Vec<_> = lists.iter().map(|r| (r.kind, r.labels.as_str(), r.owner.as_deref())).collect();
    let selector = "app=web,tier in (a, b),!old,x";
    assert_eq!(found, [("ReplicaSet", selector, Some("u3")), ("Pod", selector, None)]);
    object["spec"]["selector"] = json!({});
    assert!(related(&of(&object)).is_empty());
}

#[test]
fn cron_job_panel() {
    let details = of(&cron_job());
    let at = |name: &str| shown(&details, name);
    assert_eq!((at("Schedule").as_str(), at("Resumed").as_str()), ("0 0 31 2 * (At 12:00 AM, on day 31 of the month, in February, never ran)", "false"));
    assert_eq!(at("Starting Deadline Seconds"), "121m");
    assert_eq!((at("Successful Jobs History Limit").as_str(), at("Failed Jobs History Limit").as_str()), ("<none>", "1"));
    assert_eq!((at("Backoff Limit").as_str(), at("TTL Seconds After Finished").as_str()), ("unlimited", "0s"));
    assert_eq!(related(&details)[0].owner.as_deref(), Some("u4"));
}

#[test]
fn role_binding_panel() {
    let details = of(&role_binding());
    let rows = tables(&details);
    assert_eq!(rows[0], [["ClusterRole", "view->ClusterRole//view", "rbac.authorization.k8s.io"]]);
    assert_eq!(rows[1], [["ServiceAccount", "bot->ServiceAccount/ci/bot", "ci->Namespace//ci"], ["User", "ann", ""]]);
}

#[test]
fn hpa_panel() {
    let details = of(&hpa());
    assert_eq!(shown(&details, "Reference"), "Deployment/web->Deployment/shop/web");
    assert_eq!(shown(&details, "Stabilization Window"), "60s");
    let rows = tables(&details);
    assert_eq!(rows[0], [["Resource cpu on Pods", "40% / 80%"], ["rps on Service/web->Service/shop/web", "unknown / 10"]]);
    assert_eq!(rows[1], [["Pods", "1", "15s"]]);
}

#[test]
fn network_policy_panel() {
    let details = of(&network_policy());
    assert_eq!(shown(&details, "Pod Selector"), "(empty) (Allowing the specific traffic to all pods in this namespace)");
    assert_eq!(shown(&details, "Ports"), "TCP:80:90|UDP:<all>");
    assert_eq!(shown(&details, "ipBlock"), "cidr: 10.0.0.0/8, except: 10.1.0.0/16");
    assert_eq!(shown(&details, "namespaceSelector"), "(empty)");
    assert_eq!(shown(&details, "podSelector"), "app: web|t (In): a, b");
    assert_eq!(details.iter().filter(|d| matches!(d, Detail::Subtitle(name, _) if name == "From")).count(), 2);
}

#[test]
fn a_foreign_kind_with_a_known_name_has_no_panel() {
    let mut object = service();
    object["apiVersion"] = json!("serving.knative.dev/v1");
    object["status"] = json!({"conditions": [{"type": "Ready", "status": "True"}]});
    let details = of(&object);
    assert_eq!((shown(&details, "Type").as_str(), shown(&details, "Conditions").as_str()), ("<none>", "[Ready]"));
}

#[test]
fn a_healthy_node_has_no_error_badge() {
    let node = |pressure: &str| {
        json!({"apiVersion": "v1", "kind": "Node", "metadata": {"name": "n"},
            "status": {"conditions": [{"type": "Ready", "status": "True"}, {"type": "MemoryPressure", "status": pressure}]}})
    };
    let tones = |object: &Value| -> Vec<Tone> {
        let parts = of(object).into_iter().find_map(|d| if let Detail::Item(name, parts) = d { (name == "Conditions").then_some(parts) } else { None });
        parts.unwrap_or_default().into_iter().filter_map(|p| if let Part::Badge(_, tone, _) = p { Some(tone) } else { None }).collect()
    };
    assert_eq!(tones(&node("False")), [Tone::Success, Tone::Plain]);
    assert!(!tones(&node("True")).contains(&Tone::Plain));
}
