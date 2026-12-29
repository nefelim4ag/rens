use serde_json::Value;

use super::{all, badge_list, field, filled, if_filled, lines, linked, tip, words};
use crate::details::{Detail, Part, annotations, item, plain, yaml};
use crate::json::{Json, text};
use crate::kinds::cells;

const KINDS: [&str; 31] = [
    "awsElasticBlockStore", "azureDisk", "azureFile", "cephfs", "cinder", "configMap", "csi", "downwardAPI", "emptyDir", "ephemeral", "fc",
    "flexVolume", "flocker", "gcePersistentDisk", "gitRepo", "glusterfs", "hostPath", "image", "iscsi", "local", "nfs", "persistentVolumeClaim",
    "photonPersistentDisk", "portworxVolume", "projected", "quobyte", "rbd", "scaleIO", "secret", "storageos", "vsphereVolume",
];

pub fn of(pod: &Value) -> Vec<Detail> {
    let volumes = pod.list("/spec/volumes");
    let mut out = Vec::new();
    if !volumes.is_empty() {
        out.push(Detail::Title("Volumes".into()));
    }
    for volume in volumes {
        let name = volume.str("/name");
        out.push(Detail::Subtitle(name.into(), None));
        match KINDS.iter().find_map(|kind| volume.get(*kind).filter(|v| filled(v)).map(|v| (*kind, v))) {
            Some((kind, source)) => {
                let deprecated = if matches!(kind, "flocker" | "gitRepo" | "quobyte" | "storageos") { " (deprecated)" } else { "" };
                out.push(item("Kind", plain(format!("{kind}{deprecated}"))));
                out.extend(fields(pod, name, kind, source));
            }
            None => out.push(item("", plain("Error! Unknown pod volume kind"))),
        }
    }
    out
}

fn mode(value: &Value) -> Option<String> {
    value.as_i64().map(|mode| format!("0o{mode:o}"))
}

