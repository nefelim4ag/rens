//! The YAML of one object: how it is shown, and what is sent when the user saves it.

use std::collections::{HashMap, HashSet};

use json_patch::{Patch, PatchOperation};
use serde_json::{Value, json};

use crate::json::Json;
use crate::{Error, Result};

/// Freelens keeps the version an object was edited with here.
pub const VERSION_ANNOTATION: &str = "freelens.app/resource-version";

pub fn parse(yaml: &str) -> Result<Value> {
    // `from_multiple` accepts a text of comments only.
    let mut documents = parse_all(yaml)?;
    match documents.len() {
        1 => Ok(documents.remove(0)),
        n => Err(Error::Invalid(format!("expected one object, found {n}"))),
    }
}

/// The objects of a text with several documents. Empty documents are skipped.
pub fn parse_all(yaml: &str) -> Result<Vec<Value>> {
    // `yes` is a text, as in Freelens. `0644` is an octal number, as in kubectl.
    let options = serde_saphyr::options! { strict_booleans: true, legacy_octal_numbers: true };
    let documents: Vec<Value> = serde_saphyr::from_multiple_with_options(yaml, options).map_err(|e| Error::Invalid(e.to_string().lines().next().unwrap_or_default().to_owned()))?;
    let documents: Vec<_> = documents.into_iter().filter(|d| !d.is_null()).collect();
    if documents.iter().any(|d| !d.is_object()) {
        return Err(Error::Invalid("the text is not an object".into()));
    }
    Ok(documents)
}

/// The objects of a text, with the items of each list as objects of their own.
pub fn objects(yaml: &str) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    for mut object in parse_all(yaml)? {
        match object.get_mut("items").map(Value::take) {
            Some(Value::Array(items)) if object.str("/kind").ends_with("List") => {
                if items.iter().any(|item| !item.is_object()) {
                    return Err(Error::Invalid("an item of the list is not an object".into()));
                }
                out.extend(items);
            }
            Some(items) => {
                object["items"] = items;
                out.push(object);
            }
            None => out.push(object),
        }
    }
    Ok(out)
}

/// The lines that differ, with `+` or `-`, and a few lines around them. A `~` stands for lines that are left out.
/// `Null` is an object that does not exist.
pub fn difference(before: &Value, after: &Value) -> Result<Vec<(char, String)>> {
    let read = |object: &Value| {
        if object.is_null() {
            return Ok(String::new());
        }
        let mut object = without_managed_fields(object.clone());
        // Each change has new ones.
        if let Some(meta) = object.get_mut("metadata").and_then(Value::as_object_mut) {
            ["resourceVersion", "generation"].iter().for_each(|field| _ = meta.shift_remove(*field));
            // A copy of the whole object in one line.
            if let Some(annotations) = meta.get_mut("annotations").and_then(Value::as_object_mut) {
                annotations.shift_remove("kubectl.kubernetes.io/last-applied-configuration");
            }
        }
        // The server can answer with another order of the fields.
        text(&object, true)
    };
    let (before, after) = (read(before)?, read(after)?);
    let lines = similar::TextDiff::from_lines(&before, &after);
    let mut out = Vec::new();
    for group in lines.grouped_ops(3) {
        if !out.is_empty() {
            out.push(('~', String::new()));
        }
        for change in group.iter().flat_map(|op| lines.iter_changes(op)) {
            let sign = match change.tag() {
                similar::ChangeTag::Equal => ' ',
                similar::ChangeTag::Insert => '+',
                similar::ChangeTag::Delete => '-',
            };
            out.push((sign, change.value().trim_end_matches('\n').to_owned()));
        }
    }
    Ok(out)
}

pub fn text(object: &Value, sorted: bool) -> Result<String> {
    let mut object = object.clone();
    if sorted {
        object.sort_all_objects();
    }
    serde_saphyr::to_string(&object).map_err(|e| Error::Invalid(format!("cannot write the object as YAML: {e}")))
}

pub fn without_managed_fields(mut object: Value) -> Value {
    if let Some(meta) = object.get_mut("metadata").and_then(Value::as_object_mut) {
        meta.shift_remove("managedFields");
    }
    object
}

#[derive(Clone, Debug, PartialEq)]
pub enum Save {
    Patch(Patch),
    /// Requests and limits of a running pod go to a subresource of their own.
    Resize(Value),
}

/// What changes `first` into `current`. `None` when the two are equal.
pub fn changes(first: &Value, current: &Value) -> Result<Option<Save>> {
    let patch = json_patch::diff(first, current);
    if patch.0.is_empty() {
        return Ok(None);
    }
    for field in ["/apiVersion", "/kind", "/metadata/name", "/metadata/namespace"] {
        if first.at(field) != current.at(field) {
            return Err(Error::Invalid(format!("{} of an object cannot change. Create a new object for that.", &field[1..])));
        }
    }
    if current.str("/kind") == "Pod" {
        // The claims can also come or go with all resources of a container.
        let claims = |pod: &Value, path, name: &Value| pod.list(path).iter().find(|c| c.at("/name") == name).map(|c| c.list("/resources/claims").to_vec());
        let is_changed = |path| current.list(path).iter().map(|c| c.at("/name")).any(|name| claims(first, path, name).is_some_and(|old| Some(old) != claims(current, path, name)));
        if is_changed("/spec/containers") || is_changed("/spec/initContainers") {
            return Err(Error::Invalid("Kubernetes cannot change the resource claims of a pod. Create a new pod for that.".into()));
        }
        let resources = patch.0.iter().filter(|op| is_resource_path(op)).count();
        if resources == patch.0.len() {
            return Ok(Some(Save::Resize(resize(first, current))));
        }
        if resources > 0 {
            return Err(Error::Invalid(
                "Pod resource updates must be saved separately from other pod changes because Kubernetes uses the resize subresource for requests and limits.".into(),
            ));
        }
    }
    Ok(Some(Save::Patch(patch)))
}

