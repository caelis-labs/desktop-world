//! Presentation at the MCP boundary. JavaScript and retained receipts use the original data.
use super::{element_text, list_text};
use serde_json::{Map, Value};

// A list is removed only after every row was rendered. Future or malformed
// fields keep their original JSON representation. Custom user results are opaque.
pub(super) fn render(data: &mut Value, direct_receipt: bool) -> Option<String> {
    let root = data.as_object_mut()?;
    let mut sections = Vec::new();
    if root.get("context_reset") == Some(&Value::Bool(false)) {
        root.remove("context_reset");
    }
    if root.contains_key("error") && !root.contains_key("execution_id") {
        root.remove("version");
    }
    // The same verification travels in a directly returned receipt and in
    // the trusted ledger. Keep one copy only when the ledger shows it in full.
    // Never rewrite arbitrary script values or rely on array position.
    let repeated = direct_receipt
        && root
            .get("result")
            .and_then(|r| r.get("verification"))
            .filter(|v| v["call"].is_u64())
            .is_some_and(|v| {
                root.get("effects")
                    .and_then(|e| e["verifications"].as_array())
                    .is_some_and(|items| items.contains(v))
            });
    if let Some(receipt) = root
        .get_mut("result")
        .filter(|_| direct_receipt)
        .and_then(Value::as_object_mut)
    {
        if repeated {
            receipt.remove("verification");
        }
        compact_receipt(receipt);
    }
    let error_message = root
        .get("error")
        .and_then(|e| e["message"].as_str())
        .map(str::to_owned);
    if let Some(failure) = root.get_mut("failure").and_then(Value::as_object_mut) {
        if failure.get("message").and_then(Value::as_str) == error_message.as_deref() {
            failure.remove("message");
        }
        failure.retain(|_, value| !value.is_null());
    }
    if let Some(coverage) = root.get_mut("coverage").and_then(Value::as_object_mut) {
        coverage.retain(|key, value| {
            !((key == "read_error_codes" && value.as_array().is_some_and(Vec::is_empty))
                || (key == "unreadable" && value.as_u64() == Some(0)))
        });
    }
    extract(root, "apps", list_text::apps, &mut sections);
    extract(
        root,
        "shutdown_errors",
        |rows| record_list(rows, "Shutdown errors"),
        &mut sections,
    );
    if let Some(view) = root.get_mut("view").and_then(Value::as_object_mut) {
        compact_view(view);
        extract(view, "windows", list_text::windows, &mut sections);
        extract(view, "elements", element_text::render, &mut sections);
    }
    extract(
        root,
        "output",
        |v| {
            v.as_array()?;
            list_text::collection(v, "Script output", |line| {
                Some(list_text::quoted(line.as_str()?))
            })
        },
        &mut sections,
    );
    if let Some(effects) = root.get_mut("effects").and_then(Value::as_object_mut) {
        for (key, title) in [
            ("issues", "Action issues"),
            ("acknowledgements", "Action acknowledgements"),
        ] {
            extract(effects, key, |rows| record_list(rows, title), &mut sections);
        }
    }
    if let Some(selector) = data
        .pointer_mut("/failure/diagnostics/selector")
        .and_then(Value::as_object_mut)
    {
        extract(
            selector,
            "candidates",
            |rows| record_list(rows, "Selector candidates"),
            &mut sections,
        );
    }
    if sections.is_empty() {
        return None;
    }
    Some(format!(
        "{}\n\n{}",
        list_text::escape_layout(&data.to_string()),
        sections.join("\n\n")
    ))
}

fn compact_receipt(receipt: &mut Map<String, Value>) {
    if receipt
        .get("outcome")
        .is_some_and(|outcome| outcome["dispatch"] == "dispatched")
        && receipt.get("interruption").is_some_and(Value::is_null)
        && receipt.get("provider_outcome") == receipt.get("outcome")
    {
        receipt.remove("provider_outcome");
    }
    for field in ["outcome", "provider_outcome"] {
        if let Some(outcome) = receipt.get_mut(field).and_then(Value::as_object_mut) {
            if outcome.get("error").is_some_and(Value::is_null) {
                outcome.remove("error");
            }
        }
    }
    for key in ["interruption", "provider_outcome"] {
        if receipt.get(key).is_some_and(Value::is_null) {
            receipt.remove(key);
        }
    }
}

fn extract(
    parent: &mut Map<String, Value>,
    key: &str,
    render: impl FnOnce(&Value) -> Option<String>,
    sections: &mut Vec<String>,
) {
    if let Some(text) = parent.get(key).and_then(render) {
        parent.remove(key);
        sections.push(text);
    }
}

fn record_list(rows: &Value, title: &str) -> Option<String> {
    rows.as_array()?;
    list_text::collection(rows, title, |row| {
        let mut fields = Vec::new();
        for (key, value) in row.as_object()? {
            let text = match value {
                Value::String(s) => list_text::quoted(s),
                Value::Bool(_) | Value::Number(_) | Value::Null => value.to_string(),
                _ => return None,
            };
            fields.push(format!("{}={text}", list_text::atom(key)));
        }
        (!fields.is_empty()).then(|| fields.join(" "))
    })
}