fn fields(pod: &Value, volume: &str, kind: &str, v: &Value) -> Vec<Detail> {
    let own = pod.str("/metadata/namespace");
    let or = |name: &'static str, path: &str, default: &str| {
        let value = v.at(path);
        item(name, plain(if value.is_null() { default.into() } else { text(value) }))
    };
    let or_if_empty = |name: &'static str, path: &str, default: &str| item(name, plain(if filled(v.at(path)) { v.str(path) } else { default }));
    let get = |name: &'static str, path: &str| field(name, v, path);
    let read_only = |name: &'static str| item(name, plain(v.flag("/readOnly").to_string()));
    let list = |name: &'static str, items: Vec<String>| item(name, lines(items.into_iter().map(plain)));
    let to = |name: &'static str, kind: &str, path: &str| item(name, linked("v1", kind, Some(own), v.str(path)));
    let secret = |name: &'static str, path: &str| {
        let reference = v.at(path);
        let namespace = reference.at("/namespace").as_str().unwrap_or(own);
        filled(reference).then(|| item(name, linked("v1", "Secret", Some(namespace), reference.str("/name"))))
    };
    let fs = || or("Filesystem Type", "/fsType", "ext4");
    match kind {
        "awsElasticBlockStore" | "cinder" => vec![get("Volume ID", "/volumeID"), fs()],
        "azureDisk" => {
            let managed = v.str("/kind") == "Managed";
            vec![
                get(if managed { "Disk Name" } else { "VHD blob Name" }, "/diskName"),
                get(if managed { "Resource ID" } else { "Disk URI" }, "/diskURI"),
                or("Kind", "/kind", "Shared"),
                or("Caching Mode", "/cachingMode", "None"),
                fs(),
                read_only("Readonly"),
            ]
        }
        "azureFile" => vec![
            get("Secret Name", "/secretName"),
            get("Share Name", "/shareName"),
            or("Namespace of Secret", "/secretNamespace", "default"),
            read_only("Readonly"),
        ],
        "cephfs" => vec![
            list("Monitors", v.texts("/monitors")),
            or("Mount Path", "/path", "/"),
            or("Username", "/user", "admin"),
            secret("Secret", "/secretRef").unwrap_or_else(|| or("Secret Filepath", "/secretFile", "/etc/ceph/user.secret")),
            read_only("Readonly"),
        ],
        "configMap" => vec![to("Name", "ConfigMap", "/name")],
        "csi" => {
            let mut out = vec![get("Driver", "/driver"), read_only("ReadOnly"), fs()];
            out.extend(secret("Controller Publish Secret", "/controllerPublishSecretRef"));
            out.extend(secret("Controller Expand Secret", "/controllerExpandSecretRef"));
            out.extend(secret("Node Publish Secret", "/nodePublishSecretRef"));
            out.extend(secret("Node Stage Secret", "/nodeStageSecretRef"));
            out.extend(v.pairs("/volumeAttributes").map(|(key, value)| Detail::Item(key.clone().into(), words(text(value)))));
            out
        }
        "downwardAPI" => vec![list("Items", all(v, "/items", "/path"))],
        "emptyDir" => {
            let mut out = vec![or_if_empty("Medium", "/medium", "<node's default medium>")];
            out.extend(if_filled("Size Limit", v, "/sizeLimit"));
            out
        }
        "ephemeral" => {
            let template = v.at("/volumeClaimTemplate");
            let mut out = vec![item("PVC Template Name", plain(format!("{}-{volume}", pod.str("/metadata/name"))))];
            out.extend(badge_list("Template Labels", template.labels("/metadata/labels")));
            out.extend(annotations("Template Annotations", template.labels("/metadata/annotations")));
            out.push(Detail::Code("Template PVC Spec".into(), yaml(template.at("/spec")), "yaml"));
            out
        }
        "fc" => vec![list("Target World Wide Names", v.texts("/targetWWNs")), get("Logical Unit Number", "/lun"), fs(), read_only("Readonly")],
        "flexVolume" => {
            let mut out = vec![get("Driver", "/driver"), or_if_empty("Filesystem Type", "/fsType", "-- system default --")];
            out.extend(secret("Secret", "/secretRef"));
            out.push(read_only("Readonly"));
            out.extend(v.pairs("/options").map(|(key, value)| Detail::Item(format!("Option: {key}").into(), words(text(value)))));
            out
        }
        "flocker" => vec![get("Dataset Name", "/datasetName")],
        "gcePersistentDisk" => vec![get("Persistent Disk Name", "/pdName"), fs()],
        "gitRepo" => vec![get("Repository URL", "/repository"), get("Commit Hash", "/revision")],
        "glusterfs" => vec![get("Endpoints object name", "/endpoints"), get("Glusterfs volume name", "/path"), read_only("Readonly Mountpoint")],
        "hostPath" => vec![get("Node's Host Filesystem Path", "/path"), or_if_empty("Check Behaviour", "/type", "-- none --")],
        "image" => {
            let digest = cells::container_statuses(pod)
                .flat_map(|s| s.list("/volumeMounts"))
                .filter(|m| m.str("/name") == volume)
                .map(|m| m.str("/volumeStatus/image/imageRef"))
                .find(|digest| !digest.is_empty())
                .unwrap_or_default();
            let reference = v.str("/reference");
            let mut out = vec![item("OCI Reference", if reference.is_empty() { Vec::new() } else { vec![tip(reference, digest)] })];
            out.extend(if_filled("Pull Policy", v, "/pullPolicy"));
            out
        }
        "iscsi" => {
            let mut out = vec![
                get("Target Address", "/targetPortal"),
                get("iSCSI qualified name", "/iqn"),
                get("Logical Unit Number", "/lun"),
                fs(),
                read_only("Readonly"),
            ];
            out.extend(if_filled("CHAP Discovery Authentication", v, "/chapAuthDiscovery"));
            out.extend(if_filled("CHAP Session Authentication", v, "/chapAuthSession"));
            out.extend(if_filled("CHAP Secret", v, "/secretRef/name"));
            out
        }
        "local" => vec![get("Path", "/path")],
        "nfs" => vec![get("Server", "/server"), get("Path", "/path"), read_only("Readonly")],
        "persistentVolumeClaim" => vec![to("Name", "PersistentVolumeClaim", "/claimName")],
        "photonPersistentDisk" => vec![get("Persistent Disk ID", "/pdID"), fs()],
        "portworxVolume" => vec![get("Volume ID", "/volumeID"), fs(), read_only("Readonly")],
        "projected" => {
            let mut out: Vec<_> = mode(v.at("/defaultMode")).map(|m| item("Default Mount Mode", plain(m))).into_iter().collect();
            out.extend(v.list("/sources").iter().flat_map(|source| projected(own, source)));
            out
        }
        "quobyte" => {
            let mut out = vec![get("Registry", "/registry"), get("Volume", "/volume"), read_only("Readonly"), or("User", "/user", "serviceaccount")];
            out.push(or("Group", "/group", "-- no group --"));
            out.extend(if_filled("Tenant", v, "/tenant"));
            out
        }
        "rbd" => vec![
            list("Ceph Monitors", v.texts("/monitors")),
            get("Image", "/image"),
            fs(),
            or("Pool", "/pool", "rbd"),
            or("User", "/user", "admin"),
            secret("Authentication Secret", "/secretRef").unwrap_or_else(|| or("Keyright Path", "/keyring", "/etc/ceph/keyright")),
            read_only("Readonly"),
        ],
        "scaleIO" => {
            let mut out = vec![get("Gateway", "/gateway"), get("System", "/system")];
            out.extend(secret("Name", "/secretRef"));
            out.push(item("SSL Enabled", plain(v.flag("/sslEnabled").to_string())));
            out.extend(if_filled("Protection Domain Name", v, "/protectionDomain"));
            out.extend(if_filled("Storage Pool", v, "/storagePool"));
            out.push(or("Storage Mode", "/storageMode", "ThinProvisioned"));
            out.push(get("Volume Name", "/volumeName"));
            out.push(or("Filesystem Type", "/fsType", "xfs"));
            out.push(read_only("Readonly"));
            out
        }
        "secret" => {
            let mut out = vec![to("Name", "Secret", "/secretName")];
            let items = all(v, "/items", "/key");
            if !items.is_empty() {
                out.push(list("Items", items));
            }
            out.push(item("Default File Mode", plain(mode(v.at("/defaultMode")).unwrap_or_else(|| "0o644".into()))));
            out.push(item("Optional", plain(v.flag("/optional").to_string())));
            out
        }
        "storageos" => {
            let (name, namespace) = (v.str("/volumeName"), v.str("/volumeNamespace"));
            let mut out = vec![get("Volume Name", "/volumeName")];
            let shown = match namespace {
                "" => own,
                namespace if namespace == name => "- no default behaviour -",
                namespace => namespace,
            };
            if namespace != "default" {
                out.push(item("Volume Namespace", plain(shown)));
            }
            out.extend([or("Filesystem type", "/fsType", "ext4"), read_only("Readonly")]);
            out.extend(secret("Secret", "/secretRef"));
            out
        }
        "vsphereVolume" => {
            let mut out = vec![get("Virtual Machine Disk Volume", "/volumePath"), or("Filesystem type", "/fsType", "ext4")];
            out.extend(if_filled("Storage Policy Based Management Profile Name", v, "/storagePolicyName"));
            out.extend(if_filled("Storage Policy Based Management Profile ID", v, "/storagePolicyID"));
            out
        }
        _ => Vec::new(),
    }
}

