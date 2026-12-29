//! One description for each kind of resource: where it is, which columns it has and how a row is made of an object.

pub mod cells;
mod columns;
pub(crate) mod gateway;

use std::borrow::Cow;
use std::sync::{Arc, LazyLock};

use kube_core::ApiResource;
use serde_json::Value;

use crate::json::{self, Json};
use crate::model::{Cell, Row};

#[derive(Clone, Debug, PartialEq)]
pub struct Column {
    pub id: Cow<'static, str>,
    pub title: Cow<'static, str>,
    /// Share of the width that is left. 0 is a narrow column for an icon.
    pub grow: f32,
    pub sortable: bool,
    /// Hidden until the user shows it.
    pub hidden: bool,
    pub right: bool,
}

pub(crate) const fn col(id: &'static str, title: &'static str, grow: f32) -> Column {
    Column { id: Cow::Borrowed(id), title: Cow::Borrowed(title), grow, sortable: true, hidden: false, right: false }
}

impl Column {
    pub(crate) const fn fixed_order(mut self) -> Self {
        self.sortable = false;
        self
    }

    const fn hidden(mut self) -> Self {
        self.hidden = true;
        self
    }

    pub(crate) const fn right(mut self) -> Self {
        self.right = true;
        self
    }
}

/// A group of the sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Menu {
    Top,
    Workloads,
    Config,
    Network,
    Gateway,
    Storage,
    Helm,
    Access,
    Custom,
}

#[derive(Clone)]
enum Cells {
    Built(fn(&Value) -> Vec<Cell>),
    /// JSON paths of the printer columns of a CRD.
    Printer(Vec<String>),
}

#[derive(Clone)]
pub struct Kind {
    pub api: ApiResource,
    pub namespaced: bool,
    /// The name of the list in the settings, the same as in Freelens.
    pub table: Cow<'static, str>,
    pub title: Cow<'static, str>,
    pub menu: Menu,
    pub columns: Cow<'static, [Column]>,
    cells: Cells,
    /// Columns that search looks in, besides the name, namespace, uid and labels.
    search: &'static [&'static str],
}

impl std::fmt::Debug for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Kind({}/{})", self.api.api_version, self.api.kind)
    }
}

impl PartialEq for Kind {
    fn eq(&self, other: &Self) -> bool {
        self.api == other.api
    }
}

impl Kind {
    /// The kind a CRD defines, or `None` when the CRD serves no version.
    pub fn custom(crd: &Value) -> Option<Self> {
        let version = preferred_version(crd)?;
        let name = version.str("/name");
        let group = crd.str("/spec/group");
        let namespaced = crd.str("/spec/scope") == "Namespaced";
        let printer: Vec<_> = version
            .list("/additionalPrinterColumns")
            .iter()
            .filter(|c| !c.str("/name").eq_ignore_ascii_case("age"))
            .collect();
        let mut columns = vec![col("name", "Name", 1.)];
        if namespaced {
            columns.push(col("namespace", "Namespace", 1.));
        }
        columns.extend(printer.iter().map(|c| Column {
            id: c.str("/name").to_lowercase().replace(' ', "-").into(),
            title: c.str("/name").to_owned().into(),
            hidden: c.int("/priority") > 0,
            ..col("", "", 1.)
        }));
        columns.push(col("age", "Age", 0.4));
        let kind = crd.str("/spec/names/kind");
        Some(Self {
            api: ApiResource {
                group: group.into(),
                version: name.into(),
                api_version: format!("{group}/{name}"),
                kind: kind.into(),
                plural: crd.str("/spec/names/plural").into(),
            },
            namespaced,
            table: format!("crd_{}", crd.str("/metadata/name")).into(),
            title: kind.to_owned().into(),
            menu: Menu::Custom,
            columns: columns.into(),
            cells: Cells::Printer(printer.iter().map(|c| c.str("/jsonPath").to_owned()).collect()),
            search: &[],
        })
    }