/// The same change for `now`, which can be newer than the object that the user saw. It also notes the version of the API.
pub fn patch_for(now: &Value, patch: &Patch) -> Result<Patch> {
    let mut marked = now.clone();
    json_patch::patch(&mut marked, patch).map_err(|e| Error::Invalid(format!("the change does not fit the object: {e}")))?;
    let version = marked.str("/apiVersion").rsplit('/').next().unwrap_or_default().to_owned();
    if let Some(meta) = marked.get_mut("metadata").and_then(Value::as_object_mut) {
        let annotations = meta.entry("annotations").or_insert_with(|| json!({}));
        if annotations.is_null() {
            *annotations = json!({});
        }
        if let Some(annotations) = annotations.as_object_mut() {
            annotations.insert(VERSION_ANNOTATION.into(), version.into());
        }
    }
    Ok(json_patch::diff(now, &marked))
}

/// The path of a change as keys. It ends at the first list, because the place of an item in a list can change.
fn place(path: &str, object: &Value) -> Vec<String> {
    let (mut at, mut keys) = (Some(object), Vec::new());
    for key in path.split('/').skip(1).map(|k| k.replace("~1", "/").replace("~0", "~")) {
        if at.is_some_and(Value::is_array) {
            break;
        }
        at = at.and_then(|v| v.get(&key));
        keys.push(key);
    }
    keys
}

fn places(patch: &Patch, object: &Value) -> Vec<Vec<String>> {
    let mut all: Vec<_> = patch.0.iter().map(|op| place(op.path().as_ref(), object)).collect();
    all.dedup();
    all
}

/// The places that `save` changes and that are different in `now` too, as keys.
pub fn conflicts(first: &Value, now: &Value, save: &Save) -> Vec<Vec<String>> {
    let own = match save {
        Save::Patch(patch) => places(patch, first),
        // It has the resources of all containers.
        Save::Resize(_) => ["containers", "initContainers", "resources"].map(|key| vec!["spec".to_owned(), key.to_owned()]).to_vec(),
    };
    let mut other = places(&json_patch::diff(first, now), first);
    other.retain(|other| own.iter().any(|own| own.starts_with(other) || other.starts_with(own)));
    other.sort();
    other.dedup();
    other
}

/// Only these places of an object, for a person who compares two of them.
pub fn excerpt(object: &Value, places: &[Vec<String>]) -> Value {
    places.iter().map(|keys| (keys.join("."), keys.iter().try_fold(object, |v, key| v.get(key)).cloned().unwrap_or_default())).collect::<serde_json::Map<_, _>>().into()
}

/// Puts what the user changed in `first` into `now`. The second value names the places where the cluster has another change,
/// and the one of the user replaces it.
pub fn merge(first: &Value, now: &Value, current: &Value) -> (Value, Vec<String>) {
    let mut lost = Vec::new();
    let out = join([Some(first), Some(now), Some(current)], &mut Vec::new(), &mut lost);
    (out.unwrap_or_default(), lost)
}

/// `None` is a value that is not there.
fn join([first, now, current]: [Option<&Value>; 3], place: &mut Vec<String>, lost: &mut Vec<String>) -> Option<Value> {
    if current == first || current == now {
        return now.cloned();
    }
    if now == first {
        return current.cloned();
    }
    match (first, now, current) {
        (_, Some(now), Some(current)) if is_one_choice(place, first, now, current) => {}
        (None | Some(Value::Object(_)), Some(Value::Object(now)), Some(Value::Object(current))) => {
            let mut out = serde_json::Map::new();
            for key in now.keys().chain(current.keys().filter(|key| !now.contains_key(*key))) {
                place.push(key.clone());
                if let Some(value) = join([first.and_then(|v| v.get(key)), now.get(key), current.get(key)], place, lost) {
                    out.insert(key.clone(), value);
                }
                place.pop();
            }
            return Some(out.into());
        }
        (None | Some(Value::Array(_)), Some(Value::Array(now)), Some(Value::Array(current))) => {
            let first = first.and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
            if let [Some(old), Some(theirs), Some(own)] = [first, now, current].map(|list| ids(place, list)) {
                let items = [old.iter().zip(first), theirs.iter().zip(now), own.iter().zip(current)].map(|items| items.collect::<HashMap<_, _>>());
                let (all, is_clash) = order(&old, &theirs, &own);
                let mut out = Vec::new();
                for id in all {
                    place.push(id.clone());
                    out.extend(join(items.each_ref().map(|items| items.get(id).copied()), place, lost));
                    place.pop();
                }
                if is_clash {
                    lost.push(format!("{} (the order)", place.join(".")));
                }
                return Some(out.into());
            }
        }
        _ => {}
    }
    lost.push(place.join("."));
    current.cloned()
}

