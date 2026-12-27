//! The charts of the panel: which numbers belong to an object, and in which tabs and colours they are shown.

use serde_json::Value;

use super::Detail;
use crate::format::quantity;
use crate::json::{Json, text};
use crate::kinds::group_of;
use crate::prometheus::Scope;

/// How numbers are printed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Cores,
    Bytes,
    Count,
    Seconds,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    Hex(u32),
    /// The colour of the theme for a capacity.
    Capacity,
}

#[derive(Debug, PartialEq)]
pub struct Line {
    pub query: &'static str,
    pub label: &'static str,
    pub color: Color,
}

#[derive(Debug, PartialEq)]
pub struct Tab {
    pub title: &'static str,
    pub unit: Unit,
    pub lines: &'static [Line],
}

#[derive(Clone, Debug, PartialEq)]
pub struct Metrics {
    /// The name in the setting that hides charts.
    pub kind: &'static str,
    pub scope: Scope,
    pub tabs: &'static [Tab],
    /// The answer has the numbers of all containers of the pod. The chart shows those of this one.
    pub container: Option<String>,
    /// Used when Prometheus does not know how many pods a node can have.
    pub pods: Option<f64>,
}

impl Metrics {
    pub fn queries(&self) -> Vec<&'static str> {
        self.tabs.iter().flat_map(|t| t.lines).map(|l| l.query).collect()
    }
}

const fn line(query: &'static str, label: &'static str, color: u32) -> Line {
    Line { query, label, color: Color::Hex(color) }
}

const fn capacity(query: &'static str, label: &'static str) -> Line {
    Line { query, label, color: Color::Capacity }
}

const fn tab(title: &'static str, unit: Unit, lines: &'static [Line]) -> Tab {
    Tab { title, unit, lines }
}

pub const CPU: Line = line("cpuUsage", "Usage", 0x00a7a0);
pub const MEMORY: Line = line("memoryUsage", "Usage", 0xc93dce);
const FILES: Tab = tab(
    "Filesystem",
    Unit::Bytes,
    &[line("fsUsage", "Usage", 0xffc63d), line("fsWrites", "Writes", 0xff963d), line("fsReads", "Reads", 0xfff73d)],
);
const POD: &[Tab] = &[
    tab("CPU", Unit::Cores, &[CPU]),
    tab("Memory", Unit::Bytes, &[MEMORY]),
    tab("Network", Unit::Bytes, &[line("networkReceive", "Receive", 0x64c5d6), line("networkTransmit", "Transmit", 0x46cd9e)]),
    FILES,
];
const CONTAINER: &[Tab] = &[
    tab("CPU", Unit::Cores, &[CPU, line("cpuRequests", "Requests", 0x30b24d), capacity("cpuLimits", "Limits")]),
    tab("Memory", Unit::Bytes, &[MEMORY, line("memoryRequests", "Requests", 0x30b24d), capacity("memoryLimits", "Limits")]),
    FILES,
];
const NODE: &[Tab] = &[
    tab(
        "CPU",
        Unit::Cores,
        &[CPU, line("cpuRequests", "Requests", 0x30b24d), line("cpuAllocatableCapacity", "Allocatable Capacity", 0x032b4d), capacity("cpuCapacity", "Capacity")],
    ),
    tab(
        "Memory",
        Unit::Bytes,
        &[
            MEMORY,
            line("workloadMemoryUsage", "Workload Memory Usage", 0x9cd3ce),
            line("memoryRequests", "Requests", 0x30b24d),
            line("memoryAllocatableCapacity", "Allocatable Capacity", 0x032b4d),
            capacity("memoryCapacity", "Capacity"),
        ],
    ),
    tab("Disk", Unit::Bytes, &[line("fsUsage", "Usage", 0xffc63d), capacity("fsSize", "Size")]),
    tab("Pods", Unit::Count, &[line("podUsage", "Usage", 0x30b24d), capacity("podCapacity", "Capacity")]),
];
const CLAIM: &[Tab] = &[tab("Disk", Unit::Bytes, &[line("diskUsage", "Usage", 0xffc63d), capacity("diskCapacity", "Capacity")])];
const INGRESS: &[Tab] = &[
    tab("Network", Unit::Bytes, &[line("bytesSentSuccess", "Bytes sent, status 2xx", 0x46cd9e), line("bytesSentFailure", "Bytes sent, status 5xx", 0xcd465a)]),
    tab("Duration", Unit::Seconds, &[line("requestDurationSeconds", "Request", 0x48b18d), line("responseDurationSeconds", "Response", 0x73ba3c)]),
];

