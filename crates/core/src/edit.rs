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

#[derive(Debug, PartialEq)]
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
    let mut marked = current.clone();
    let version = current.str("/apiVersion").rsplit('/').next().unwrap_or_default().to_owned();
    if let Some(meta) = marked.get_mut("metadata").and_then(Value::as_object_mut) {
        let annotations = meta.entry("annotations").or_insert_with(|| json!({}));
        if annotations.is_null() {
            *annotations = json!({});
        }
        if let Some(annotations) = annotations.as_object_mut() {
            annotations.insert(VERSION_ANNOTATION.into(), version.into());
        }
    }
    Ok(Some(Save::Patch(json_patch::diff(first, &marked))))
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
        json_patch::patch(&mut result, &patch).unwrap();
        now["metadata"]["annotations"] = json!({VERSION_ANNOTATION: "v1"});
        assert_eq!(result, now);
        now["metadata"]["name"] = "other".into();
        assert!(changes(&first, &now).is_err());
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