/// The API accepts only one of several fields here, or two people made the same new thing. A mix of both would be wrong.
fn is_one_choice(place: &[String], first: Option<&Value>, now: &Value, current: &Value) -> bool {
    const CHOICES: [&str; 8] = ["livenessProbe", "readinessProbe", "startupProbe", "postStart", "preStop", "valueFrom", "strategy", "updateStrategy"];
    let is_item_of = |lists: &[&str]| place.iter().rev().nth(1).is_some_and(|list| lists.contains(&list.as_str()));
    // Labels, annotations and data have independent keys, also when both people add the first one.
    let is_texts = |v: &Value| v.as_object().is_some_and(|v| v.values().all(Value::is_string));
    let are_texts = [now, current].into_iter().all(is_texts);
    let is_new = first.is_none() && !now.is_array() && !are_texts;
    place.last().is_some_and(|last| CHOICES.contains(&last.as_str())) || is_item_of(&["env", "volumes"]) || is_new || first.is_none() && is_item_of(LISTS)
}

/// The lists whose items have an identity. Another list is one value.
const LISTS: &[&str] = &["containers", "initContainers", "ephemeralContainers", "volumes", "env", "imagePullSecrets", "volumeMounts", "volumeDevices", "ports"];

/// What makes each item of a list different from the others, as in the API of Kubernetes. `None` when an item has nothing or two have the same.
fn ids(place: &[String], list: &[Value]) -> Option<Vec<String>> {
    let field = place.last().map(String::as_str).filter(|field| LISTS.contains(field))?;
    let text = |item: &Value, key: &str| item.get(key).and_then(Value::as_str).map(str::to_owned);
    let id = |item: &Value| match field {
        "volumeMounts" => text(item, "mountPath"),
        "volumeDevices" => text(item, "devicePath"),
        "ports" => {
            // The one of a container, or of a service.
            let port = item.get("containerPort").or_else(|| item.get("port"))?;
            Some(format!("{port}/{}", text(item, "protocol").unwrap_or_else(|| "TCP".into())))
        }
        _ => text(item, "name"),
    };
    let ids: Vec<_> = list.iter().map(id).collect::<Option<_>>()?;
    let unique: HashSet<_> = ids.iter().collect();
    (unique.len() == ids.len()).then_some(ids)
}

/// All items of the two new lists, and whether both people changed the order in different ways. Then the order of the user stays.
/// The order of init containers and of variables has a meaning, so a new item stays behind the one before it.
fn order<'a>(old: &'a [String], theirs: &'a [String], own: &'a [String]) -> (Vec<&'a String>, bool) {
    let [old_ids, their_ids, own_ids] = [old, theirs, own].map(|list| list.iter().collect::<HashSet<_>>());
    let same_order = |a: &[String], a_ids: &HashSet<&String>, b: &[String], b_ids: &HashSet<&String>| a.iter().filter(|id| b_ids.contains(id)).eq(b.iter().filter(|id| a_ids.contains(id)));
    // A new item that both people added, but not between the same items: another place, or an item before it that is behind it in the other list.
    let places: HashMap<_, _> = theirs.iter().filter(|id| own_ids.contains(id)).enumerate().map(|(ix, id)| (id, ix)).collect();
    let mut end = 0;
    let is_apart = own.iter().filter_map(|id| Some((id, *places.get(id)?))).enumerate().any(|(ix, (id, place))| {
        let is_apart = !old_ids.contains(id) && (place != ix || end > ix);
        end = end.max(place + 1);
        is_apart
    });
    let is_moved = is_apart || !same_order(own, &own_ids, old, &old_ids);
    let (base, base_ids, extra) = if is_moved { (own, &own_ids, theirs) } else { (theirs, &their_ids, own) };
    // The extra items by the item before them.
    let mut behind: HashMap<_, Vec<_>> = HashMap::new();
    let mut last = None;
    for id in extra {
        if base_ids.contains(id) { last = Some(id) } else { behind.entry(last).or_default().push(id) }
    }
    let mut out = behind.remove(&None).unwrap_or_default();
    for id in base {
        out.push(id);
        out.extend(behind.remove(&Some(id)).into_iter().flatten());
    }
    (out, is_apart || is_moved && !same_order(theirs, &their_ids, old, &old_ids) && !same_order(theirs, &their_ids, own, &own_ids))
}

