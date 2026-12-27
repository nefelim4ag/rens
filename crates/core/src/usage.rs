//! What pods and nodes use now, from metrics-server.

use std::collections::HashMap;
use std::sync::Arc;

use kube::Client;
use serde_json::Value;

use crate::Result;
use crate::cluster::timed;
use crate::format::quantity;
use crate::json::Json;

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Usage {
    pub cpu: f64,
    pub memory: f64,
}

impl Usage {
    fn read(object: &Value) -> Self {
        let number = |path| quantity(object.str(path)).unwrap_or_default();
        Self { cpu: number("/usage/cpu"), memory: number("/usage/memory") }
    }
}

/// The namespace, which nodes do not have, and the name.
pub type Usages = HashMap<(Option<Arc<str>>, Arc<str>), Usage>;

async fn read(client: &Client, path: &str) -> Result<Usages> {
    let request = http::Request::get(format!("/apis/metrics.k8s.io/v1beta1/{path}")).body(Vec::new());
    let request = request.map_err(|e| crate::Error::Invalid(e.to_string()))?;
    let list: Value = timed(client.request(request)).await?;
    let usage = |item: &Value| {
        let key = (item.at("/metadata/namespace").as_str().map(Into::into), item.str("/metadata/name").into());
        let containers = item.list("/containers").iter().map(Usage::read);
        let sum = containers.fold(Usage::read(item), |a, b| Usage { cpu: a.cpu + b.cpu, memory: a.memory + b.memory });
        (key, sum)
    };
    Ok(list.list("/items").iter().map(usage).collect())
}

pub async fn nodes(client: &Client) -> Result<Usages> {
    read(client, "nodes").await
}

/// An empty list of namespaces means the whole cluster. `fallback` is for a user who may not read all of it.
pub async fn pods(client: &Client, namespaces: &[String], fallback: &[String]) -> Result<Usages> {
    let names = match namespaces {
        [] => match read(client, "pods").await {
            Err(error) if fallback.is_empty() => return Err(error),
            Err(_) => fallback,
            all => return all,
        },
        [one] => return read(client, &format!("namespaces/{one}/pods")).await,
        some => some,
    };
    let mut all = Usages::new();
    for name in names {
        // The user may read only some of them.
        all.extend(read(client, &format!("namespaces/{name}/pods")).await.unwrap_or_default());
    }
    Ok(all)
}
