//! Text presentation of public lists. Unknown shapes stay available as JSON.
use serde_json::Value;
use std::fmt::Write;

pub(super) fn quoted(value: &str) -> String {
    // JSON quotes are directly usable in app JavaScript. Also escape Unicode
    // line breaks and directional controls so a label cannot create or reorder rows.
    let json = serde_json::to_string(value).expect("serializing a string");
    escape_layout(&json)
}

pub(super) fn escape_layout(json: &str) -> String {
    let mut result = String::with_capacity(json.len());
    for ch in json.chars() {
        if ch.is_control()
            || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            write!(result, "\\u{:04x}", u32::from(ch)).unwrap();
        } else {
            result.push(ch);
        }
    }
    result
}

pub(super) fn atom(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'.' | b'-'))
    {
        value.to_owned()
    } else {
        quoted(value)
    }
}

fn known_fields(row: &Value, allowed: &[&str]) -> Option<()> {
    row.as_object()?
        .keys()
        .all(|key| allowed.contains(&key.as_str()))
        .then_some(())
}

/// Collection rows come in published order. Only delta operation groups add a level.
pub(super) fn collection(
    value: &Value,
    title: &str,
    row: impl Fn(&Value) -> Option<String>,
) -> Option<String> {
    let mut result = title.to_owned();
    if let Some(rows) = value.as_array() {
        if rows.is_empty() {
            result.push_str("\n  (none)");
        }
        for item in rows {
            write!(result, "\n  {}", row(item)?).unwrap();
        }
        return Some(result);
    }

    known_fields(value, &["added", "changed", "removed", "order"])?;
    if value.as_object()?.is_empty() {
        return None;
    }
    let mut has_changes = false;
    for (field, label) in [
        ("added", "Added"),
        ("changed", "Changed"),
        ("removed", "Removed"),
        ("order", "Order"),
    ] {
        let Some(group) = value.get(field) else {
            continue;
        };
        let entries = group.as_array()?;
        // An explicit empty order clears the previously published order.
        if entries.is_empty() && field != "order" {
            continue;
        }
        has_changes = true;
        write!(result, "\n  {label}").unwrap();
        if matches!(field, "removed" | "order") {
            let ids = entries
                .iter()
                .map(|id| Some(atom(id.as_str()?)))
                .collect::<Option<Vec<_>>>()?;
            if ids.is_empty() {
                result.push_str("\n    (none)");
            } else {
                write!(result, "\n    {}", ids.join(" ")).unwrap();
            }
        } else {
            for item in entries {
                write!(result, "\n    {}", row(item)?).unwrap();
            }
        }
    }
    if !has_changes {
        result.push_str("\n  (no changes)");
    }
    Some(result)
}

pub(super) fn apps(rows: &Value) -> Option<String> {
    rows.as_array()?;
    collection(rows, "Apps (app, name, state)", |row| {
        known_fields(row, &["app", "name", "running", "instances"])?;
        let id = quoted(row.get("app")?.as_str()?);
        let name = quoted(row.get("name")?.as_str()?);
        let state = match row.get("running")? {
            Value::Bool(true) => "running",
            Value::Bool(false) => "stopped",
            Value::Null => "unknown",
            _ => return None,
        };
        let mut line = format!("{id} {name} {state}");
        if let Some(count) = row.get("instances") {
            let count = count.as_u64()?;
            if state == "running" || count != 0 {
                write!(line, " instances={count}").unwrap();
            }
        }
        Some(line)
    })
}

pub(super) fn windows(rows: &Value) -> Option<String> {
    collection(rows, "Windows (bounds x,y,width,height)", |row| {
        known_fields(
            row,
            &["id", "title", "title_truncated", "visible", "bounds"],
        )?;
        let id = atom(row.get("id")?.as_str()?);
        let title = row.get("title")?;
        let title = if title.is_null() {
            "title=unknown".to_owned()
        } else {
            quoted(title.as_str()?)
        };
        let visible = if row.get("visible")?.as_bool()? {
            "visible"
        } else {
            "hidden"
        };
        let mut line = format!("{id} {title} {visible}");
        if row.get("title_truncated")?.as_bool()? {
            line.push_str(" title_truncated");
        }
        let bounds = row.get("bounds")?;
        match bounds {
            Value::Null => line.push_str(" bounds=unknown"),
            Value::Array(numbers) if numbers.len() == 4 && numbers.iter().all(Value::is_number) => {
                write!(line, " bounds={bounds}").unwrap();
            }
            _ => return None,
        }
        Some(line)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn app_ids_and_names_are_copyable_even_with_line_breaks_and_directional_controls() {
        let id = r#"C:\Example Apps\a.exe"#;
        let name = "\"Map\"\n\u{0085}\u{2028}\u{202e}  Changed";
        let rows = json!([{"app":id,"name":name,"running":true,"instances":2}]);
        let text = apps(&rows).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert_eq!(serde_json::from_str::<String>(&quoted(name)).unwrap(), name);
        assert!(text.ends_with(&format!(
            "{} {} running instances=2",
            quoted(id),
            quoted(name)
        )));
        assert!(text.contains("\\n\\u0085\\u2028\\u202e"));
        assert!(apps(&json!([{"app":"a","name":"A","running":true,"extra":1}])).is_none());
    }

    #[test]
    fn unproven_app_state_is_rendered_as_unknown() {
        let rows = json!([{"app":"a","name":"A","running":null,"instances":0}]);
        assert!(apps(&rows).unwrap().ends_with("\"a\" \"A\" unknown"));
    }

    #[test]
    fn windows_preserve_titles_visibility_bounds_and_delta_order() {
        let window =
            json!({"id":"w2","title":"","visible":false,"bounds":null,"title_truncated":false});
        let delta = json!({"added":[],"changed":[window],"removed":["w1"],"order":["w2"]});
        assert_eq!(windows(&delta).unwrap(),
            "Windows (bounds x,y,width,height)\n  Changed\n    w2 \"\" hidden bounds=unknown\n  Removed\n    w1\n  Order\n    w2");
        let window = json!({"id":"w2","title":"Name","visible":true,"bounds":[-1,2,3,4],"title_truncated":true});
        assert!(windows(&json!([window]))
            .unwrap()
            .contains("w2 \"Name\" visible title_truncated bounds=[-1,2,3,4]"));
        assert!(windows(&json!({"added":[],"future":true})).is_none());
        assert!(windows(
            &json!([{"id":"w1","title":null,"visible":true,"bounds":[1,2],"title_truncated":false}])
        )
        .is_none());
        assert!(windows(&json!([])).unwrap().ends_with("\n  (none)"));
        assert!(windows(&json!({"added":[],"changed":[],"removed":[]}))
            .unwrap()
            .ends_with("\n  (no changes)"));
        assert!(windows(&json!({"removed":["w2"],"order":[]}))
            .unwrap()
            .ends_with("\n  Order\n    (none)"));
    }
}
