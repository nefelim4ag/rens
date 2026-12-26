//! Checks against a real API server. They use only the context `kind-k8r-test` of a kubeconfig of their own:
//! `cargo test -p k8r-core --test kind -- --ignored`

use std::path::PathBuf;
use std::time::Duration;

use futures::StreamExt;
use k8r_core::cluster::{Cluster, RUNTIME, connect};
use k8r_core::kinds::KINDS;
use k8r_core::shell_env::Env;
use k8r_core::state::ClusterSettings;
use k8r_core::watch::{self, Query, Update};

const CONTEXT: &str = "kind-k8r-test";

fn kubeconfig() -> PathBuf {
    k8r_core::files::home().join(".cache/k8r-test/kubeconfig")
}

async fn cluster(settings: &ClusterSettings) -> Cluster {
    connect(&kubeconfig(), CONTEXT, settings, &Env::new(), |_| ()).await.unwrap()
}

async fn soon<T>(work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), work).await.expect("no answer in 20 s")
}

#[test]
#[ignore = "needs the kind cluster k8r-test"]
fn connects_and_lists_every_kind() {
    RUNTIME.block_on(async {
        let cluster = cluster(&ClusterSettings::default()).await;
        assert!(cluster.admin && !cluster.namespaces_are_fixed);
        assert!(cluster.namespaces.iter().any(|n| n == "kube-system"));
        assert!(cluster.kinds.len() > 35, "{}", cluster.kinds.len());
        let missing: Vec<_> = KINDS.iter().filter(|k| cluster.kind(&k.api.group, &k.api.kind).is_none()).map(|k| &k.api.kind).collect();
        println!("version {}, kinds {}, missing {missing:?}", cluster.version, cluster.kinds.len());
        let lists = cluster.kinds.iter().map(|kind| {
            let mut list = watch::list(cluster.client.clone(), kind.clone(), Query::default());
            async move {
                match soon(list.updates.next()).await {
                    Some(Update::Reset(None, rows)) => {
                        assert!(rows.iter().all(|r| r.cells.len() == kind.columns.len()), "{kind:?}");
                        (kind.clone(), rows)
                    }
                    Some(Update::Failed(e)) => panic!("{kind:?}: {e}"),
                    _ => panic!("{kind:?}: no list"),
                }
            }
        });
        let counts = futures::future::join_all(lists).await;
        // `fixtures.yaml` makes one object of each kind, so an empty list means that a kind is broken.
        let empty: Vec<_> = counts.iter().filter(|(_, rows)| rows.is_empty()).map(|(kind, _)| &kind.api.kind).collect();
        assert!(empty.is_empty(), "apply tests/fixtures.yaml, no rows for {empty:?}");
        let panels = counts.iter().flat_map(|(kind, rows)| rows.first().map(|row| (kind, row))).map(|(kind, row)| {
            let namespace = row.namespace.as_deref().map(Into::into);
            let mut open = watch::object(cluster.client.clone(), kind.api.clone(), namespace, row.name.to_string());
            async move {
                let object = soon(open.updates.next()).await.unwrap().unwrap().unwrap();
                let details = k8r_core::details::of(&object);
                // The common part shows the name. A kind with a panel of its own shows more than an unknown kind.
                let mut unknown = object.clone();
                unknown["kind"] = "NoSuchKind".into();
                (kind.api.kind.clone(), details.len() > k8r_core::details::of(&unknown).len())
            }
        });
        let bare: Vec<_> = futures::future::join_all(panels).await.into_iter().filter(|(_, more)| !more).map(|(kind, _)| kind).collect();
        println!("kinds with only the common panel: {bare:?}");
        assert!(bare.is_empty(), "{bare:?}");
    });
}

#[test]
#[ignore = "needs the kind cluster k8r-test"]
fn lists_by_namespace_and_follows_one_object() {
    RUNTIME.block_on(async {
        let settings = ClusterSettings { accessible_namespaces: vec!["kube-system".into(), "default".into()], ..Default::default() };
        let cluster = cluster(&settings).await;
        assert!(cluster.namespaces_are_fixed);
        let pods = cluster.kind("", "Pod").unwrap().clone();
        let query = Query { namespaces: cluster.namespaces.clone(), ..Default::default() };
        let mut list = watch::list(cluster.client.clone(), pods.clone(), query);
        let mut found = Vec::new();
        for _ in 0..2 {
            match soon(list.updates.next()).await {
                Some(Update::Reset(Some(_), rows)) => found.extend(rows),
                _ => panic!("no list of a namespace"),
            }
        }
        let pod = found.iter().find(|r| r.name.starts_with("etcd")).unwrap();
        let mut open = watch::object(cluster.client.clone(), pods.api.clone(), pod.namespace.as_deref().map(Into::into), pod.name.to_string());
        let object = soon(open.updates.next()).await.unwrap().unwrap().unwrap();
        assert_eq!((object["kind"].as_str(), object["metadata"]["name"].as_str()), (Some("Pod"), Some(&*pod.name)));
        assert!(!k8r_core::details::of(&object).is_empty());
        let mut gone = watch::object(cluster.client, pods.api.clone(), Some("default".into()), "no-such-pod".into());
        assert!(soon(gone.updates.next()).await.unwrap().unwrap().is_none());
    });
}