    /// A custom resource whose CRD the user may not read.
    pub fn custom_without_crd(api: ApiResource, namespaced: bool) -> Self {
        let mut columns = vec![col("name", "Name", 1.), col("status", "Status", 0.6), col("age", "Age", 0.4)];
        if namespaced {
            columns.insert(1, col("namespace", "Namespace", 1.));
        }
        Self {
            table: format!("crd_{}.{}", api.plural, api.group).into(),
            title: api.kind.clone().into(),
            api,
            namespaced,
            menu: Menu::Custom,
            columns: columns.into(),
            cells: Cells::Built(cells::unknown),
            search: &[],
        }
    }

    /// The same kind at the version that a cluster serves.
    pub fn with_api(&self, api: ApiResource) -> Self {
        Self { api, ..self.clone() }
    }

    pub fn row(&self, object: &Value) -> Row {
        let name: Arc<str> = object.str("/metadata/name").into();
        let namespace: Option<Arc<str>> =
            object.at("/metadata/namespace").as_str().filter(|n| !n.is_empty()).map(Into::into);
        let created = object.time("/metadata/creationTimestamp").map_or(Cell::Empty, Cell::Age);
        let mut own = match &self.cells {
            Cells::Built(cells) => cells(object),
            Cells::Printer(paths) => paths.iter().map(|p| Cell::text(json::printer_column(object, p))).collect(),
        }
        .into_iter();
        // The name, namespace and age are the same in all kinds. The rest comes from `own` in order.
        let cells: Box<[Cell]> = self
            .columns
            .iter()
            .map(|c| match &*c.id {
                "name" => Cell::Text(name.clone()),
                "namespace" => namespace.clone().map_or(Cell::Empty, Cell::Namespace),
                "age" => created.clone(),
                _ => own.next().unwrap_or_default(),
            })
            .collect();
        let mut search: Vec<String> = self
            .columns
            .iter()
            .zip(&cells)
            .filter(|(c, _)| self.search.contains(&&*c.id))
            .map(|(_, cell)| cell.plain().to_lowercase())
            .collect();
        if self.api.kind == "Service" {
            search.extend(object.labels("/spec/selector").into_iter().map(|l| l.to_lowercase()));
        }
        Row {
            uid: object.str("/metadata/uid").into(),
            name,
            namespace,
            cells,
            labels: object.labels("/metadata/labels").into_iter().map(Into::into).collect(),
            owners: object.list("/metadata/ownerReferences").iter().map(|o| o.str("/uid").into()).collect(),
            claims: if self.api.kind == "Pod" {
                pod_claims(object)
            } else if self.api.group == gateway::GROUP {
                gateway::parents(object).map(|p| gateway::Reference::new(object, p, gateway::PARENT).key().into()).collect()
            } else {
                Box::default()
            },
            search: search.join(" ").into(),
        }
    }

    pub fn column(&self, id: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.id == id)
    }
}

/// Names of the persistent volume claims that a pod mounts.
pub(crate) fn pod_claims(pod: &Value) -> Box<[Arc<str>]> {
    pod.list("/spec/volumes").iter().filter_map(|v| v.at("/persistentVolumeClaim/claimName").as_str().map(Into::into)).collect()
}

/// The served storage version, or the served version of the highest priority.
pub fn preferred_version(crd: &Value) -> Option<&Value> {
    let versions = crd.list("/spec/versions");
    let served = || versions.iter().filter(|v| v.flag("/served"));
    served()
        .find(|v| v.flag("/storage"))
        .or_else(|| served().max_by_key(|v| kube_core::Version::parse(v.str("/name")).priority()))
}