fn of_pods(object: &Value, kind: &'static str, pods: String, selector: &'static str) -> Metrics {
    Metrics { kind, scope: Scope::Pods { pods, namespace: object.str("/metadata/namespace").into(), selector }, tabs: POD, container: None, pods: None }
}

pub(super) fn of(object: &Value) -> Option<Detail> {
    let name = object.str("/metadata/name");
    let whole = |kind, scope, tabs| Metrics { kind, scope, tabs, container: None, pods: None };
    let namespace = || object.str("/metadata/namespace").to_owned();
    let metrics = match (group_of(object.str("/apiVersion")), object.str("/kind")) {
        ("", "Pod") => of_pods(object, "Pod", name.into(), "pod, namespace"),
        ("apps", "Deployment") => of_pods(object, "Deployment", format!("{name}-[[:alnum:]]{{9,}}-[[:alnum:]]{{5}}"), ""),
        ("apps", "DaemonSet") => of_pods(object, "DaemonSet", format!("{name}-[[:alnum:]]{{5}}"), ""),
        ("apps", "ReplicaSet") => of_pods(object, "ReplicaSet", format!("{name}-[[:alnum:]]{{5}}"), ""),
        ("batch", "Job") => of_pods(object, "Job", format!("{name}-[[:alnum:]]{{5}}"), ""),
        ("apps", "StatefulSet") => of_pods(object, "StatefulSet", format!("{name}-[[:digit:]]+"), ""),
        ("", "Namespace") => whole("Namespace", Scope::Pods { pods: ".*".into(), namespace: name.into(), selector: "" }, POD),
        ("", "Node") => Metrics { pods: quantity(&text(object.at("/status/capacity/pods"))), ..whole("Node", Scope::Cluster(vec![name.into()]), NODE) },
        ("", "PersistentVolumeClaim") => whole("PersistentVolumeClaim", Scope::Claim { name: name.into(), namespace: namespace() }, CLAIM),
        ("networking.k8s.io", "Ingress") => whole("Ingress", Scope::Ingress { name: name.into(), namespace: namespace() }, INGRESS),
        _ => return None,
    };
    Some(Detail::Metrics(metrics))
}

/// The charts of one container of a pod.
pub(super) fn of_container(pod: &Value, container: &str) -> Detail {
    let whole = of_pods(pod, "Container", pod.str("/metadata/name").into(), "pod, container, namespace");
    Detail::Metrics(Metrics { tabs: CONTAINER, container: Some(container.into()), ..whole })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn charts_of_objects() {
        let object = |api: &str, kind: &str| json!({"apiVersion": api, "kind": kind, "metadata": {"name": "web", "namespace": "shop"}, "status": {"capacity": {"pods": "110"}}});
        let of = |api: &str, kind: &str| match of(&object(api, kind)) {
            Some(Detail::Metrics(m)) => Some(m),
            _ => None,
        };
        let pods = |m: Metrics| if let Scope::Pods { pods, .. } = m.scope { pods } else { String::new() };
        assert_eq!(pods(of("apps/v1", "Deployment").unwrap()), "web-[[:alnum:]]{9,}-[[:alnum:]]{5}");
        assert_eq!(pods(of("apps/v1", "StatefulSet").unwrap()), "web-[[:digit:]]+");
        assert_eq!(of("v1", "Namespace").unwrap().scope, Scope::Pods { pods: ".*".into(), namespace: "web".into(), selector: "" });
        let node = of("v1", "Node").unwrap();
        assert_eq!((node.pods, node.queries().len()), (Some(110.), 13));
        assert!(of("batch/v1", "CronJob").is_none() && of("v1", "Service").is_none());
        // The charts of two containers of a pod need the same numbers, so one question is enough.
        let [Detail::Metrics(a), Detail::Metrics(b)] = ["a", "b"].map(|c| of_container(&object("v1", "Pod"), c)) else { panic!() };
        assert!(a != b && a.scope == b.scope && a.queries() == b.queries());
    }
}
