//! Numbers of metrics: what they are about, their times and their series.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::format::quantity;
use crate::json::Json;

/// What the numbers are about. The texts go into regular expressions of Prometheus as they are.
#[derive(Clone, Debug, PartialEq)]
pub enum Scope {
    /// The sum over these nodes, or over all when the list is empty.
    Cluster(Vec<String>),
    /// A series for each node.
    Nodes,
    /// `selector` has the labels that each series is for. An empty one makes one series.
    Pods { pods: String, namespace: String, selector: &'static str },
    Claim { name: String, namespace: String },
    /// A series for each claim of the cluster.
    Claims,
    Ingress { name: String, namespace: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Range {
    /// The last seconds until now.
    Last(i64),
    /// Seconds since the epoch.
    Between(i64, i64),
}

impl Default for Range {
    fn default() -> Self {
        Self::Last(3600)
    }
}

/// The times that are asked for, in seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub start: i64,
    pub end: i64,
    pub step: i64,
}

impl Range {
    pub fn window(self, now: i64) -> Window {
        const HOUR: i64 = 3600;
        const DAY: i64 = 24 * HOUR;
        let (start, end) = match self {
            Self::Last(seconds) => (now.saturating_sub(seconds.max(60)), now),
            Self::Between(start, end) => (start.min(end.saturating_sub(60)), end),
        };
        let length = end.saturating_sub(start);
        let step = match length {
            _ if length <= 4 * HOUR => 60,
            _ if length <= DAY => 600,
            _ if length <= 4 * DAY => HOUR,
            _ if length <= 14 * DAY => 3 * HOUR,
            _ if length <= 30 * DAY => 6 * HOUR,
            _ => 12 * HOUR,
        };
        // Prometheus counts the steps from the start. The newest number is at the end only when the steps meet it.
        let steps = length / step + i64::from(length % step > 0);
        Window { start: end.saturating_sub(steps.saturating_mul(step)), end, step }
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Series {
    pub labels: BTreeMap<String, String>,
    /// Seconds since the epoch and the value. A time without a usable number is not here.
    pub points: Vec<(i64, f64)>,
}

/// The series by the name of the query.
pub type Answer = HashMap<&'static str, Vec<Series>>;

/// The newest number of a query that makes one series.
pub fn last(answer: &Answer, name: &str) -> Option<f64> {
    answer.get(name)?.first()?.points.last().map(|(_, value)| *value)
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Usage {
    pub cpu: f64,
    pub memory: f64,
}

impl Usage {
    pub fn read(object: &Value) -> Self {
        let number = |path| quantity(object.str(path)).unwrap_or_default();
        Self { cpu: number("/usage/cpu"), memory: number("/usage/memory") }
    }
}

/// The namespace, which nodes do not have, and the name.
pub type Usages = HashMap<(Option<Arc<str>>, Arc<str>), Usage>;