/// Every kind with its own list, in the order of the sidebar.
pub static KINDS: LazyLock<Vec<Arc<Kind>>> = LazyLock::new(|| {
    use Menu::{Access, Config, Custom, Gateway, Network, Storage, Top, Workloads};
    use {cells as p, columns as c, gateway as g};
    let kind = |menu,
                (group, version, kind, plural): (&str, &str, &str, &str),
                namespaced,
                table: &'static str,
                title: &'static str,
                columns: &'static [Column],
                cells: fn(&Value) -> Vec<Cell>,
                search| {
        Arc::new(Kind {
            api: ApiResource {
                group: group.into(),
                version: version.into(),
                api_version: if group.is_empty() { version.into() } else { format!("{group}/{version}") },
                kind: kind.into(),
                plural: plural.into(),
            },
            namespaced,
            table: table.into(),
            title: title.into(),
            menu,
            columns: columns.into(),
            cells: Cells::Built(cells),
            search,
        })
    };
    let (apps, batch, admission) = ("apps", "batch", "admissionregistration.k8s.io");
    let (net, storage, rbac) = ("networking.k8s.io", "storage.k8s.io", "rbac.authorization.k8s.io");
    vec![
        kind(Top, ("", "v1", "Node", "nodes"), false, "nodes", "Nodes", c::NODES, p::node, &["roles", "version", "kernelVersion", "condition", "internalIp", "instanceType", "nodeGroup", "capacityType"]),
        kind(Workloads, ("", "v1", "Pod", "pods"), true, "workloads_pods", "Pods", c::PODS, p::pod, &["status", "ip", "node", "ports"]),
        kind(Workloads, (apps, "v1", "Deployment", "deployments"), true, "workload_deployments", "Deployments", c::DEPLOYMENTS, p::deployment, &["condition"]),
        kind(Workloads, (apps, "v1", "DaemonSet", "daemonsets"), true, "workload_daemonsets", "Daemon Sets", c::DAEMONSETS, p::daemon_set, &[]),
        kind(Workloads, (apps, "v1", "StatefulSet", "statefulsets"), true, "workload_statefulsets", "Stateful Sets", c::STATEFULSETS, p::stateful_set, &[]),
        kind(Workloads, (apps, "v1", "ReplicaSet", "replicasets"), true, "workload_replicasets", "Replica Sets", c::REPLICASETS, p::replica_set, &[]),
        kind(Workloads, ("", "v1", "ReplicationController", "replicationcontrollers"), true, "workload_replication_controllers", "Replication Controllers", c::REPLICATION_CONTROLLERS, p::replication_controller, &["selector"]),
        kind(Workloads, (batch, "v1", "Job", "jobs"), true, "workload_jobs", "Jobs", c::JOBS, p::job, &[]),
        kind(Workloads, (batch, "v1", "CronJob", "cronjobs"), true, "workload_cronjobs", "Cron Jobs", c::CRONJOBS, p::cron_job, &["schedule"]),
        kind(Config, ("", "v1", "ConfigMap", "configmaps"), true, "configuration_configmaps", "Config Maps", c::CONFIG_MAPS, p::config_map, &["keys"]),
        kind(Config, ("", "v1", "Secret", "secrets"), true, "configuration_secrets", "Secrets", c::SECRETS, p::secret, &["keys"]),
        kind(Config, ("", "v1", "ResourceQuota", "resourcequotas"), true, "configuration_quotas", "Resource Quotas", c::QUOTAS, p::none, &[]),
        kind(Config, ("", "v1", "LimitRange", "limitranges"), true, "configuration_limitranges", "Limit Ranges", c::LIMIT_RANGES, p::none, &[]),
        kind(Config, ("autoscaling", "v2", "HorizontalPodAutoscaler", "horizontalpodautoscalers"), true, "configuration_hpa", "Horizontal Pod Autoscalers", c::HPAS, p::hpa, &[]),
        kind(Config, ("autoscaling.k8s.io", "v1", "VerticalPodAutoscaler", "verticalpodautoscalers"), true, "configuration_vpa", "Vertical Pod Autoscalers", c::VPAS, p::vpa, &[]),
        kind(Config, ("policy", "v1", "PodDisruptionBudget", "poddisruptionbudgets"), true, "configuration_distribution_budgets", "Pod Disruption Budgets", c::PDBS, p::pdb, &[]),
        kind(Config, ("scheduling.k8s.io", "v1", "PriorityClass", "priorityclasses"), false, "configuration_priority_classes", "Priority Classes", c::PRIORITY_CLASSES, p::priority_class, &[]),
        kind(Config, ("node.k8s.io", "v1", "RuntimeClass", "runtimeclasses"), false, "configuration_runtime_classes", "Runtime Classes", c::RUNTIME_CLASSES, p::runtime_class, &[]),
        kind(Config, ("coordination.k8s.io", "v1", "Lease", "leases"), true, "configuration_leases", "Leases", c::LEASES, p::lease, &[]),
        kind(Config, (admission, "v1", "MutatingWebhookConfiguration", "mutatingwebhookconfigurations"), false, "config_mutating_webhook_configurations", "Mutating Webhook Configs", c::WEBHOOKS, p::webhooks, &[]),
        kind(Config, (admission, "v1", "ValidatingWebhookConfiguration", "validatingwebhookconfigurations"), false, "config_validating_webhook_configurations", "Validating Webhook Configs", c::WEBHOOKS, p::webhooks, &[]),
        kind(Config, (admission, "v1", "ValidatingAdmissionPolicy", "validatingadmissionpolicies"), false, "config_validating_admission_policies", "Validating Admission Policies", c::VALIDATING_POLICIES, p::validating_policy, &[]),
        kind(Config, (admission, "v1", "ValidatingAdmissionPolicyBinding", "validatingadmissionpolicybindings"), false, "config_validating_admission_policy_bindings", "Validating Admission Policy Bindings", c::VALIDATING_BINDINGS, p::validating_binding, &[]),
        kind(Config, (admission, "v1", "MutatingAdmissionPolicy", "mutatingadmissionpolicies"), false, "config_mutating_admission_policies", "Mutating Admission Policies", c::MUTATING_POLICIES, p::mutating_policy, &[]),
        kind(Config, (admission, "v1", "MutatingAdmissionPolicyBinding", "mutatingadmissionpolicybindings"), false, "config_mutating_admission_policy_bindings", "Mutating Admission Policy Bindings", c::MUTATING_BINDINGS, p::mutating_binding, &[]),
        kind(Network, ("", "v1", "Service", "services"), true, "network_services", "Services", c::SERVICES, p::service, &["port"]),
        kind(Network, ("discovery.k8s.io", "v1", "EndpointSlice", "endpointslices"), true, "network_endpoint_slices", "Endpoint Slices", c::ENDPOINT_SLICES, p::endpoint_slice, &[]),
        kind(Network, ("", "v1", "Endpoints", "endpoints"), true, "network_endpoints", "Endpoints", c::ENDPOINTS, p::endpoints, &[]),
        kind(Network, (net, "v1", "Ingress", "ingresses"), true, "network_ingresses", "Ingresses", c::INGRESSES, p::ingress, &["ingress-class"]),
        kind(Network, (net, "v1", "IngressClass", "ingressclasses"), false, "network_ingress_classess", "Ingress Classes", c::INGRESS_CLASSES, p::ingress_class, &["controller", "apiGroup", "scope", "kind"]),
        kind(Network, (net, "v1", "NetworkPolicy", "networkpolicies"), true, "network_policies", "Network Policies", c::NETWORK_POLICIES, p::network_policy, &[]),
        kind(Gateway, (g::GROUP, "v1", "Gateway", "gateways"), true, "gateway_gateways", "Gateways", c::GATEWAYS, g::gateway, &["class", "addresses", "status"]),
        kind(Gateway, (g::GROUP, "v1", "GatewayClass", "gatewayclasses"), false, "gateway_classes", "Gateway Classes", c::GATEWAY_CLASSES, g::class, &["controller", "status"]),
        kind(Gateway, (g::GROUP, "v1", "ListenerSet", "listenersets"), true, "gateway_listener_sets", "Listener Sets", c::LISTENER_SETS, g::listener_set, &["parents", "status"]),
        kind(Gateway, (g::GROUP, "v1", "HTTPRoute", "httproutes"), true, "gateway_http_routes", "HTTP Routes", c::ROUTES, g::route, &["hostnames", "parents", "backends", "status"]),
        kind(Gateway, (g::GROUP, "v1", "GRPCRoute", "grpcroutes"), true, "gateway_grpc_routes", "GRPC Routes", c::ROUTES, g::route, &["hostnames", "parents", "backends", "status"]),
        kind(Gateway, (g::GROUP, "v1", "TLSRoute", "tlsroutes"), true, "gateway_tls_routes", "TLS Routes", c::ROUTES, g::route, &["hostnames", "parents", "backends", "status"]),
        kind(Gateway, (g::GROUP, "v1", "TCPRoute", "tcproutes"), true, "gateway_tcp_routes", "TCP Routes", c::PORT_ROUTES, g::port_route, &["parents", "backends", "status"]),
        kind(Gateway, (g::GROUP, "v1", "UDPRoute", "udproutes"), true, "gateway_udp_routes", "UDP Routes", c::PORT_ROUTES, g::port_route, &["parents", "backends", "status"]),
        kind(Gateway, (g::GROUP, "v1", "BackendTLSPolicy", "backendtlspolicies"), true, "gateway_backend_tls_policies", "Backend TLS Policies", c::BACKEND_TLS_POLICIES, g::backend_tls_policy, &["targets", "hostname", "status"]),
        kind(Gateway, (g::GROUP, "v1", "ReferenceGrant", "referencegrants"), true, "gateway_reference_grants", "Reference Grants", c::REFERENCE_GRANTS, g::reference_grant, &["from", "to"]),
        kind(Storage, ("", "v1", "PersistentVolumeClaim", "persistentvolumeclaims"), true, "storage_volume_claims", "Persistent Volume Claims", c::PVCS, p::pvc, &[]),
        kind(Storage, ("", "v1", "PersistentVolume", "persistentvolumes"), false, "storage_volumes", "Persistent Volumes", c::PVS, p::pv, &["claim"]),
        kind(Storage, (storage, "v1", "StorageClass", "storageclasses"), false, "storage_classes", "Storage Classes", c::STORAGE_CLASSES, p::storage_class, &["provision"]),
        kind(Storage, (storage, "v1", "VolumeAttachment", "volumeattachments"), false, "storage_volume_attachments", "Volume Attachments", c::VOLUME_ATTACHMENTS, p::volume_attachment, &["attacher", "node", "persistent-volume"]),
        kind(Top, ("", "v1", "Namespace", "namespaces"), false, "namespaces", "Namespaces", c::NAMESPACES, p::namespace, &["status"]),
        kind(Top, ("", "v1", "Event", "events"), true, "events", "Events", c::EVENTS, p::event, &["type", "reason", "message", "object", "source"]),
        kind(Access, ("", "v1", "ServiceAccount", "serviceaccounts"), true, "access_service_accounts", "Service Accounts", c::NAMESPACED_NAME_AGE, p::none, &[]),
        kind(Access, (rbac, "v1", "ClusterRole", "clusterroles"), false, "access_cluster_roles", "Cluster Roles", c::NAME_AGE, p::none, &[]),
        kind(Access, (rbac, "v1", "Role", "roles"), true, "access_roles", "Roles", c::NAMESPACED_NAME_AGE, p::none, &[]),
        kind(Access, (rbac, "v1", "ClusterRoleBinding", "clusterrolebindings"), false, "access_cluster_role_bindings", "Cluster Role Bindings", c::CLUSTER_ROLE_BINDINGS, p::role_binding, &["bindings"]),
        kind(Access, (rbac, "v1", "RoleBinding", "rolebindings"), true, "access_role_bindings", "Role Bindings", c::ROLE_BINDINGS, p::role_binding, &["bindings"]),
        kind(Access, ("policy", "v1beta1", "PodSecurityPolicy", "podsecuritypolicies"), false, "access_pod_security_policies", "Pod Security Policies", c::PSPS, p::psp, &["volumes"]),
        kind(Access, ("certificates.k8s.io", "v1", "CertificateSigningRequest", "certificatesigningrequests"), false, "access_certificate_signing_requests", "Certificate Signing Requests", c::CSRS, p::csr, &["signer", "requestor", "state"]),
        kind(Custom, ("apiextensions.k8s.io", "v1", "CustomResourceDefinition", "customresourcedefinitions"), false, "crd", "Definitions", c::CRDS, p::crd, &["kind", "group", "version", "scope"]),
    ]
});

/// A built-in kind by its name and API group.
pub fn find(group: &str, kind: &str) -> Option<&'static Arc<Kind>> {
    KINDS.iter().find(|k| k.api.kind == kind && k.api.group == group)
}

/// The API group of an `apiVersion`.
pub fn group_of(api_version: &str) -> &str {
    api_version.split_once('/').map_or("", |(group, _)| group)
}

#[cfg(test)]
mod tests;
