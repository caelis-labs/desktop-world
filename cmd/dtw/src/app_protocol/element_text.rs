//! Readable scene elements for model-facing MCP results.
use super::list_text::{atom, collection, quoted};
use serde_json::Value;

pub(super) fn render(elements: &Value) -> Option<String> {
    let has_rows = |value: &Value| value.as_array().is_some_and(|rows| !rows.is_empty());
    let title = if has_rows(elements)
        || has_rows(&elements["added"])
        || has_rows(&elements["changed"])
    {
        "Elements (id role \"name\" [actions], enabled by default, value=name repeats the displayed name)"
    } else {
        "Elements"
    };
    collection(elements, title, element_row)
}

fn element_row(element: &Value) -> Option<String> {
    let fields = element.as_object()?;
    let id = atom(fields.get("id")?.as_str()?);
    let role = match fields.get("role")? {
        Value::String(role) => atom(role),
        Value::Null => "role=null".into(),
        _ => return None,
    };
    let mut parts = vec![id, role];
    if let Some(name) = fields.get("name") {
        parts.push(match name {
            Value::String(name) => quoted(name),
            Value::Null => "name=null".into(),
            _ => return None,
        });
    }
    let actions = fields.get("actions")?.as_array()?;
    if !actions.is_empty() {
        let names = actions
            .iter()
            .map(|v| v.as_str().map(atom))
            .collect::<Option<Vec<_>>>()?;
        parts.push(format!("[{}]", names.join(" ")));
    }
    match fields.get("enabled")? {
        Value::Bool(true) => (),
        Value::Bool(false) => parts.push("disabled".into()),
        Value::Null => parts.push("enabled=unknown".into()),
        _ => return None,
    }
    if let Some(value) = fields.get("value") {
        parts.push(match value {
            Value::String(_) if Some(value) == fields.get("name") => "value=name".into(),
            Value::String(text) => format!("value={}", quoted(text)),
            Value::Null => "value=null".into(),
            _ => return None,
        });
    }
    // Preserve context, focus, read gaps, lengths and revisions by their public
    // field names. Leave nested or unusual future formats to the JSON renderer.
    for (key, value) in fields {
        if matches!(
            key.as_str(),
            "id" | "role" | "name" | "actions" | "enabled" | "value"
        ) {
            continue;
        }
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return None;
        }
        let scalar = match value {
            Value::String(text) => quoted(text),
            Value::Null | Value::Bool(_) | Value::Number(_) => value.to_string(),
            _ => return None,
        };
        parts.push(format!("{key}={scalar}"));
    }
    Some(parts.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rows_preserve_identity_state_and_observed_values() {
        let rows = json!([
            {"id":"w1.e3","role":"button","name":"Save","actions":["press"],"enabled":true},
            {"id":"w1.e4","role":"button","name":"Save","actions":[],"enabled":false},
            {"id":"w1.e5","role":null,"role_preview":"long","name":"","value":"","enabled":null,
             "actions":[],"actions_incomplete":true,"focused":true,"value_incomplete":true,
             "value_observed_length":432,"value_observed_revision":"abc"}
        ]);
        let text = render(&rows).unwrap();
        assert!(
            text.contains("\n  w1.e3 button \"Save\" [press]\n  w1.e4 button \"Save\" disabled")
        );
        assert!(text.contains("w1.e5 role=null \"\" enabled=unknown value=name"));
        for expected in [
            "role_preview=\"long\"",
            "actions_incomplete=true",
            "focused=true",
            "value_incomplete=true",
            "value_observed_length=432",
            "value_observed_revision=\"abc\"",
        ] {
            assert!(text.contains(expected), "{text}");
        }
    }

    #[test]
    fn delta_preserves_null_clears_and_escapes_native_text() {
        let delta = json!({"added":[], "changed":[
            {"id":"w1.e1","role":"text_field","name":null,"value":null,"actions":[],"enabled":true},
            {"id":"w1.e2","role":"button\nInjected","name":"line\n\"two\"","context":"a\u{2028}b",
             "value":"name", "actions":["bad] action"],"enabled":true}
        ], "removed":["w1.e3"],"order":["w1.e2","w1.e1"]});
        let text = render(&delta).unwrap();
        assert!(
            text.contains("w1.e1 text_field name=null value=null"),
            "{text}"
        );
        assert!(
            text.contains(
                r#"w1.e2 "button\nInjected" "line\n\"two\"" ["bad] action"] value="name""#
            ),
            "{text}"
        );
        assert!(!text.contains('\u{2028}'));
        assert!(text.contains("w1.e3") && text.contains("w1.e2 w1.e1"));
    }

    #[test]
    fn unsupported_fields_or_row_shapes_fall_back_as_one_collection() {
        let mut row = json!({"id":"w1.e1","role":"button","actions":[],"enabled":true});
        assert!(render(&json!([row, {}])).is_none());
        row["future"] = json!({"nested":["value"]});
        assert!(render(&json!([row])).is_none());
        assert!(render(&json!([])).unwrap().starts_with("Elements\n"));
    }
}
