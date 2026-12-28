//! What the user can do with an object, and the kubectl commands that run in a terminal.

use serde_json::Value;

use crate::actions::Delete;
use crate::json::Json;
use crate::kinds::cells::brick;
use crate::logs::default_container;
use crate::model::Brick;

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Attach(String),
    Shell(String),
    /// Of one container, or of all pods of a workload.
    Logs(Option<String>),
    Debug,
    NodeShell,
    Cordon(bool),
    Drain,
    StopDrain,
    Scale,
    Restart,
    Trigger,
    Suspend(bool),
    /// The kubeconfig of a service account.
    Kubeconfig,
    DefaultIngressClass,
    Delete(Delete),
    Edit,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// A Material icon, or `ssh`.
    pub icon: &'static str,
    pub title: &'static str,
    pub action: Action,
    /// The same action for each container. The action of the item is for the default one.
    pub containers: Vec<(String, Brick, Action)>,
}

pub struct Container<'a> {
    pub name: &'a str,
    pub init: bool,
    pub brick: Brick,
    running: bool,
}

/// All containers of a pod: normal, init, then debug containers.
pub fn containers(pod: &Value) -> Vec<Container<'_>> {
    let groups = [("containers", "containerStatuses", 0), ("initContainers", "initContainerStatuses", 1), ("ephemeralContainers", "ephemeralContainerStatuses", 2)];
    let of = |(spec, status, group): (&str, &str, usize)| {
        let statuses = pod.list(&format!("/status/{status}"));
        pod.list(&format!("/spec/{spec}")).iter().map(move |container| {
            let status = statuses.iter().find(|s| s.str("/name") == container.str("/name")).unwrap_or(&Value::Null);
            Container { name: container.str("/name"), init: group == 1, brick: brick(container, status, group), running: status.has("/state/running") }
        }).collect::<Vec<_>>()
    };
    groups.into_iter().flat_map(of).collect()
}

/// The menu of an object in its present state.
pub fn items(object: &Value) -> Vec<Item> {
    let item = |icon, title, action| Item { icon, title, action, containers: Vec::new() };
    let mut items = match object.str("/kind") {
        "Pod" => {
            let all = containers(object);
            let of = |icon, title, running: bool, action: fn(String) -> Action| {
                let list: Vec<_> = all.iter().filter(|c| c.running || !running).collect();
                let names: Vec<_> = list.iter().map(|c| c.name).collect();
                let default = default_container(object, &names)?;
                let containers = list.iter().map(|c| {
                    let title = if c.name == default { format!("{} (default)", c.name) } else { c.name.to_owned() };
                    (title, c.brick.clone(), action(c.name.to_owned()))
                });
                Some(Item { icon, title, action: action(default.to_owned()), containers: containers.collect() })
            };
            let lists = [of("pageview", "Attach to Pod", true, Action::Attach), of("ssh", "Shell", true, Action::Shell), of("subject", "Logs", false, |c| Action::Logs(Some(c)))];
            lists.into_iter().flatten().chain([item("bug_report", "Debug", Action::Debug)]).collect()
        }
        "Node" => {
            let cordon = if object.flag("/spec/unschedulable") {
                item("play_circle_filled", "Uncordon", Action::Cordon(false))
            } else {
                item("pause_circle_filled", "Cordon", Action::Cordon(true))
            };
            vec![item("ssh", "Shell", Action::NodeShell), cordon, item("delete_sweep", "Drain", Action::Drain)]
        }
        "Deployment" | "StatefulSet" => {
            vec![item("open_with", "Scale", Action::Scale), item("autorenew", "Restart", Action::Restart), item("subject", "Logs", Action::Logs(None))]
        }
        "DaemonSet" => vec![item("autorenew", "Restart", Action::Restart), item("subject", "Logs", Action::Logs(None))],
        "ReplicaSet" | "ReplicationController" => vec![item("open_with", "Scale", Action::Scale)],
        kind @ ("CronJob" | "Job") => {
            let suspend = if object.flag("/spec/suspend") {
                item("play_circle_outline", "Resume", Action::Suspend(false))
            } else {
                item("pause_circle_filled", "Suspend", Action::Suspend(true))
            };
            vec![if kind == "Job" { item("subject", "Logs", Action::Logs(None)) } else { item("play_circle_filled", "Trigger", Action::Trigger) }, suspend]
        }
        "ServiceAccount" => vec![item("insert_drive_file", "Kubeconfig", Action::Kubeconfig)],
        "IngressClass" => vec![item("star", "Set as default", Action::DefaultIngressClass)],
        _ => Vec::new(),
    };
    items.extend(Delete::modes(object).iter().map(|how| {
        let icon = match how {
            Delete::Normal => "delete",
            Delete::Force => "delete_forever",
            Delete::Finalize => "delete_sweep",
        };
        item(icon, how.title(), Action::Delete(*how))
    }));
    items.push(item("edit", "Edit", Action::Edit));
    items
}

/// Why a debug container cannot start in this pod.
pub fn debug_problem(pod: &Value) -> Option<&'static str> {
    if pod.has("/metadata/deletionTimestamp") || ["Succeeded", "Failed"].contains(&pod.str("/status/phase")) {
        return Some("This pod is terminating or has finished.");
    }
    if pod.has("/metadata/annotations/kubernetes.io~1config.mirror") {
        return Some("Static pods do not support ephemeral containers.");
    }
    if pod.str("/spec/nodeName").is_empty() {
        return Some("The pod must be scheduled on a node before debugging.");
    }
    (pod.str("/spec/os/name") == "windows").then_some("Debug containers currently support Linux pods only.")
}

