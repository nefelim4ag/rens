use serde_json::Value;

use super::{
    badge_list, conditions, field, filled, if_filled, lines, linked, namespace, pair, pod_columns, requirements, start_case, time_field, tip, words, yes_no,
};
use crate::details::{Detail, Part, Related, badges, item, plain};
use crate::json::{Json, text};
use crate::model::Tone;

fn or_dash(object: &Value, path: &str) -> String {
    if filled(object.at(path)) { text(object.at(path)) } else { "-".into() }
}

fn class_link(object: &Value) -> Detail {
    item("Storage Class Name", linked("storage.k8s.io/v1", "StorageClass", None, object.str("/spec/storageClassName")))
}

fn map_fields(map: &Value) -> impl Iterator<Item = Detail> {
    map.pairs("").map(|(name, value)| Detail::Item(start_case(name).into(), words(text(value))))
}

pub fn pvc(p: &Value) -> Vec<Detail> {
    let (spec, status) = (p.at("/spec"), p.at("/status"));
    let progress = |name, path: &str| {
        let text = status.str(path);
        let tone = if text.ends_with("Infeasible") { Tone::Error } else { Tone::Plain };
        (!text.is_empty()).then(|| item(name, vec![Part::Badge(text.into(), tone, String::new())]))
    };
    let mut out = vec![field("Requested Access Modes", spec, "/accessModes")];
    if !status.list("/accessModes").is_empty() {
        out.push(field("Volume Access Modes", status, "/accessModes"));
    }
    out.extend([class_link(p), item("Requested Storage", plain(or_dash(spec, "/resources/requests/storage")))]);
    out.extend(if_filled("Volume Capacity", status, "/capacity/storage"));
    out.extend(if_filled("Allocated Storage", status, "/allocatedResources/storage"));
    out.extend(progress("Resize Status", "/allocatedResourceStatuses/storage"));
    out.extend(if_filled("Requested Volume Attributes Class", spec, "/volumeAttributesClassName"));
    out.extend(if_filled("Current Volume Attributes Class", status, "/currentVolumeAttributesClassName"));
    out.extend(progress("Volume Modification", "/modifyVolumeStatus/status"));
    out.extend(if_filled("Target Volume Attributes Class", status, "/modifyVolumeStatus/targetVolumeAttributesClassName"));
    out.push(item("Status", plain(or_dash(status, "/phase"))));
    out.extend(conditions(p, &["Unused"]));
    out.push(Detail::Title("Selector".into()));
    out.push(item("Match Labels", badges(spec.pairs("/selector/matchLabels").map(pair).collect())));
    let expressions = serde_json::json!({ "matchExpressions": spec.at("/selector/matchExpressions") });
    out.push(item("Match Expressions", lines(requirements(&expressions).into_iter().map(plain))));
    out.push(Detail::Related(Related {
        title: "Pods".into(),
        kind: "Pod",
        namespace: namespace(p),
        claim: Some(p.str("/metadata/name").into()),
        columns: pod_columns(true),
        ..Related::default()
    }));
    out
}

pub fn pv(p: &Value) -> Vec<Detail> {
    let (spec, status) = (p.at("/spec"), p.at("/status"));
    let mut out = vec![field("Capacity", spec, "/capacity/storage")];
    if spec.has("/mountOptions") {
        out.push(field("Mount Options", spec, "/mountOptions"));
    }
    out.extend([field("Access Modes", spec, "/accessModes"), field("Reclaim Policy", spec, "/persistentVolumeReclaimPolicy"), class_link(p)]);
    out.extend(if_filled("Volume Attributes Class", spec, "/volumeAttributesClassName"));
    out.push(item("Status", vec![tip(&or_dash(status, "/phase"), "")]));
    out.extend(if_filled("Status Message", status, "/message"));
    if filled(status.at("/lastPhaseTransitionTime")) {
        out.push(time_field("Last Phase Transition", status, "/lastPhaseTransitionTime"));
    }
    if spec.has("/nfs") {
        out.push(Detail::Title("Network File System".into()));
        out.extend(map_fields(spec.at("/nfs")));
    }
    if spec.has("/flexVolume") {
        out.extend([Detail::Title("FlexVolume".into()), field("Driver", spec, "/flexVolume/driver")]);
        out.extend(map_fields(spec.at("/flexVolume/options")));
    }
    let claim = spec.at("/claimRef");
    if !claim.is_null() {
        out.extend([
            Detail::Title("Claim".into()),
            field("Type", claim, "/kind"),
            item("Name", linked("v1", "PersistentVolumeClaim", Some(claim.str("/namespace")), claim.str("/name"))),
            field("Namespace", claim, "/namespace"),
        ]);
    }
    out
}

