//! Reads fields of objects that come from the API server. A missing field reads as empty.

use serde_json::Value;

static NULL: Value = Value::Null;

pub trait Json {
    /// `path` is a JSON pointer.
    fn at(&self, path: &str) -> &Value;

    fn str(&self, path: &str) -> &str {
        self.at(path).as_str().unwrap_or_default()
    }

    fn int(&self, path: &str) -> i64 {
        self.at(path).as_i64().unwrap_or_default()
    }

    fn flag(&self, path: &str) -> bool {
        self.at(path).as_bool().unwrap_or_default()
    }

    fn list(&self, path: &str) -> &[Value] {
        self.at(path).as_array().map_or(&[], Vec::as_slice)
    }

    /// The scalar values of a list as text.
    fn texts(&self, path: &str) -> Vec<String> {
        self.list(path).iter().map(text).collect()
    }

    fn pairs(&self, path: &str) -> impl Iterator<Item = (&String, &Value)> {
        self.at(path).as_object().into_iter().flatten()
    }

    /// `key=value` texts of a map such as labels.
    fn labels(&self, path: &str) -> Vec<String> {
        self.pairs(path).map(|(k, v)| format!("{k}={}", text(v))).collect()
    }

    fn time(&self, path: &str) -> Option<i64> {
        seconds(self.str(path))
    }

    fn has(&self, path: &str) -> bool {
        !self.at(path).is_null()
    }
}

impl Json for Value {
    fn at(&self, path: &str) -> &Value {
        self.pointer(path).unwrap_or(&NULL)
    }
}

/// Seconds since the epoch of an RFC 3339 time.
pub fn seconds(time: &str) -> Option<i64> {
    time.parse::<jiff::Timestamp>().ok().map(|t| t.as_second())
}

/// A value as Freelens prints it in a cell.
pub fn text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().map(text).collect::<Vec<_>>().join(", "),
        other => other.to_string(),
    }
}

/// The value of a printer column of a CRD.
pub fn printer_column(object: &Value, path: &str) -> String {
    use jsonpath_rust::JsonPath;
    match object.query(&standard_path(path)) {
        Ok(found) => found.into_iter().map(text).collect::<Vec<_>>().join(", "),
        // A broken path is a fault of the CRD, and its column stays empty as in kubectl.
        Err(_) => String::new(),
    }
}

/// kubectl allows `.a\.b/c`, which standard `JSONPath` writes as `['a.b/c']`.
fn standard_path(path: &str) -> String {
    let path = path.trim().trim_start_matches('{').trim_end_matches('}').trim_start_matches('$');
    let mut out = String::from("$");
    let mut chars = path.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            // Brackets, with a filter in them or not, are the same in both forms.
            '[' => {
                let (mut depth, mut inner) = (1, String::new());
                for c in chars.by_ref() {
                    match c {
                        '[' => depth += 1,
                        ']' => depth -= 1,
                        _ => {}
                    }
                    if depth == 0 {
                        break;
                    }
                    inner.push(c);
                }
                out.push_str(&if inner.is_empty() { "[0]".into() } else { format!("[{inner}]") });
            }
            '.' if chars.peek() == Some(&'.') => {
                chars.next();
                out.push_str("..");
                while let Some(c) = chars.next_if(|c| *c != '.' && *c != '[') {
                    out.push(c);
                }
            }
            c => {
                let mut key = if c == '.' { String::new() } else { String::from(c) };
                while let Some(c) = chars.next_if(|c| *c != '.' && *c != '[') {
                    // The character after a backslash is plain text, also when it is a dot.
                    key.extend(if c == '\\' { chars.next() } else { Some(c) });
                }
                match key.as_str() {
                    "" => {}
                    "*" => out.push_str("[*]"),
                    _ => out.push_str(&format!("['{}']", key.replace('\'', "\\'"))),
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn printer_columns() {
        let o = json!({
            "metadata": {"annotations": {"a.io/b-c": "x"}},
            "spec": {"n": 3, "list": [{"v": 1}, {"v": 2}], "map": {"k": 1}},
            "status": {"conditions": [{"type": "Ready", "status": "True"}, {"type": "Ok", "status": "False"}]},
        });
        let at = |p| printer_column(&o, p);
        assert_eq!(at(".spec.n"), "3");
        assert_eq!(at("spec.n"), "3");
        assert_eq!(at(r".metadata.annotations.a\.io/b-c"), "x");
        assert_eq!(at(".metadata.annotations['a.io/b-c']"), "x");
        assert_eq!(at(r#".status.conditions[?(@.type=="Ready")].status"#), "True");
        assert_eq!(at(".spec.list[*].v"), "1, 2");
        assert_eq!(at(".spec.list[0].v"), "1");
        assert_eq!(at(".spec.map"), r#"{"k":1}"#);
        assert_eq!(at(".spec.nope.deep"), "");
        for hostile in ["", "[", "...", "[?(", "\\", "{.a", ".a[?(@.b==')]"] {
            at(hostile);
        }
    }

    #[test]
    fn missing_fields_are_empty() {
        let o = json!({"a": "text"});
        assert_eq!(o.str("/a/b"), "");
        assert_eq!(o.list("/a").len(), 0);
        assert_eq!(o.time("/a"), None);
        assert_eq!(seconds("2024-01-01T00:00:00Z"), Some(1_704_067_200));
    }
}