fn compact_view(view: &mut Map<String, Value>) {
    if let Some(s) = view.get_mut("semantics").and_then(Value::as_object_mut) {
        if s.get("reason").is_some_and(Value::is_null) {
            s.remove("reason");
        }
        if (s.get("complete") == Some(&Value::Bool(true))
            && s.get("has_more") == Some(&Value::Bool(false)))
            || (s.get("next").is_some_and(Value::is_string)
                && s.get("has_more") == Some(&Value::Bool(true)))
        {
            s.remove("has_more");
        }
    }
    if let Some(c) = view.get_mut("coverage").and_then(Value::as_object_mut) {
        // Preserve filtered candidates, even when the supported list is empty.
        if c.get("complete_within_scope").and_then(Value::as_bool) == Some(true)
            && !c.contains_key("read_error_codes")
        {
            if let (Some(total), Some(supported), Some(excluded)) = (
                c.get("candidate_count").and_then(Value::as_u64),
                c.get("supported_count").and_then(Value::as_u64),
                c.get("excluded_count").and_then(Value::as_u64),
            ) {
                if supported.checked_add(excluded) == Some(total) {
                    c.remove("candidate_count");
                }
                if excluded == 0 {
                    c.remove("excluded_count");
                    c.remove("excludes");
                }
            }
        }
        if c.get("windows_truncated") == Some(&Value::Bool(false)) {
            if c.get("supported_count") == c.get("windows_returned") {
                c.remove("supported_count");
            }
            c.remove("windows_truncated");
            c.remove("windows_returned");
        }
        if c.get("status").and_then(Value::as_str) == Some("available")
            && c.get("complete_within_scope") == Some(&Value::Bool(true))
        {
            c.remove("status");
        }
        if c.get("associated_count").and_then(Value::as_u64) == Some(0) {
            c.remove("associated_count");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_an_identical_visible_protocol_verification_is_shown_once() {
        let check = json!({"call":2,"predicate":"appeared","before":"absent","after":"present","status":"satisfied"});
        let data = json!({"result":{"verification":check,"outcome":{"dispatch":"dispatched"}},
            "effects":{"verifications":[{"call":1},check]}});
        let mut rendered = data.clone();
        render(&mut rendered, true);
        assert!(rendered["result"].get("verification").is_none());
        assert_eq!(rendered["effects"], data["effects"]);
        assert_eq!(rendered["result"]["outcome"], data["result"]["outcome"]);
        let mut custom = data.clone();
        render(&mut custom, false);
        assert_eq!(custom, data);
        for checks in [
            json!([]),
            json!([{"call":2,"status":"unknown"}]),
            Value::Null,
        ] {
            let mut changed = data.clone();
            changed["effects"]["verifications"] = checks;
            render(&mut changed, true);
            assert_eq!(changed["result"]["verification"], check);
        }
    }

    #[test]
    fn shutdown_errors_keep_nested_details_and_native_line_breaks() {
        let mut errors = json!({"shutdown_errors":[{"code":"cleanup_failed","message":"line\n2"}]});
        let text = render(&mut errors, false).unwrap();
        assert_eq!(
            text,
            "{}\n\nShutdown errors\n  code=\"cleanup_failed\" message=\"line\\n2\""
        );
        let mut nested = json!({"apps":[], "shutdown_errors":[{"code":"cleanup_failed","details":{"partial":true}}]});
        let text = render(&mut nested, false).unwrap();
        assert!(text.contains("\n\nApps"));
        assert_eq!(nested["shutdown_errors"][0]["details"]["partial"], true);
    }

    #[test]
    fn provider_rejections_and_late_receipts_retain_their_source() {
        for dispatch in ["not_dispatched", "unknown"] {
            let outcome = json!({"dispatch":dispatch,"evidence":{"kind":"unverified"}});
            let mut receipt =
                json!({"outcome":outcome,"provider_outcome":outcome,"interruption":null});
            compact_receipt(receipt.as_object_mut().unwrap());
            assert_eq!(receipt["provider_outcome"], outcome);
        }
        let mut interrupted = json!({"outcome":{"dispatch":"unknown"},
            "provider_outcome":{"dispatch":"dispatched"},"interruption":{"code":"cancelled"}});
        compact_receipt(interrupted.as_object_mut().unwrap());
        assert_eq!(interrupted["provider_outcome"]["dispatch"], "dispatched");
        assert_eq!(interrupted["interruption"]["code"], "cancelled");
    }

    #[test]
    fn empty_inventory_keeps_evidence_of_filtered_windows_and_partial_reads() {
        let coverage = json!({"scope":"same_process_standard_windows","status":"empty_within_scope",
            "complete_within_scope":true,"candidate_count":2,"excluded_count":2,
            "supported_count":0,"excludes":["non_standard_windows"],
            "windows_returned":0,"windows_truncated":false});
        let mut view = json!({"coverage":coverage});
        compact_view(view.as_object_mut().unwrap());
        let summary = &view["coverage"];
        assert_eq!(summary["excluded_count"], 2);
        assert_eq!(summary["excludes"], coverage["excludes"]);
        assert_eq!(summary["status"], "empty_within_scope");
        assert!(summary.get("candidate_count").is_none());

        let mut partial = json!({"coverage":coverage});
        partial["coverage"]["read_error_codes"] = json!(["inventory_read_failed"]);
        compact_view(partial.as_object_mut().unwrap());
        assert_eq!(partial["coverage"]["candidate_count"], 2);
        assert_eq!(
            partial["coverage"]["read_error_codes"],
            json!(["inventory_read_failed"])
        );
    }
}
