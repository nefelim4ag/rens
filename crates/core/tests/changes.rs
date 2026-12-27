//! Tests that change a cluster. They refuse every context except `kind-k8r-test`:
//! `cargo test -p k8r-core --test changes -- --ignored`

use std::time::{Duration, Instant};

use futures::StreamExt;
use k8r_core::actions::{Delete, NODE_SHELL_NAMESPACE, NodeShell, Target, unique_name};
use k8r_core::cli::{self, Cli, Forward};
use k8r_core::cluster::{Cluster, RUNTIME, connect};
use k8r_core::edit;
use k8r_core::logs::{self, Source};
use k8r_core::shell_env::Env;
use k8r_core::state::{ClusterSettings, Preferences};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const CONTEXT: &str = "kind-k8r-test";

/// The only way for these tests to get a cluster. The file is not the one of the user, and the server is on this computer.
async fn test_cluster() -> (Cluster, Cli) {
    let path = k8r_core::files::home().join(".cache/k8r-test/kubeconfig");
    let entries = k8r_core::kubeconfig::scan(&path).unwrap();
    assert!(matches!(&entries[..], [e] if e.context == CONTEXT && e.server.starts_with("https://127.0.0.1:")), "not the test cluster");
    let env: Env = std::env::vars().collect();
    let settings = ClusterSettings::default();
    let cluster = connect(&path, CONTEXT, &settings, &env, |_| ()).await.unwrap();
    assert!(cluster.version.starts_with('v'));
    (cluster, Cli::new(&path, CONTEXT, &settings, &Preferences::default(), &env).unwrap())
}

fn target(cluster: &Cluster, group: &str, kind: &str, namespace: Option<&str>, name: &str) -> Target {
    let kind = cluster.kind(group, kind).unwrap();
    Target { client: cluster.client.clone(), api: kind.api.clone(), namespace: namespace.map(Into::into), name: name.into() }
}

async fn until(what: &str, target: &Target, test: impl Fn(&Value) -> bool) -> Value {
    let start = Instant::now();
    loop {
        let object = target.get().await.unwrap_or(Value::Null);
        if test(&object) {
            return object;
        }
        assert!(start.elapsed() < Duration::from_secs(40), "{what}: {object}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn containers(command: &str) -> Value {
    json!([{"name": "main", "image": "docker.io/library/busybox:1.37", "command": ["sh", "-c", command], "resources": {"requests": {"cpu": "10m"}}}])
}

#[test]
#[ignore = "changes the kind cluster k8r-test"]
fn a_deployment_from_apply_to_delete() {
    RUNTIME.block_on(async {
        let (cluster, cli) = test_cluster().await;
        let name = unique_name("live");
        let labels = json!({"app": name});
        let object = json!({"apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": name, "namespace": "demo", "resourceVersion": "1"},
            "spec": {"replicas": 1, "selector": {"matchLabels": labels}, "template": {"metadata": {"labels": labels},
                "spec": {"terminationGracePeriodSeconds": 0, "containers": containers("sleep 600")}}}, "status": {"x": 1}});
        let made = cli.apply(object.clone()).await.unwrap();
        assert_eq!(made["metadata"]["name"], name.as_str());
        let deployment = target(&cluster, "apps", "Deployment", Some("demo"), &name);
        assert_eq!(deployment.replicas().await.unwrap(), 1);
        deployment.scale(2).await.unwrap();
        until("scale", &deployment, |d| d["status"]["readyReplicas"] == 2).await;
        deployment.restart().await.unwrap();
        until("restart", &deployment, |d| d["status"]["observedGeneration"] == 3 && d["status"]["updatedReplicas"] == 2).await;

        // An edit from the YAML text, while another client changes another field.
        let first = edit::without_managed_fields(deployment.get().await.unwrap());
        let yaml = edit::text(&first, false).unwrap().replace("replicas: 2", "replicas: 1");
        deployment.restart().await.unwrap();
        let save = edit::changes(&first, &edit::parse(&yaml).unwrap()).unwrap().unwrap();
        deployment.save(save).await.unwrap();
        let now = deployment.get().await.unwrap();
        assert_eq!((&now["spec"]["replicas"], &now["metadata"]["annotations"][edit::VERSION_ANNOTATION]), (&json!(1), &json!("v1")));

        let mut bad = object;
        bad["spec"]["replicas"] = json!("many");
        assert!(cli.apply(bad).await.unwrap_err().to_string().contains("replicas"));
        deployment.delete(Delete::Normal).await.unwrap();
        until("delete", &deployment, Value::is_null).await;
        assert!(deployment.delete(Delete::Normal).await.is_err());
    });
}

#[test]
#[ignore = "changes the kind cluster k8r-test"]
fn a_pod_with_logs_resize_and_forward() {
    RUNTIME.block_on(async {
        let (cluster, cli) = test_cluster().await;
        let name = unique_name("live");
        let script = "for i in 1 2 3; do echo old $i; done; (while true; do echo tick; sleep 1; done) & while true; do printf 'HTTP/1.0 200 OK\\r\\n\\r\\nhello' | nc -l -p 8080; done";
        cli.apply(json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": name, "namespace": "demo", "finalizers": ["example.com/hold"]},
            "spec": {"containers": containers(script)}})).await.unwrap();
        let pod = target(&cluster, "", "Pod", Some("demo"), &name);
        until("start", &pod, |p| p["status"]["containerStatuses"][0]["ready"] == true).await;

        let source = Source { pod: name.clone(), container: "main".into() };
        let mut log = logs::follow(cluster.client.clone(), "demo", vec![source.clone()], 500, false);
        let (mut lines, mut loaded) = (Vec::new(), false);
        let ticks = |lines: &[logs::Line]| lines.iter().filter(|l| &*l.text == "tick").count();
        while !loaded || ticks(&lines) < 4 {
            match tokio::time::timeout(Duration::from_secs(20), log.updates.next()).await.unwrap().unwrap() {
                logs::Update::Lines(new) => drop(logs::merge(&mut lines, new)),
                logs::Update::Loaded => loaded = true,
                logs::Update::Failed(_, text) => panic!("{text}"),
            }
        }
        let old: Vec<_> = lines.iter().map(|l| &*l.text).filter(|t| t.starts_with("old")).collect();
        assert_eq!(old, ["old 1", "old 2", "old 3"]);
        let file = std::env::temp_dir().join(&name);
        // The log of a running container has an end when it is not followed.
        logs::save(cluster.client.clone(), "demo", &[source], false, true, &file).await.unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        assert!(text.lines().next().unwrap().ends_with("Z old 1"), "{text}");

        let first = pod.get().await.unwrap();
        let mut now = first.clone();
        now["spec"]["containers"][0]["resources"]["requests"]["cpu"] = "20m".into();
        pod.save(edit::changes(&first, &now).unwrap().unwrap()).await.unwrap();
        assert_eq!(pod.get().await.unwrap()["spec"]["containers"][0]["resources"]["requests"]["cpu"], "20m");

        let mut forward = Forward::start(&cli, "demo", &format!("pod/{name}"), "8080", 0, "127.0.0.1").await.unwrap();
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", forward.port)).await.unwrap();
        stream.write_all(b"GET / HTTP/1.0\r\n\r\n").await.unwrap();
        let mut answer = vec![0; 200];
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut answer)).await.unwrap().unwrap();
        assert!(String::from_utf8_lossy(&answer[..n]).starts_with("HTTP/1.0 200"), "{answer:?}");
        assert!(forward.is_running());
        let port = forward.port;
        let busy = Forward::start(&cli, "demo", &format!("pod/{name}"), "8080", port, "127.0.0.1").await;
        assert!(busy.is_err_and(|e| e.to_string().contains("unable to")));
        drop(forward);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err());

        assert_eq!(Delete::modes(&pod.get().await.unwrap()), [Delete::Normal, Delete::Force]);
        pod.delete(Delete::Force).await.unwrap();
        let held = until("finalizer", &pod, |p| p["metadata"]["deletionTimestamp"].is_string()).await;
        assert_eq!(Delete::modes(&held), [Delete::Finalize]);
        pod.delete(Delete::Finalize).await.unwrap();
        until("force", &pod, Value::is_null).await;
    });
}