/// `now` has everything that `save` changes in `first`. A normal form that only the server knows can look like a difference.
pub fn is_saved(first: &Value, now: &Value, save: &Save) -> bool {
    match save {
        Save::Patch(patch) => {
            let mut current = first.clone();
            let get = |object, keys: &[String]| keys.iter().try_fold(object, |v: &Value, key| v.get(key)).cloned();
            json_patch::patch(&mut current, patch).is_ok()
                && places(patch, first).iter().all(|keys| has(&get(first, keys).iter().collect::<Vec<_>>(), get(now, keys).as_ref(), get(&current, keys).as_ref()))
        }
        Save::Resize(value) => {
            let same = |path| value.list(path).iter().all(|own| now.list(path).iter().any(|n| n.at("/name") == own.at("/name") && has_merged(n, own)));
            let pod = value.get("spec").and_then(|spec| spec.get("resources"));
            same("/spec/containers") && same("/spec/initContainers") && pod.is_none_or(|pod| has_merged(now.at("/spec"), &json!({ "resources": pod })))
        }
    }
}

/// `now` has all fields of a merge patch, and none of those that it removes.
fn has_merged(now: &Value, patch: &Value) -> bool {
    match patch {
        Value::Object(patch) => patch.iter().all(|(key, value)| match (now.get(key), value) {
            (None, Value::Object(value)) => value.values().all(Value::is_null),
            (None, value) => value.is_null(),
            (Some(now), value) => has_merged(now, value),
        }),
        value => now == value,
    }
}

/// `now` is `current`, perhaps with fields that the server added. `first` has all values that were in this place before:
/// a field from there that is still in `now` is not an added one.
fn has(first: &[&Value], now: Option<&Value>, current: Option<&Value>) -> bool {
    match (now, current) {
        (Some(Value::Object(now)), Some(Value::Object(current))) => {
            let old = |key: &String| first.iter().filter_map(|v| v.get(key)).collect::<Vec<_>>();
            current.iter().all(|(key, value)| has(&old(key), now.get(key), Some(value))) && now.keys().all(|key| current.contains_key(key) || old(key).is_empty())
        }
        (Some(Value::Array(now)), Some(Value::Array(current))) => {
            let old: Vec<_> = first.iter().filter_map(|v| v.as_array()).flatten().collect();
            now.len() == current.len() && now.iter().zip(current).all(|(now, current)| has(&old, Some(now), Some(current)))
        }
        _ => now == current,
    }
}

fn is_resource_path(operation: &PatchOperation) -> bool {
    let path = operation.path().to_string();
    let parts: Vec<_> = path.split('/').skip(1).collect();
    match parts[..] {
        ["spec", "resources", ..] => true,
        ["spec", "containers" | "initContainers", index, "resources", ..] => index.bytes().all(|b| b.is_ascii_digit()),
        _ => false,
    }
}

/// The resources of all containers. A field that the user removed is `null`. Without it the server changes nothing and says that all is well.
fn resize(first: &Value, pod: &Value) -> Value {
    let empty = json!({});
    let containers = |path| -> Vec<Value> {
        let old = |name| first.list(path).iter().find(|c| c.at("/name") == name).map_or(&Value::Null, |c| c.at("/resources"));
        pod.list(path).iter().map(|c| json!({"name": c.at("/name"), "resources": with_removed(old(c.at("/name")), c.get("resources").unwrap_or(&empty))})).collect()
    };
    let mut spec = json!({"containers": containers("/spec/containers")});
    let init = containers("/spec/initContainers");
    if !init.is_empty() {
        spec["initContainers"] = init.into();
    }
    if pod.has("/spec/resources") || first.has("/spec/resources") {
        // For a `null` in this place the server answers that all is well and keeps the resources.
        let new = pod.at("/spec/resources");
        spec["resources"] = with_removed(first.at("/spec/resources"), if new.is_null() { &empty } else { new });
    }
    json!({"spec": spec})
}

/// The resources that the user removed and that are still in the `answer` with the old value.
pub fn not_removed(first: &Value, answer: &Value, save: &Save) -> Vec<String> {
    let Save::Resize(patch) = save else { return Vec::new() };
    let mut out = Vec::new();
    for path in ["/spec/containers", "/spec/initContainers"] {
        for container in patch.list(path) {
            let find = |pod: &Value| pod.list(path).iter().find(|c| c.at("/name") == container.at("/name")).cloned().unwrap_or_default();
            kept(&find(first), &find(answer), container, container.str("/name"), &mut out);
        }
    }
    kept(first.at("/spec"), answer.at("/spec"), &json!({ "resources": patch.at("/spec/resources") }), "spec", &mut out);
    out
}

fn kept(first: &Value, answer: &Value, patch: &Value, place: &str, out: &mut Vec<String>) {
    for (key, value) in patch.as_object().into_iter().flatten() {
        let (Some(old), Some(new)) = (first.get(key), answer.get(key)) else { continue };
        let place = format!("{place}.{key}");
        if value.is_null() && old == new && !old.is_null() { out.push(place) } else { kept(old, new, value, &place, out) }
    }
}

/// `new` with a `null` for each field that only `old` has.
fn with_removed(old: &Value, new: &Value) -> Value {
    let (Some(old), Some(new)) = (old.as_object(), new.as_object()) else { return new.clone() };
    let mut out: serde_json::Map<_, _> = new.iter().map(|(key, value)| (key.clone(), old.get(key).map_or_else(|| value.clone(), |old| with_removed(old, value)))).collect();
    out.extend(old.keys().filter(|key| !new.contains_key(*key)).map(|key| (key.clone(), Value::Null)));
    out.into()
}