fn owned<const N: usize>(args: [&str; N]) -> Vec<String> {
    args.map(ToOwned::to_owned).into()
}

/// The shell tells its process id in the title of the terminal, so that `hang_up` can end it later.
/// `command -v` comes first, because a failed `exec` would end the script.
/// shortcut: Linux containers only, add PowerShell when somebody has Windows nodes
const SHELL: &str = r#"printf '\033]0;rens-shell-pid=%s\007' "$$"; command -v bash >/dev/null 2>&1 && exec bash; command -v ash >/dev/null 2>&1 && exec ash; exec sh"#;

pub fn shell(namespace: &str, pod: &str, container: &str) -> Vec<String> {
    owned(["exec", "-i", "-t", "-n", namespace, pod, "-c", container, "--", "sh", "-c", SHELL])
}

pub fn attach(namespace: &str, pod: &str, container: &str) -> Vec<String> {
    owned(["attach", "-i", "-t", "-n", namespace, pod, "-c", container])
}

pub fn drain(node: &str) -> Vec<String> {
    owned(["drain", node, "--delete-emptydir-data", "--ignore-daemonsets", "--force"])
}

/// The process id from the title that `shell` sets.
pub fn shell_pid(title: &str) -> Option<u32> {
    title.strip_prefix("rens-shell-pid=")?.parse().ok()
}

/// Ends a shell in a container. The container keeps it when only the connection closes.
pub fn hang_up(namespace: &str, pod: &str, container: &str, pid: u32) -> Vec<String> {
    let pid = pid.to_string();
    owned(["exec", "-n", namespace, pod, "-c", container, "--", "sh", "-c", "kill -HUP \"$1\"", "sh", &pid])
}

pub const PROFILES: [&str; 7] = ["", "general", "baseline", "restricted", "netadmin", "sysadmin", "legacy"];

/// A debug container as the dialog describes it.
#[derive(Clone, Debug, Default)]
pub struct Debug {
    pub name: String,
    pub image: String,
    pub target: String,
    /// Empty: the default of kubectl.
    pub profile: String,
    /// A part of a container spec, such as `env`. `Null` for none.
    pub custom: Value,
}

/// `custom` is a file with the part of the spec. The variables are in it and not in the arguments, because `ps` shows those.
pub(crate) fn debug(namespace: &str, pod: &str, debug: &Debug, custom: Option<&str>) -> Vec<String> {
    let mut args = owned(["debug", "--namespace", namespace, pod]);
    args.extend([format!("--container={}", debug.name), format!("--image={}", debug.image), format!("--target={}", debug.target)]);
    if !debug.profile.is_empty() {
        args.push(format!("--profile={}", debug.profile));
    }
    args.extend(custom.map(|file| format!("--custom={file}")));
    args.extend(owned(["--stdin", "--tty", "--attach=false", "--quiet"]));
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn titles(object: &Value) -> Vec<&'static str> {
        items(object).iter().map(|i| i.title).collect()
    }

    #[test]
    fn menus() {
        assert_eq!(titles(&json!({"kind": "ConfigMap"})), ["Delete", "Edit"]);
        assert_eq!(titles(&json!({"kind": "Node", "spec": {"unschedulable": true}})), ["Shell", "Uncordon", "Drain", "Delete", "Edit"]);
        assert_eq!(titles(&json!({"kind": "CronJob", "spec": {"suspend": false}})), ["Trigger", "Suspend", "Delete", "Edit"]);
        assert_eq!(titles(&json!({"kind": "Job", "spec": {"suspend": true}})), ["Logs", "Resume", "Delete", "Edit"]);
        assert_eq!(titles(&json!({"kind": "Pod", "spec": "?", "status": []})), ["Debug", "Delete", "Force Delete", "Edit"]);
        assert_eq!(titles(&Value::Null), ["Delete", "Edit"]);
    }

    #[test]
    fn containers_of_a_pod() {
        let pod = json!({
            "kind": "Pod",
            "metadata": {"annotations": {"kubectl.kubernetes.io/default-container": "b"}},
            "spec": {"containers": [{"name": "a"}, {"name": "b"}], "initContainers": [{"name": "i"}]},
            "status": {"phase": "Running", "containerStatuses": [{"name": "a", "state": {"running": {}}}, {"name": "b", "state": {"waiting": {}}}]},
        });
        let items = items(&pod);
        let of = |title: &str| {
            let item = items.iter().find(|i| i.title == title).unwrap();
            (item.action.clone(), item.containers.iter().map(|c| c.0.as_str()).collect::<Vec<_>>())
        };
        // Only a running container has a shell.
        assert_eq!(of("Shell"), (Action::Shell("a".into()), vec!["a (default)"]));
        assert_eq!(of("Logs"), (Action::Logs(Some("b".into())), vec!["a", "b (default)", "i"]));
    }

    #[test]
    fn kubectl_does_not_read_the_cluster() {
        use crate::cli::is_allowed;
        let all = [shell("n", "p", "c"), attach("n", "p", "c"), drain("n"), hang_up("n", "p", "c", 1), debug("n", "p", &Debug::default(), None)];
        assert!(all.iter().all(|args| is_allowed(args)));
        assert!(!is_allowed(&["get", "pods"]) && !is_allowed(&[""; 0]));
    }

    #[test]
    fn a_shell_tells_its_pid() {
        assert_eq!(shell_pid("rens-shell-pid=42"), Some(42));
        for title in ["rens-shell-pid=-1", "rens-shell-pid=1; rm", "bash", ""] {
            assert_eq!(shell_pid(title), None, "{title}");
        }
    }
}