pub fn storage_class(s: &Value) -> Vec<Detail> {
    let mut out: Vec<_> = badge_list("Provisioner", Some(s.str("/provisioner")).filter(|p| !p.is_empty()).map(Into::into).into_iter().collect()).into_iter().collect();
    out.push(item("Volume Binding Mode", plain(or_dash(s, "/volumeBindingMode"))));
    out.push(item("Reclaim Policy", plain(s.at("/reclaimPolicy").as_str().unwrap_or("Delete"))));
    // Freelens shows both parts also when the class has none, because it fills in empty defaults.
    out.extend([field("Mount Options", s, "/mountOptions"), Detail::Title("Parameters".into())]);
    out.extend(map_fields(s.at("/parameters")));
    out.push(Detail::Related(Related {
        title: "Persistent Volumes".into(),
        kind: "PersistentVolume",
        cell: Some(("storage-class", s.str("/metadata/name").into())),
        columns: &["name", "capacity", "status"],
        ..Related::default()
    }));
    out
}

const GRPC_CODES: [&str; 17] = [
    "OK", "Canceled", "Unknown", "InvalidArgument", "DeadlineExceeded", "NotFound", "AlreadyExists", "PermissionDenied", "ResourceExhausted",
    "FailedPrecondition", "Aborted", "OutOfRange", "Unimplemented", "Internal", "Unavailable", "DataLoss", "Unauthenticated",
];

pub fn volume_attachment(v: &Value) -> Vec<Detail> {
    let mut out = vec![field("Attacher", v, "/spec/attacher"), item("Node", linked("v1", "Node", None, v.str("/spec/nodeName")))];
    let volume = v.str("/spec/source/persistentVolumeName");
    if !volume.is_empty() {
        out.push(item("Persistent Volume", linked("v1", "PersistentVolume", None, volume)));
    }
    out.push(item("Attached", yes_no(v.flag("/status/attached"))));
    let inline = v.at("/spec/source/inlineVolumeSpec");
    if !inline.is_null() {
        out.push(Detail::Title("Inline Volume Spec".into()));
        let list = |name, path: &str| (!inline.list(path).is_empty()).then(|| field(name, inline, path));
        out.extend(list("Access Modes", "/accessModes"));
        let capacity: Vec<_> = inline.pairs("/capacity").map(pair).collect();
        if !capacity.is_empty() {
            out.push(item("Capacity", plain(capacity.join(", "))));
        }
        out.extend(if_filled("Volume Mode", inline, "/volumeMode"));
        out.extend(list("Mount Options", "/mountOptions"));
        // The rest is the source of the volume, under the name of its type.
        let known = [
            "accessModes", "capacity", "claimRef", "mountOptions", "nodeAffinity", "persistentVolumeReclaimPolicy", "storageClassName",
            "volumeAttributesClassName", "volumeMode",
        ];
        for (name, value) in inline.pairs("").filter(|(name, value)| !known.contains(&name.as_str()) && !value.is_null()) {
            let parts = if value.is_object() { lines(value.pairs("").map(|p| plain(pair(p)))) } else { words(text(value)) };
            out.push(Detail::Item(name.clone().into(), parts));
        }
    }
    let mut metadata = v.pairs("/status/attachmentMetadata").peekable();
    if metadata.peek().is_some() {
        out.push(Detail::Title("Attachment Metadata".into()));
        out.extend(metadata.map(|(name, value)| Detail::Item(name.clone().into(), words(text(value)))));
    }
    for (title, path) in [("Attach Error", "/status/attachError"), ("Detach Error", "/status/detachError")] {
        let error = v.at(path);
        if error.is_null() {
            continue;
        }
        out.push(Detail::Title(title.into()));
        if filled(error.at("/time")) {
            out.push(time_field("Time", error, "/time"));
        }
        out.extend(if_filled("Message", error, "/message"));
        if error.has("/errorCode") {
            let code = error.at("/errorCode");
            let name = usize::try_from(code.as_i64().unwrap_or(-1)).ok().and_then(|i| GRPC_CODES.get(i));
            out.push(item("Error Code", plain(name.map_or_else(|| text(code), |name| format!("{} ({name})", text(code))))));
        }
    }
    out
}