/// Removes what only the API server may write, so that `kubectl apply` accepts a copied object.
pub fn for_apply(mut object: Value) -> Value {
    if let Some(map) = object.as_object_mut() {
        map.shift_remove("status");
    }
    if let Some(meta) = object.get_mut("metadata").and_then(Value::as_object_mut) {
        meta.shift_remove("resourceVersion");
        if let Some(annotations) = meta.get_mut("annotations").and_then(Value::as_object_mut) {
            annotations.shift_remove("kubectl.kubernetes.io/last-applied-configuration");
        }
    }
    object
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pod() -> Value {
        json!({"kind": "Pod", "apiVersion": "v1", "metadata": {"name": "p", "resourceVersion": "7"},
            "spec": {"containers": [{"name": "a", "image": "x:1", "resources": {"limits": {"cpu": "1"}}}]}})
    }

    #[test]
    fn yaml_keeps_every_value() {
        let texts = ["yes", "no", "null", "~", "1", "1.0", "0x1f", "1e3", "010", "", " lead", "trail ", "a: b", "# c", "- x", "{a}", "*a", "&a", "!t",
            "line\nline\n", "line\n\n", "\n", "\ttab", "a\r\nb", "'q'", "\"q\"", "%d", "@x", "`x", "true", "2026-01-01", "12:30:45", "=", "<<", "é\u{1f600}", "back\\slash", "a #b"];
        let long = "word ".repeat(80);
        let mut object = json!({"n": 9007199254740993i64, "f": 0.5, "t": true, "z": null, "list": [], "map": {}, "long": long, "nested": [[1], [{"a": [null]}]]});
        for (i, text) in texts.iter().enumerate() {
            object[format!("k{i}")] = json!([text, {*text: text}]);
        }
        assert_eq!(parse(&super::text(&object, false).unwrap()).unwrap(), object);
        let sorted = super::text(&json!({"b": 1, "a": {"d": 1, "c": 2}}), true).unwrap();
        assert!(sorted.find("a:") < sorted.find("b:") && sorted.find("c:") < sorted.find("d:"), "{sorted}");
    }

    #[test]
    fn a_text_stays_a_text() {
        let texts = [
            "y", "yes", "on", "No", "true", "null", "~", "", " ", "1", "-1", "1e3", "0644", "0o17", "0x1F", "1_000", ".inf", ".nan", "1:30", "2024-01-01", "- a", "a: b", "#x", "a #b", "<<",
            "=", "*a", "&a", "!a", "%a", "@a", "`a", "|", ">", "'", "\"", "{a}", "[a]", "a\nb", "a\nb\n", "\n\n a\n\n", "  a\nb", "a\r\nb", "tab\tx", "\ta", "a ", "a \nb", "---", "...",
            "\u{1b}[0m", "\u{0}", "\u{85}", "\u{2028}", "\u{feff}", "\u{1f600}", "a\n---\nb: 1",
        ];
        let object = json!({ "texts": texts.to_vec(), "map": texts.iter().map(|t| (t.to_string(), Value::from(*t))).collect::<serde_json::Map<_, _>>() });
        assert_eq!(parse(&text(&object, false).unwrap()).unwrap(), object);
        for item in texts {
            let object = json!({"data": {"key": item}});
            assert_eq!(parse(&text(&object, false).unwrap()).unwrap(), object, "{item:?}");
        }
        assert_eq!(parse("defaultMode: 0644\nmode: 420\nflag: yes").unwrap(), json!({"defaultMode": 420, "mode": 420, "flag": "yes"}));
    }

    #[test]
    fn hostile_yaml() {
        assert!(parse("a: [").is_err() && parse("- a").is_err() && parse("text").is_err() && parse("# only\n").is_err() && parse("a: 1\n---\nb: 2").is_err());
        assert_eq!(parse_all("---\n# c\n---\na: 1\n---\n").unwrap(), [json!({"a": 1})]);
        let bomb = (1..30).fold("a0: &a0 [x, x]\n".to_owned(), |s, i| s + &format!("a{i}: &a{i} [*a{0}, *a{0}]\n", i - 1));
        assert!(parse(&bomb).is_err());
    }

    #[test]
    fn save() {
        let first = pod();
        assert_eq!(changes(&first, &first).unwrap(), None);
        let mut now = first.clone();
        now["metadata"]["labels"] = json!({"a/b": "c"});
        let Some(Save::Patch(patch)) = changes(&first, &now).unwrap() else { panic!() };
        let mut result = first.clone();
        json_patch::patch(&mut result, &patch_for(&first, &patch).unwrap()).unwrap();
        now["metadata"]["annotations"] = json!({VERSION_ANNOTATION: "v1"});
        assert_eq!(result, now);
        now["metadata"]["name"] = "other".into();
        assert!(changes(&first, &now).is_err());
    }

    #[test]
    fn changes_of_two_people() {
        let first = json!({"kind": "Deployment", "apiVersion": "apps/v1", "metadata": {"name": "d", "resourceVersion": "1", "annotations": {}},
            "spec": {"replicas": 1, "containers": [{"name": "web", "image": "web:1"}]}, "status": {"ready": 1}});
        let mut mine = first.clone();
        mine["spec"]["containers"][0]["image"] = "web:2".into();
        let save = changes(&first, &mine).unwrap().unwrap();

        // The status, the number of replicas and an annotation are other places.
        let mut now = first.clone();
        (now["status"]["ready"], now["spec"]["replicas"], now["metadata"]["resourceVersion"]) = (2.into(), 3.into(), "2".into());
        now["metadata"]["annotations"]["a.b/c"] = "d".into();
        assert!(conflicts(&first, &now, &save).is_empty());
        // The mark of Rens is not a change of the user.
        let mut bare = first.clone();
        bare["metadata"].as_object_mut().unwrap().remove("annotations");
        assert!(conflicts(&bare, &now, &save).is_empty());

        // A new container at the start gives another number to the old one.
        now["spec"]["containers"] = json!([{"name": "sidecar", "image": "sidecar:1"}, {"name": "web", "image": "web:1"}]);
        let places = conflicts(&first, &now, &save);
        assert_eq!(places, [["spec", "containers"]]);
        assert_eq!(excerpt(&mine, &places), json!({"spec.containers": [{"name": "web", "image": "web:2"}]}));
        assert_eq!(conflicts(&first, &now, &Save::Resize(json!({}))), [["spec", "containers"]]);
        let (merged, lost) = merge(&first, &now, &mine);
        assert_eq!(merged["spec"], json!({"replicas": 3, "containers": [{"name": "sidecar", "image": "sidecar:1"}, {"name": "web", "image": "web:2"}]}));
        assert!(lost.is_empty());
        assert_eq!((&merged["metadata"]["resourceVersion"], &merged["status"]["ready"]), (&json!("2"), &json!(2)));

        // One removes a map, and the other one changes a value in it.
        let mut mine = first.clone();
        mine["metadata"]["labels"] = json!({"x/y": "1"});
        let labelled = mine.clone();
        mine["metadata"]["labels"]["x/y"] = "2".into();
        let save = changes(&labelled, &mine).unwrap().unwrap();
        assert_eq!(conflicts(&labelled, &first, &save), [["metadata", "labels"]]);
        let (merged, lost) = merge(&labelled, &first, &mine);
        assert_eq!((&merged["metadata"]["labels"], lost), (&json!({"x/y": "2"}), vec!["metadata.labels".to_owned()]));
        assert_eq!(merge(&labelled, &labelled, &first).0["metadata"].get("labels"), None);
    }

    #[test]
    fn lists_of_two_people() {
        let list = |names: &str| json!({"initContainers": names.chars().map(|c| json!({"name": c.to_string(), "v": 1})).collect::<Vec<_>>()});
        let merged = |first, now, mine| {
            let (out, lost) = merge(&list(first), &list(now), &list(mine));
            (out["initContainers"].as_array().unwrap().iter().map(|i| i["name"].as_str().unwrap()).collect::<String>(), lost.join(","))
        };
        let good = |text: &str| (text.to_owned(), String::new());
        // Both add, one removes, one gives another order.
        assert_eq!(merged("ab", "xaby", "aqb"), good("xaqby"));
        assert_eq!(merged("ab", "ab", "b"), good("b"));
        assert_eq!(merged("abc", "bcx", "ab"), good("bx"));
        assert_eq!(merged("abc", "abxc", "cba"), good("cbxa"));
        assert_eq!(merged("abc", "cba", "abxc"), good("cbxa"));
        assert_eq!(merged("", "x", "a"), good("ax"));
        // Both give another order.
        assert_eq!(merged("abcd", "bacd", "abdc"), ("abdc".into(), "initContainers (the order)".into()));
        assert_eq!(merged("abc", "cba", "cbxa"), good("cbxa"));
        // Both add the same one, in different places and in the same place.
        assert_eq!(merged("ab", "xab", "abx"), ("abx".into(), "initContainers (the order)".into()));
        assert_eq!(merged("", "xy", "yx"), ("yx".into(), "initContainers (the order)".into()));
        assert_eq!(merged("ab", "axb", "axyb"), good("axyb"));
        assert_eq!(merged("abc", "xcba", "xabc"), good("xcba"));

        // The same value, an item that the other one removed, and lists without names: the text of the user wins, and `lost` names the place.
        let first = json!({"containers": [{"name": "a", "v": 1, "args": ["1"]}, {"name": "b", "v": 1}]});
        let now = json!({"containers": [{"name": "a", "v": 2, "args": ["1", "2"], "new": true}]});
        let mine = json!({"containers": [{"name": "a", "v": 3, "args": ["0"]}, {"name": "b", "v": 2}]});
        let (out, lost) = merge(&first, &now, &mine);
        assert_eq!(out, json!({"containers": [{"name": "a", "v": 3, "args": ["0"], "new": true}, {"name": "b", "v": 2}]}));
        assert_eq!(lost, ["containers.a.v", "containers.a.args", "containers.b"]);
        // Two items with one name, and a list that Kubernetes does not merge.
        let twice = json!({"env": [{"name": "a", "v": 1}, {"name": "a", "v": 2}]});
        let one = |list: &str, name: &str| json!({list: [{"name": name}]});
        assert_eq!(merge(&one("env", "a"), &twice, &one("env", "b")), (one("env", "b"), vec!["env".to_owned()]));
        assert_eq!(merge(&one("subjects", "a"), &one("subjects", "b"), &one("subjects", "c")), (one("subjects", "c"), vec!["subjects".to_owned()]));
    }

    #[test]
    fn a_long_list() {
        // Both people add the same items. This takes minutes when the time grows with the square or the cube of the length.
        let list = |n: usize| json!({"env": (0..n).map(|n| json!({"name": n.to_string()})).collect::<Vec<_>>()});
        let (now, mut mine) = (list(50_000), list(50_000));
        mine["env"].as_array_mut().unwrap().push(json!({"name": "mine"}));
        assert_eq!(merge(&json!({"env": []}), &now, &mine), (mine, vec![]));
    }

    #[test]
    fn two_people_choose_different_things() {
        // The first object, the one of the other person, the one of the user, and the place that the user replaces.
        let clash = |first: Value, now: Value, mine: Value, place: &str| assert_eq!(merge(&first, &now, &mine), (mine, vec![place.to_owned()]));
        let field = json!({"name": "X", "valueFrom": {"fieldRef": {"fieldPath": "metadata.name"}}});
        clash(json!({"env": []}), json!({"env": [field]}), json!({"env": [{"name": "X", "value": "text"}]}), "env.X");
        clash(json!({"env": [{"name": "X", "value": "old"}]}), json!({"env": [field]}), json!({"env": [{"name": "X", "value": "new"}]}), "env.X");
        clash(json!({"volumes": [{"name": "v", "emptyDir": {}}]}), json!({"volumes": [{"name": "v", "configMap": {"name": "c"}}]}), json!({"volumes": [{"name": "v", "secret": {"secretName": "s"}}]}), "volumes.v");
        clash(json!({}), json!({"livenessProbe": {"exec": {}}}), json!({"livenessProbe": {"tcpSocket": {"port": 1}}}), "livenessProbe");
        clash(json!({}), json!({"securityContext": {"runAsUser": 1}}), json!({"securityContext": {"fsGroup": 1}}), "securityContext");
        clash(json!({}), json!({"volumeMounts": [{"name": "v", "mountPath": "/a", "subPath": "s"}]}), json!({"volumeMounts": [{"name": "w", "mountPath": "/a"}]}), "volumeMounts./a");

        // Things that do not touch each other.
        let both = |first: Value, now: Value, mine: Value, wanted: Value| assert_eq!(merge(&first, &now, &mine), (wanted, vec![]));
        both(json!({"volumeMounts": []}), json!({"volumeMounts": [{"name": "v", "mountPath": "/a"}]}), json!({"volumeMounts": [{"name": "v", "mountPath": "/b"}]}),
            json!({"volumeMounts": [{"name": "v", "mountPath": "/b"}, {"name": "v", "mountPath": "/a"}]}));
        both(json!({"ports": [{"port": 53}]}), json!({"ports": [{"port": 53}, {"port": 53, "protocol": "UDP"}]}), json!({"ports": [{"port": 53, "name": "dns"}]}),
            json!({"ports": [{"port": 53, "name": "dns"}, {"port": 53, "protocol": "UDP"}]}));
        both(json!({}), json!({"labels": {"a": "1"}}), json!({"labels": {"b": "2"}}), json!({"labels": {"a": "1", "b": "2"}}));
    }

    #[test]
    fn removed_resources_are_sent() {
        let mut first = pod();
        first["spec"]["resources"] = json!({"limits": {"cpu": "1"}});
        let save = |mine: &Value| {
            let save = changes(&first, mine).unwrap().unwrap();
            assert!(!is_saved(&first, &first, &save) && is_saved(&first, mine, &save), "{save:?}");
            let Save::Resize(value) = save else { panic!() };
            value["spec"].clone()
        };
        let mut mine = first.clone();
        mine["spec"].as_object_mut().unwrap().remove("resources");
        assert_eq!(save(&mine)["resources"], json!({"limits": null}));
        let removal = changes(&first, &mine).unwrap().unwrap();
        assert_eq!((not_removed(&first, &first, &removal), not_removed(&first, &mine, &removal)), (vec!["spec.resources.limits".to_owned()], vec![]));
        let mut mine = first.clone();
        mine["spec"]["containers"][0].as_object_mut().unwrap().remove("resources");
        assert_eq!(save(&mine)["containers"][0]["resources"], json!({"limits": null}));
        assert_eq!(not_removed(&first, &first, &changes(&first, &mine).unwrap().unwrap()), ["a.resources.limits"]);
        mine["spec"]["containers"][0]["resources"] = json!({"limits": {"memory": "1Gi"}});
        assert_eq!(save(&mine)["containers"][0]["resources"], json!({"limits": {"memory": "1Gi", "cpu": null}}));
        mine["spec"]["containers"][0]["resources"] = json!({"limits": {"cpu": "1"}, "claims": [{"name": "c"}]});
        // The claims come, go, and change. The other resources come and go with them.
        let bare = |list| {
            let mut pod = mine.clone();
            pod["spec"][list] = json!([{"name": "a"}]);
            pod
        };
        let mut other = mine.clone();
        other["spec"]["containers"][0]["resources"]["claims"] = json!([{"name": "d"}]);
        let mut init = mine.clone();
        init["spec"]["initContainers"] = mine["spec"]["containers"].clone();
        for (first, mine) in [(&first, &mine), (&bare("containers"), &mine), (&mine, &bare("containers")), (&mine, &other), (&init, &bare("initContainers"))] {
            assert!(changes(first, mine).unwrap_err().to_string().contains("resource claims"));
        }
    }

    #[test]
    fn a_change_that_is_in_the_cluster() {
        let first = json!({"kind": "Deployment", "spec": {"replicas": 1, "containers": [{"name": "a", "x": 1}, {"name": "b", "y": 1, "z": 1}]}});
        let is_saved = |mine: &Value, now: &Value| super::is_saved(&first, now, &changes(&first, mine).unwrap().unwrap());
        let mut mine = first.clone();
        mine["spec"]["containers"] = json!([{"name": "b", "y": 2}]);
        assert!(!is_saved(&mine, &first));
        let mut now = mine.clone();
        // The server adds a default, and somebody changes another place.
        now["spec"]["containers"][0]["policy"] = "Always".into();
        now["spec"]["replicas"] = 5.into();
        assert!(is_saved(&mine, &now));
        // The other person removed the first container too. The field that the user removed is still there.
        mine["spec"]["containers"][0]["y"] = 1.into();
        now["spec"]["containers"] = json!([{"name": "b", "y": 1, "z": 1}]);
        assert!(!is_saved(&mine, &now));

        let mut mine = pod();
        mine["spec"]["containers"][0]["resources"]["limits"]["cpu"] = "2".into();
        let save = changes(&pod(), &mine).unwrap().unwrap();
        assert!(super::is_saved(&pod(), &mine, &save) && !super::is_saved(&pod(), &pod(), &save));
    }

    #[test]
    fn resources_of_a_pod() {
        let first = pod();
        let mut now = first.clone();
        now["spec"]["containers"][0]["resources"]["limits"]["cpu"] = "2".into();
        let expected = json!({"spec": {"containers": [{"name": "a", "resources": {"limits": {"cpu": "2"}}}]}});
        assert_eq!(changes(&first, &now).unwrap(), Some(Save::Resize(expected)));
        // The request has the resources of all containers, so a change of another one is a conflict.
        let two = |a: &str, b: &str| {
            let mut pod = pod();
            pod["spec"]["containers"] = json!([{"name": "a", "resources": {"limits": {"cpu": a}}}, {"name": "b", "resources": {"limits": {"cpu": b}}}]);
            pod
        };
        let mut mine = two("1", "1");
        mine["spec"]["containers"][0].as_object_mut().unwrap().remove("resources");
        let save = changes(&two("1", "1"), &mine).unwrap().unwrap();
        assert_eq!(conflicts(&two("1", "1"), &two("1", "2"), &save), [["spec", "containers"]]);
        now["spec"]["containers"][0]["image"] = "x:2".into();
        assert!(changes(&first, &now).unwrap_err().to_string().contains("resize subresource"));
    }

    #[test]
    fn a_list_is_many_objects() {
        let list = "kind: List\nitems:\n- kind: A\n- kind: B\n---\nkind: C\nitems: [1]\n";
        assert_eq!(objects(list).unwrap(), [json!({"kind": "A"}), json!({"kind": "B"}), json!({"kind": "C", "items": [1]})]);
        assert!(objects("kind: List\nitems: [1]").is_err());
        assert_eq!(objects("kind: List\nitems: 1").unwrap(), [json!({"kind": "List", "items": 1})]);
    }

    #[test]
    fn a_difference_has_only_what_changed() {
        let object = |image: &str, version: &str| json!({"metadata": {"resourceVersion": version, "generation": 1, "managedFields": [version], "name": "p"}, "a": [1, 2, 3, 4, 5, 6], "image": image, "z": [1, 2, 3, 4, 5, 6, 7]});
        assert!(difference(&object("x", "1"), &object("x", "2")).unwrap().is_empty());
        let lines = difference(&object("x", "1"), &object("v2", "2")).unwrap();
        let changed: Vec<_> = lines.iter().filter(|(sign, _)| *sign != ' ').map(|(sign, text)| format!("{sign}{text}")).collect();
        assert_eq!((changed, lines.len()), (vec!["-image: x".to_owned(), "+image: v2".into()], 8));
        assert!(difference(&Value::Null, &object("x", "1")).unwrap().iter().all(|(sign, _)| *sign == '+'));
    }

    #[test]
    fn apply_and_managed_fields() {
        let object = json!({"metadata": {"resourceVersion": "1", "managedFields": [1], "annotations": {"kubectl.kubernetes.io/last-applied-configuration": "x", "k": "v"}}, "status": {}});
        assert_eq!(for_apply(without_managed_fields(object)), json!({"metadata": {"annotations": {"k": "v"}}}));
        assert_eq!(for_apply(json!({"metadata": 1})), json!({"metadata": 1}));
    }
}