#[test]
#[ignore = "changes the kind cluster k8r-test"]
fn cron_job_and_node() {
    RUNTIME.block_on(async {
        let (cluster, cli) = test_cluster().await;
        let name = unique_name("live");
        cli.apply(json!({"apiVersion": "batch/v1", "kind": "CronJob", "metadata": {"name": name, "namespace": "demo"}, "spec": {"schedule": "0 0 1 1 *",
            "jobTemplate": {"spec": {"template": {"spec": {"restartPolicy": "Never", "containers": containers("true")}}}}}})).await.unwrap();
        let cron = target(&cluster, "batch", "CronJob", Some("demo"), &name);
        cron.suspend(true).await.unwrap();
        assert_eq!(cron.get().await.unwrap()["spec"]["suspend"], true);
        cron.suspend(false).await.unwrap();
        let job = format!("{name}-m");
        cron.trigger(&job).await.unwrap();
        let job = target(&cluster, "batch", "Job", Some("demo"), &job);
        until("job", &job, |j| j["status"]["succeeded"] == 1).await;
        cron.delete(Delete::Normal).await.unwrap();
        // The job belongs to the cron job, so it goes with it.
        until("jobs of the cron job", &job, Value::is_null).await;

        let node = target(&cluster, "", "Node", None, "k8r-test-control-plane");
        node.cordon(true).await.unwrap();
        assert_eq!(node.get().await.unwrap()["spec"]["unschedulable"], true);
        node.cordon(false).await.unwrap();
        assert_ne!(node.get().await.unwrap()["spec"]["unschedulable"], true);
        let shell = NodeShell::start(&node, "docker.io/library/busybox:1.37", "").await.unwrap();
        let pod = target(&cluster, "", "Pod", Some(NODE_SHELL_NAMESPACE), &shell.name);
        assert_eq!(pod.get().await.unwrap()["status"]["phase"], "Running");
        drop(shell);
        tokio::task::spawn_blocking(cli::finish).await.unwrap();
        until("node shell", &pod, Value::is_null).await;
    });
}