/// One source of a projected volume.
fn projected(namespace: &str, source: &Value) -> Vec<Detail> {
    let mut out = Vec::new();
    let title = |name: &str| Detail::Subtitle(name.into(), None);
    let items = |of: &Value| -> Vec<Part> {
        lines(of.list("/items").iter().map(|i| {
            let mode = mode(i.at("/mode")).map(|m| format!(" ({m})")).unwrap_or_default();
            plain(format!("{}⇢{}{mode}", i.str("/key"), i.str("/path")))
        }))
    };
    for (path, name, kind) in [("/secret", "Secret", "Secret"), ("/configMap", "Config Map", "ConfigMap")] {
        let from = source.at(path);
        if filled(from) {
            out.extend([title(name), item("Name", linked("v1", kind, Some(namespace), from.str("/name"))), item("Items", items(from))]);
        }
    }
    let downward = source.at("/downwardAPI");
    if filled(downward) {
        out.extend([title("Downward API"), item("Items", lines(all(downward, "/items", "/path").into_iter().map(plain)))]);
    }
    let token = source.at("/serviceAccountToken");
    if filled(token) {
        out.push(title("Service Account Token"));
        out.extend(if_filled("Audience", token, "/audience"));
        out.push(item("Expiration", plain(format!("{}s", token.at("/expirationSeconds").as_i64().unwrap_or(3600)))));
        out.push(field("Path", token, "/path"));
    }
    out
}
