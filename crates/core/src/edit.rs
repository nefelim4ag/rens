//! The YAML of one object: how it is shown, and what is sent when the user saves it.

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
        let resources = patch.0.iter().filter(|op| is_resource_path(op)).count();
        if resources == patch.0.len() {
            return Ok(Some(Save::Resize(resize(current))));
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

/// Puts what the user changed in `first` into `now`. Items of a list are the same when they have the same name.
/// The second value names the places where the cluster has another change, and the one of the user replaces it.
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
    let mut inner = |key: &str, values| {
        place.push(key.to_owned());
        let value = join(values, place, lost);
        place.pop();
        value
    };
    match (first, now, current) {
        (None | Some(Value::Object(_)), Some(Value::Object(now)), Some(Value::Object(current))) => {
            let added = current.keys().filter(|key| !now.contains_key(*key));
            let fields = now.keys().chain(added).filter_map(|key| Some((key.clone(), inner(key, [first.and_then(|v| v.get(key)), now.get(key), current.get(key)])?)));
            return Some(Value::Object(fields.collect()));
        }
        (None | Some(Value::Array(_)), Some(Value::Array(now)), Some(Value::Array(current))) => {
            let first = first.and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
            if let (Some(old), Some(theirs), Some(own)) = (names(first), names(now), names(current)) {
                let find = |list: &[&str], name: &str| list.iter().position(|n| *n == name);
                let items = order(&old, &theirs, &own).into_iter();
                let items = items.filter_map(|name| inner(name, [find(&old, name).and_then(|ix| first.get(ix)), find(&theirs, name).and_then(|ix| now.get(ix)), find(&own, name).and_then(|ix| current.get(ix))]));
                return Some(Value::Array(items.collect()));
            }
        }
        _ => {}
    }
    lost.push(place.join("."));
    current.cloned()
}

/// The names of all items, when each item has one of its own.
fn names(list: &[Value]) -> Option<Vec<&str>> {
    let names: Vec<_> = list.iter().map(|item| item.get("name").and_then(Value::as_str)).collect::<Option<_>>()?;
    let unique: std::collections::HashSet<_> = names.iter().collect();
    (unique.len() == names.len()).then_some(names)
}

/// All names of the two new lists. The order of init containers and of variables has a meaning, so a new item stays behind the one before it.
fn order<'a>(old: &[&'a str], theirs: &[&'a str], own: &[&'a str]) -> Vec<&'a str> {
    let is_moved = !own.iter().filter(|n| old.contains(n)).eq(old.iter().filter(|n| own.contains(n)));
    let (base, extra) = if is_moved { (own, theirs) } else { (theirs, own) };
    let mut out = base.to_vec();
    let mut place = 0;
    for name in extra {
        match out.iter().position(|n| n == name) {
            Some(ix) => place = ix + 1,
            None => {
                out.insert(place, name);
                place += 1;
            }
        }
    }
    out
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
            let resources = |item: &Value| item.get("resources").filter(|r| r.as_object().is_none_or(|r| !r.is_empty())).cloned();
            let same = |path| value.list(path).iter().all(|own| now.list(path).iter().any(|n| n.at("/name") == own.at("/name") && resources(n) == resources(own)));
            same("/spec/containers") && same("/spec/initContainers") && (!value.has("/spec/resources") || value.at("/spec/resources") == now.at("/spec/resources"))
        }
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

fn resize(pod: &Value) -> Value {
    let containers = |path| -> Vec<Value> {
        pod.list(path).iter().map(|c| json!({"name": c.at("/name"), "resources": c.get("resources").cloned().unwrap_or_else(|| json!({}))})).collect()
    };
    let mut spec = json!({"containers": containers("/spec/containers")});
    let init = containers("/spec/initContainers");
    if !init.is_empty() {
        spec["initContainers"] = init.into();
    }
    if pod.has("/spec/resources") {
        spec["resources"] = pod.at("/spec/resources").clone();
    }
    json!({"spec": spec})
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
        // The mark of k8r is not a change of the user.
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
        let list = |names: &str| Value::from(names.chars().map(|c| json!({"name": c.to_string(), "v": 1})).collect::<Vec<_>>());
        let merged = |first, now, mine| {
            let (out, lost) = merge(&list(first), &list(now), &list(mine));
            assert!(lost.is_empty(), "{lost:?}");
            out.as_array().unwrap().iter().map(|i| i["name"].as_str().unwrap()).collect::<String>()
        };
        // Both add, one removes, one gives another order.
        assert_eq!(merged("ab", "xaby", "aqb"), "xaqby");
        assert_eq!(merged("ab", "ab", "b"), "b");
        assert_eq!(merged("abc", "bcx", "ab"), "bx");
        assert_eq!(merged("abc", "abxc", "cba"), "cbxa");
        assert_eq!(merged("", "x", "a"), "ax");

        // The same value, an item that the other one removed, and lists without names: the text of the user wins, and `lost` names the place.
        let first = json!({"c": [{"name": "a", "v": 1, "args": ["1"]}, {"name": "b", "v": 1}]});
        let now = json!({"c": [{"name": "a", "v": 2, "args": ["1", "2"], "new": true}]});
        let mine = json!({"c": [{"name": "a", "v": 3, "args": ["0"]}, {"name": "b", "v": 2}]});
        let (out, lost) = merge(&first, &now, &mine);
        assert_eq!(out, json!({"c": [{"name": "a", "v": 3, "args": ["0"], "new": true}, {"name": "b", "v": 2}]}));
        assert_eq!(lost, ["c.a.v", "c.a.args", "c.b"]);
        // Two items with one name.
        let twice = json!([{"name": "a", "v": 1}, {"name": "a", "v": 2}]);
        assert_eq!(merge(&list("a"), &twice, &list("ab")), (list("ab"), vec![String::new()]));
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
        now["spec"]["containers"][0]["image"] = "x:2".into();
        assert!(changes(&first, &now).unwrap_err().to_string().contains("resize subresource"));
    }

    #[test]
    fn apply_and_managed_fields() {
        let object = json!({"metadata": {"resourceVersion": "1", "managedFields": [1], "annotations": {"kubectl.kubernetes.io/last-applied-configuration": "x", "k": "v"}}, "status": {}});
        assert_eq!(for_apply(without_managed_fields(object)), json!({"metadata": {"annotations": {"k": "v"}}}));
        assert_eq!(for_apply(json!({"metadata": 1})), json!({"metadata": 1}));
    }
}
