//! Model-facing execution summary, derived from the original retained receipt.
//! This boundary never changes admission, execution status or recovery records.
use super::Reply;
use serde_json::{json, Map, Value};

pub(super) fn returns_protocol_receipt(record: &Value) -> bool {
    if record["value"]["returned_action"] != true {
        return false;
    }
    let Some(step) = record["script"]["steps"]
        .as_array()
        .and_then(|steps| steps.iter().rev().find(|step| step["receipt"].is_object()))
    else {
        return false;
    };
    let mut receipt = step["receipt"].clone();
    super::wire::hide_delivery(&mut receipt);
    if let Some(sample) = step.get("verification") {
        receipt["verification"] = sample.clone();
    }
    receipt == record["value"]["result"]
}

pub(super) fn mcp_execution(reply: Reply) -> Reply {
    execution_projection(reply, true)
}

#[cfg(test)]
pub(super) fn execution(reply: Reply) -> Reply {
    let agent_surface = reply.data["value"]["agent_protocol"] == true;
    execution_projection(reply, agent_surface)
}

fn execution_projection(mut reply: Reply, agent_surface: bool) -> Reply {
    // Pre-admission errors have no execution identity or retained ledger.
    if !reply.data["execution_id"].is_string() {
        return reply;
    }
    if agent_surface {
        let original = &reply.data;
        let value = &original["value"];
        let summary = original["script"]["steps"]
            .as_array()
            .map(|steps| summarize(steps));
        let mut compact = json!({"app":original["app"],"execution_id":original["execution_id"],"status":original["status"]});
        let returned_scene = returns_snapshot(value);
        if shows_view(value, reply.is_error) {
            compact["view"] = model_view(value["view"].clone(), reply.image.is_some());
        } else if reply.image.is_some() || value["view"]["image"]["error"].is_object() {
            compact["image"] = value["view"]["image"].clone();
        }
        if let Some(observation) = value.get("observation") {
            compact["observation"] = observation.clone();
        }
        if !value["result"].is_null() && !returned_scene {
            compact["result"] = value["result"].clone();
        }
        if value["console"].as_array().is_some_and(|v| !v.is_empty()) {
            compact["output"] = value["console"].clone();
        }
        if value["console_truncated"] == true {
            compact["output_truncated"] = json!(true);
        }
        if let Some(summary) = summary {
            if summary["actions"].is_object() {
                compact["effects"] = json!({"dispatch":summary["actions"]["dispatch"]});
                if summary["actions"]["interrupted"] != 0 {
                    compact["effects"]["interrupted"] = summary["actions"]["interrupted"].clone();
                }
                let acknowledgements: Vec<_> = original["script"]["steps"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(action_acknowledgement)
                    .collect();
                if !acknowledgements.is_empty() {
                    compact["effects"]["acknowledgements"] = json!(acknowledgements);
                }
            }
        }
        if let Some(steps) = original["script"]["steps"].as_array() {
            let mut verifications: Vec<_> =
                steps.iter().filter_map(|s| s.get("verification")).collect();
            if !verifications.is_empty() {
                if !compact["effects"].is_object() {
                    compact["effects"] = json!({});
                }
                if verifications.len() > 8 {
                    compact["effects"]["verifications_omitted"] = json!(verifications.len() - 8);
                    if let Some(i) = verifications
                        .iter()
                        .rposition(|v| v["status"] != "satisfied")
                        .filter(|i| *i >= 8)
                    {
                        verifications[7] = verifications[i];
                    }
                    verifications.truncate(8);
                }
                compact["effects"]["verifications"] = json!(verifications);
            }
            let mut issues = steps.iter().filter_map(action_issue);
            let shown: Vec<_> = issues.by_ref().take(8).collect();
            if !shown.is_empty() {
                if !compact["effects"].is_object() {
                    compact["effects"] = json!({});
                }
                compact["effects"]["issues"] = json!(shown);
                let omitted = issues.count();
                if omitted > 0 {
                    compact["effects"]["issues_omitted"] = json!(omitted);
                }
            }
        }
        // Routes and delivery reasons remain in the retained diagnostic
        // ledger. Errors below still expose an unconfirmed cleanup.
        for key in [
            "error",
            "shutdown_error",
            "shutdown_errors",
            "context_reset",
        ] {
            if original.get(key).is_some_and(|v| !v.is_null()) {
                compact[key] = original[key].clone();
            }
        }
        if compact["error"]["code"] == "closed" && compact["shutdown_error"].is_object() {
            // A fenced final observation must not hide the specific cleanup
            // failure behind its secondary closed-context error.
            compact["error"] = compact["shutdown_error"].clone();
        }
        if original["payload_expired"] == true {
            compact["payload_expired"] = json!(true);
        }
        if let Some(failure) = public_failure(&original["script"]) {
            if compact["error"]["code"] == "permission_required" {
                if let Some(details) = failure_step(&original["script"], &failure)
                    .and_then(|step| step["error"].get("details"))
                {
                    compact["error"]["details"] = details.clone();
                }
            }
            compact["failure"] = failure;
        }
        reply.data = compact;
        return reply;
    }
    if let Some(script) = reply.data.get_mut("script").and_then(Value::as_object_mut) {
        if let Some(steps) = script.get("steps").and_then(Value::as_array) {
            let summary = summarize(steps);
            script.remove("steps");
            script.insert("summary".into(), summary);
        }
    }
    let data = reply.data.as_object_mut().expect("execution record object");
    data.remove("app_ref");
    data.remove("operation");
    if data.get("receipt").is_some_and(Value::is_null) {
        data.remove("receipt");
    }
    reply
}

fn model_view(mut view: Value, attached_image: bool) -> Value {
    if attached_image && view["kind"] == "unchanged" {
        view["comparison_scope"] = json!("structure");
    }
    // Keep explicit nulls on changed rows so clients that merge a delta can
    // clear an earlier field. JS snapshots and explicit results stay faithful.
    let rows = if view["kind"] == "full" {
        view.get_mut("elements")
    } else {
        view.get_mut("elements")
            .and_then(|delta| delta.get_mut("added"))
    };
    if let Some(rows) = rows.and_then(Value::as_array_mut) {
        for row in rows.iter_mut().filter_map(Value::as_object_mut) {
            row.retain(|key, value| !(value.is_null() && matches!(key.as_str(), "name" | "value")));
        }
    }
    view
}

fn failure_step<'a>(script: &'a Value, failure: &Value) -> Option<&'a Value> {
    let call = failure["call"].as_u64()?;
    let operation = failure["operation"].as_str()?;
    script["steps"]
        .as_array()?
        .iter()
        .find(|step| step["number"].as_u64() == Some(call) && step["operation"] == operation)
}

fn public_failure(script: &Value) -> Option<Value> {
    let recorded = script.get("failure")?.as_object()?;
    let mut failure = Value::Object(
        ["kind", "message", "line", "operation", "code", "call"]
            .into_iter()
            .filter_map(|key| recorded.get(key).map(|value| (key.into(), value.clone())))
            .collect(),
    );
    if let Some(step) = failure_step(script, &failure) {
        let receipt = &step["receipt"];
        let outcome = &receipt["outcome"];
        if let Some(dispatch) = dispatch_state(&outcome["dispatch"]) {
            failure["dispatch"] = json!(dispatch);
        }
        let mut diagnostics = Map::new();
        if let Some(kind @ ("confirmed" | "mismatch" | "unverified")) =
            outcome["evidence"]["kind"].as_str()
        {
            diagnostics.insert("evidence".into(), json!(kind));
        }
        if receipt["interruption"].is_object() {
            diagnostics.insert("interrupted".into(), json!(true));
        }
        if let Some(dispatch) = dispatch_state(&receipt["provider_outcome"]["dispatch"]) {
            diagnostics.insert("provider_dispatch".into(), json!(dispatch));
        }
        let resolution = &step["resolution"];
        if resolution["kind"] == "input_policy" {
            diagnostics.insert("stage".into(), resolution["stage"].clone());
        }
        let startup = &resolution["startup"]["outcome"];
        if let Some(dispatch) = dispatch_state(&startup["dispatch"]) {
            diagnostics.insert(
                "startup".into(),
                json!({"dispatch":dispatch,"evidence":startup["evidence"]["kind"]}),
            );
        }
        let preparation = &resolution["focus_preparation"];
        if preparation["attempted"] == true {
            let mut focus = json!({"attempted":true});
            if let Some(dispatch) = dispatch_state(&preparation["receipt"]["outcome"]["dispatch"]) {
                focus["dispatch"] = json!(dispatch);
            }
            diagnostics.insert("focus_preparation".into(), focus);
        }
        if matches!(
            resolution["kind"].as_str(),
            Some("element" | "element_condition")
        ) {
            if let Some(stage @ ("window" | "within" | "target" | "verify")) =
                resolution["stage"].as_str()
            {
                diagnostics.insert("stage".into(), json!(stage));
            }
            diagnostics.insert("selector".into(), selector_diagnostics(resolution));
        }
        if !diagnostics.is_empty() {
            failure["diagnostics"] = Value::Object(diagnostics);
        }
    }
    Some(failure)
}

fn dispatch_state(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|state| matches!(*state, "not_dispatched" | "dispatched" | "unknown"))
}

fn selector_diagnostics(resolution: &Value) -> Value {
    let mut diagnostic = json!({});
    for key in ["attempts", "pages", "matches"] {
        if let Some(count) = resolution[key].as_u64() {
            diagnostic[key] = json!(count);
        }
    }
    if let Some(
        status @ ("ambiguous" | "unproven" | "not_found" | "not_ready" | "read_failed"
        | "interrupted" | "timeout" | "resolved" | "unsupported"),
    ) = resolution["status"].as_str()
    {
        diagnostic["status"] = json!(status);
    }
    if let Some(gap @ ("name_incomplete" | "enabled_unreadable" | "value_incomplete")) =
        resolution["proof_gap"].as_str()
    {
        diagnostic["proof_gap"] = json!(gap);
    } else if resolution["status"] == "unproven" {
        // Expose only stable categories. Provider diagnostics can include
        // process details or app content that doesn't belong in the reply.
        if let Some(
            reason @ ("ownership_unproven"
            | "node_unavailable"
            | "tree_changed"
            | "content_unproven"
            | "unsupported_semantic_tree"
            | "geometry_unavailable"
            | "depth_limit"
            | "text_limit"
            | "scan_limit"
            | "frontier_limit"),
        ) = resolution["coverage"]["reason"].as_str()
        {
            diagnostic["proof_gap"] = json!(reason);
        }
    }
    if let Some(complete) = resolution["coverage"]["complete"].as_bool() {
        diagnostic["complete"] = json!(complete);
    }
    if let Some(candidates) = resolution["candidates"].as_array() {
        diagnostic["candidates"] = json!(candidates
            .iter()
            .take(2)
            .map(|candidate| {
                let mut compact = json!({});
                if candidate["text_truncated"] == true {
                    compact["text_truncated"] = json!(true);
                }
                for key in ["role", "name", "label"] {
                    if let Some(text) = candidate[key].as_str() {
                        let preview: String = text.chars().take(120).collect();
                        if preview.len() < text.len() {
                            compact["text_truncated"] = json!(true);
                        }
                        compact[key] = json!(preview);
                    }
                }
                if resolution["status"] == "ambiguous" {
                    if let Some(text) = candidate["context"]
                        .as_str()
                        .filter(|s| !s.trim().is_empty() && s.chars().count() <= 80)
                    {
                        compact["context"] = json!(text);
                    }
                }
                if let Some(enabled) = candidate["enabled"].as_bool() {
                    compact["enabled"] = json!(enabled);
                }
                compact
            })
            .collect::<Vec<_>>());
        if diagnostic["candidates"].to_string().len() > 2048 {
            for item in diagnostic["candidates"].as_array_mut().unwrap() {
                item.as_object_mut().unwrap().remove("context");
            }
        }
    }
    if let Some(scope @ ("window" | "menu")) = resolution["scope"].as_str() {
        diagnostic["scope"] = json!(scope);
        if resolution["status"] == "ambiguous" {
            let mut query = json!({"full":true,"scope":scope});
            for (key, maximum) in [("role", 64), ("text", 256)] {
                if let Some(text) = resolution["observation_query"][key]
                    .as_str()
                    .filter(|text| !text.is_empty() && text.chars().count() <= maximum)
                {
                    query[key] = json!(text);
                }
            }
            diagnostic["recovery"] = json!({
                "source":format!("await app.look({query});"),
                "hint":"If still running, inspect IDs and context. Keep all constraints."
            });
        }
    }
    diagnostic
}

pub(super) fn shows_view(value: &Value, failed: bool) -> bool {
    value["view"].is_object()
        && (failed
            || value["result"].is_null()
            || value["returned_action"] == true
            || returns_snapshot(value))
}

fn action_issue(step: &Value) -> Option<Value> {
    let operation = step["operation"].as_str()?.strip_prefix("scene.")?;
    if !super::operations::find(operation).is_some_and(|op| op.action) {
        return None;
    }
    let outcome = &step["receipt"]["outcome"];
    let dispatch = dispatch_state(&outcome["dispatch"]);
    let code = step["error"]["code"]
        .as_str()
        .or_else(|| outcome["error"]["code"].as_str());
    if dispatch != Some("unknown") && code.is_none() && outcome["evidence"]["kind"] != "mismatch" {
        return None;
    }
    let mut issue = json!({"call":step["number"],"operation":step["operation"]});
    if let Some(dispatch) = dispatch {
        issue["dispatch"] = json!(dispatch);
    }
    if let Some(code) = code {
        issue["code"] = json!(code);
    }
    if outcome["evidence"]["kind"] == "mismatch" {
        issue["evidence"] = json!("mismatch");
    }
    Some(issue)
}

fn returns_snapshot(value: &Value) -> bool {
    value
        .get("snapshot")
        .is_some_and(|snapshot| same_json(&value["result"], snapshot))
}

fn action_acknowledgement(step: &Value) -> Option<Value> {
    let outcome = &step["receipt"]["outcome"];
    let evidence = &outcome["evidence"];
    let mut acknowledgement = json!({"call":step["number"],"operation":step["operation"]});
    if evidence["kind"] == "confirmed" {
        acknowledgement["confirmed"] = evidence["postcondition"].clone();
    } else if let Some(code) = outcome["error"]["code"].as_str().filter(|code| {
        outcome["dispatch"] != "not_dispatched" && *code == "text_delivery_unconfirmed"
    }) {
        acknowledgement["error"] = json!(code);
    } else {
        return None;
    }
    Some(acknowledgement)
}

// JavaScript's JSON round trip changes integral floats such as window bounds
// from 16.0 to 16. Compare their values without rounding distinct large integers.
fn same_json(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => {
            a == b || integer_float_eq(a, b) || integer_float_eq(b, a)
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_json(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, a)| b.get(key).is_some_and(|b| same_json(a, b)))
        }
        _ => left == right,
    }
}

fn integer_float_eq(integer: &serde_json::Number, float: &serde_json::Number) -> bool {
    let Some(integer) = integer
        .as_i64()
        .map(i128::from)
        .or_else(|| integer.as_u64().map(i128::from))
    else {
        return false;
    };
    let Some(float) = float.as_f64().filter(|_| float.is_f64()) else {
        return false;
    };
    // i128 covers every JSON i64/u64. Even a saturating float cast remains
    // outside that range, so u64::MAX cannot be mistaken for its rounded float.
    float.fract() == 0.0 && float as i128 == integer
}

fn summarize(steps: &[Value]) -> Value {
    let mut summary = json!({"steps":steps.len(),"failed":0,"pending":0,"incomplete_reads":0});
    let mut failed = 0;
    let mut pending = 0;
    let mut incomplete_reads = 0;
    let mut recovered_incomplete_reads = 0;
    let mut unrecovered_discoveries = Vec::new();
    let mut dispatch = Map::new();
    let mut evidence = Map::new();
    let mut provider_dispatch = Map::new();
    let mut provider_evidence = Map::new();
    let mut interrupted = 0;
    let mut delivery_routes = Map::new();
    let mut delivery_reasons = Map::new();
    let mut deliveries = 0;
    let mut preparations = 0;
    let mut preparation_dispatch = Map::new();
    let mut preparation_evidence = Map::new();
    let mut preparation_interrupted = 0;
    for step in steps {
        // Preparatory focus is a real effect, separate from the requested
        // action. Aggregate every retained preparation, not just the last one;
        // never expose private native delivery routes in the public facade.
        let preparation = &step["resolution"]["focus_preparation"];
        if preparation["attempted"] == true {
            preparations += 1;
            let receipt = &preparation["receipt"];
            count(&mut preparation_dispatch, &receipt["outcome"]["dispatch"]);
            count(
                &mut preparation_evidence,
                &receipt["outcome"]["evidence"]["kind"],
            );
            preparation_interrupted += usize::from(!receipt["interruption"].is_null());
        }
        if step["resolution"].is_object() {
            summary["last_resolution"] = json!({"number":step["number"],"operation":step["operation"],
                "resolution":resolution_summary(&step["resolution"])});
        }
        failed += usize::from(!step["error"].is_null());
        pending += usize::from(step["status"] != "completed");
        let inventory_incomplete = incomplete_inventory(&step["inventory"]);
        let discovery_incomplete = incomplete_discovery(&step["discovery"]);
        let incomplete = inventory_incomplete || discovery_incomplete;
        incomplete_reads += usize::from(incomplete);
        let receipt = &step["receipt"];
        if receipt.is_object() || !step["error"].is_null() || step["status"] != "completed" {
            // A later read cannot justify proceeding past an action or failure
            // that happened while earlier discovery was still incomplete.
            unrecovered_discoveries.clear();
        } else if step["operation"] == "observe" {
            let discovery = &step["discovery"];
            if let Some((window, observation)) = discovery_refs(discovery) {
                if discovery_incomplete {
                    unrecovered_discoveries.push((window, observation));
                } else if discovery["complete"] == true && discovery["has_more"] == false {
                    unrecovered_discoveries.retain(|(previous_window, previous_observation)| {
                        let recovered =
                            *previous_window == window && *previous_observation != observation;
                        recovered_incomplete_reads += usize::from(recovered);
                        !recovered
                    });
                }
            }
        }
        if receipt.is_object() {
            count(&mut dispatch, &receipt["outcome"]["dispatch"]);
            // A refused payload has no uncertain action effect. Keep confirmed
            // no-op postconditions, and all dispatched/unknown evidence. The
            // original unmodified receipt remains in the diagnostic ledger.
            if receipt["outcome"]["dispatch"] != "not_dispatched"
                || receipt["outcome"]["evidence"]["kind"] != "unverified"
            {
                count(&mut evidence, &receipt["outcome"]["evidence"]["kind"]);
            }
            if receipt["provider_outcome"].is_object() {
                count(
                    &mut provider_dispatch,
                    &receipt["provider_outcome"]["dispatch"],
                );
                count(
                    &mut provider_evidence,
                    &receipt["provider_outcome"]["evidence"]["kind"],
                );
            }
            interrupted += usize::from(!receipt["interruption"].is_null());
            // Count one provider record per action; uncertainty wrappers may
            // carry the same delivery but must not double-count its native path.
            let delivery = if receipt["provider_outcome"]["delivery"].is_object() {
                &receipt["provider_outcome"]["delivery"]
            } else {
                &receipt["outcome"]["delivery"]
            };
            if delivery.is_object() {
                deliveries += 1;
                if delivery["route"].is_string() {
                    count(&mut delivery_routes, &delivery["route"]);
                }
                if delivery["reason"].is_string() {
                    count(&mut delivery_reasons, &delivery["reason"]);
                }
                let mut sample = json!({"number":step["number"],"operation":step["operation"]});
                for field in ["outcome", "provider_outcome"] {
                    if receipt[field]["delivery"].is_object() {
                        sample[field] = receipt[field]["delivery"].clone();
                    }
                }
                summary["last_delivery"] = sample;
            }
        }
        if !step["error"].is_null()
            || step["status"] != "completed"
            || outcome_issue(&receipt["outcome"])
            || outcome_issue(&receipt["provider_outcome"])
            || !receipt["interruption"].is_null()
            || incomplete
        {
            // One diagnostic sample, never a replacement for all earlier issues.
            summary["last_issue"] = json!({
                "number":step["number"],"line":step["line"],
                "operation":step["operation"],"status":step["status"],
                "error":step["error"],"receipt":receipt
            });
            if inventory_incomplete {
                // A successful read can still omit an unavailable app member.
                // Preserve that evidence even if JS returned only its windows.
                summary["last_issue"]["inventory"] = step["inventory"].clone();
            }
            if discovery_incomplete {
                summary["last_issue"]["discovery"] = step["discovery"].clone();
            }
            if step["resolution"].is_object() {
                summary["last_issue"]["resolution"] = step["resolution"].clone();
            }
        }
    }
    if preparations > 0 {
        summary["focus_preparation"] = json!({"attempted":preparations,
            "dispatch":preparation_dispatch,"evidence":preparation_evidence,
            "interrupted":preparation_interrupted});
    }
    summary["failed"] = json!(failed);
    summary["pending"] = json!(pending);
    summary["incomplete_reads"] = json!(incomplete_reads);
    if recovered_incomplete_reads > 0 {
        summary["recovered_incomplete_reads"] = json!(recovered_incomplete_reads);
    }
    if !dispatch.is_empty() {
        summary["actions"] = json!({"dispatch":dispatch,"evidence":evidence,
            "provider_dispatch":provider_dispatch,"provider_evidence":provider_evidence,
            "interrupted":interrupted});
        if deliveries > 0 {
            summary["actions"]["delivery"] = json!({"reported":deliveries,
                "routes":delivery_routes,"reasons":delivery_reasons});
        }
    }
    summary
}

fn resolution_summary(resolution: &Value) -> Value {
    let mut compact = Map::new();
    for key in [
        "kind", "status", "state", "attempts", "pages", "matches", "samples",
    ] {
        if let Some(value) = resolution.get(key) {
            compact.insert(key.into(), value.clone());
        }
    }
    let preparation = &resolution["focus_preparation"];
    if preparation.is_object() {
        let mut sample = Map::new();
        if let Some(attempted) = preparation.get("attempted") {
            sample.insert("attempted".into(), attempted.clone());
        }
        let receipt = &preparation["receipt"];
        let outcome = &receipt["outcome"];
        if let Some(dispatch) = outcome.get("dispatch") {
            sample.insert("dispatch".into(), dispatch.clone());
        }
        let delivery = if receipt["provider_outcome"]["delivery"].is_object() {
            &receipt["provider_outcome"]["delivery"]
        } else {
            &outcome["delivery"]
        };
        if delivery.is_object() {
            sample.insert("delivery".into(), delivery.clone());
        }
        if let Some(code) = outcome["error"].get("code") {
            sample.insert("error_code".into(), code.clone());
        }
        // Preparation is distinct from the requested semantic action; retain
        // its delivery without adding it to the original action counters.
        compact.insert("focus_preparation".into(), Value::Object(sample));
    }
    Value::Object(compact)
}

fn incomplete_inventory(inventory: &Value) -> bool {
    inventory.is_object()
        && (inventory["coverage"]["complete_within_scope"] == false
            || inventory["coverage"]["status"] == "partial"
            || inventory["coverage"]["status"] == "unproven"
            || inventory["diagnostics"]["errors"]
                .as_array()
                .is_some_and(|errors| !errors.is_empty()))
}

fn incomplete_discovery(discovery: &Value) -> bool {
    discovery.is_object() && discovery["complete"] == false && discovery["has_more"] == false
}

fn discovery_refs(discovery: &Value) -> Option<(&str, &str)> {
    Some((
        discovery["window_ref"].as_str().filter(|s| !s.is_empty())?,
        discovery["observation_ref"]
            .as_str()
            .filter(|s| !s.is_empty())?,
    ))
}

fn count(counts: &mut Map<String, Value>, kind: &Value) {
    // Missing evidence is not proof that an operation was never dispatched.
    let entry = counts
        .entry(kind.as_str().unwrap_or("unrecorded"))
        .or_insert(json!(0));
    *entry = json!(entry.as_u64().expect("summary counter") + 1);
}

fn outcome_issue(outcome: &Value) -> bool {
    outcome.is_object()
        && (!outcome["error"].is_null()
            || outcome["dispatch"] == "unknown"
            || outcome["evidence"]["kind"] == "mismatch")
}

#[cfg(test)]
mod tests {
    #[test]
    fn refused_payload_has_no_unknown_action_effect_but_confirmed_noop_is_kept() {
        let steps: Vec<_> = [("not_dispatched", "unverified"), ("dispatched", "unverified"),
            ("unknown", "unverified"), ("not_dispatched", "confirmed")].into_iter().map(|(dispatch,evidence)|
            serde_json::json!({"status":"completed","operation":"press","error":null,
                "receipt":{"outcome":{"dispatch":dispatch,"evidence":{"kind":evidence}},"interruption":null}})).collect();
        let value = super::summarize(&steps);
        assert_eq!(
            value["actions"]["dispatch"],
            serde_json::json!({"not_dispatched":2,"dispatched":1,"unknown":1})
        );
        assert_eq!(
            value["actions"]["evidence"],
            serde_json::json!({"unverified":2,"confirmed":1})
        );
        assert_eq!(
            steps[0]["receipt"]["outcome"]["evidence"]["kind"],
            "unverified"
        );
    }
    use super::*;
    use std::sync::Arc;

    #[test]
    fn compact_elements_preserve_delta_clears() {
        let element = json!({"id":"w1.e1","role":"button","name":null,"value":null});
        let added = json!({"id":"w1.e1","role":"button"});
        let full = model_view(json!({"kind":"full","elements":[element]}), false);
        assert_eq!(full["elements"][0], added);
        let delta = model_view(
            json!({"kind":"delta","elements":{"added":[element],"changed":[element]}}),
            false,
        );
        assert_eq!(delta["elements"]["added"][0], added);
        assert_eq!(delta["elements"]["changed"][0], element);
    }

    #[test]
    fn verification_summary_uses_only_the_ledger_and_keeps_the_last_failure() {
        let steps = (1..=14)
            .map(|call| {
                json!({"number":call,"operation":"scene.click","status":"completed",
            "verification":{"call":call,"predicate":"appeared","before":"absent","after":"unknown",
                "status":if call==9 || call==13 {"unknown"} else {"satisfied"}},
            "receipt":{"outcome":{"dispatch":"dispatched","evidence":{"kind":"unverified"}}}})
            })
            .collect();
        let mut raw = successful_execution(steps);
        raw.data["value"]["result"] = json!({"effects":{"verifications":[{"call":666}]}});
        let projected = mcp_execution(raw);
        let rows = projected.data["effects"]["verifications"]
            .as_array()
            .unwrap();
        assert_eq!(rows.len(), 8);
        assert_eq!(rows.last().unwrap()["call"], 13);
        assert_eq!(projected.data["effects"]["verifications_omitted"], 6);
        assert_eq!(projected.data["effects"]["dispatch"]["dispatched"], 14);
        assert_eq!(
            projected.data["result"]["effects"]["verifications"][0]["call"],
            666
        );
    }

    #[test]
    fn bounded_issues_keep_call_numbers_and_count_omissions() {
        let steps = (1..=11).map(|number| json!({"number":number,"operation":"scene.click",
            "status":"completed","receipt":{"outcome":{"dispatch":"unknown","evidence":{"kind":"unverified"}}}})).collect();
        let reply = mcp_execution(successful_execution(steps));
        assert_eq!(reply.data["effects"]["dispatch"]["unknown"], 11);
        let issues = reply.data["effects"]["issues"].as_array().unwrap();
        assert_eq!(issues.len(), 8);
        assert_eq!(issues.last().unwrap()["call"], 8);
        assert_eq!(reply.data["effects"]["issues_omitted"], 3);
    }

    #[test]
    fn returned_views_coalesce_numeric_storage_without_losing_distinct_task_results() {
        for (returned, native, coalesced) in [
            (json!([16, -16, 0]), json!([16.0, -16.0, -0.0]), true),
            (json!(i64::MIN), json!(i64::MIN as f64), true),
            (json!(1_u64 << 63), json!((1_u64 << 63) as f64), true),
            (
                json!(9_007_199_254_740_993_u64),
                json!(9_007_199_254_740_992_f64),
                false,
            ),
            (json!(u64::MAX), json!(u64::MAX as f64), false),
            (json!(i64::MIN + 1), json!(i64::MIN as f64), false),
            (json!(1), json!(1.5), false),
            (json!("16"), json!(16.0), false),
            (json!([1]), json!([1, 2]), false),
            (json!({"custom":1}), json!({"native":1.0}), false),
        ] {
            let result = json!({"windows":[{"bounds":returned}]});
            let view = json!({"windows":[{"bounds":native}]});
            let mut reply = successful_execution(vec![]);
            reply.data["value"] =
                json!({"agent_protocol":true,"result":result,"view":view,"snapshot":view});
            let projected = execution(reply);
            assert_eq!(projected.data.get("view"), coalesced.then_some(&view));
            assert_eq!(
                projected.data.get("result").is_none(),
                coalesced,
                "{result} / {view}"
            );
            if !coalesced {
                assert_eq!(projected.data["result"], result);
            }
        }
    }

    #[test]
    fn mcp_failure_survives_payload_eviction_without_exposing_the_ledger() {
        let reply = Reply::plain(json!({
            "execution_id":"execution_evicted","app":"example.app","status":"completed",
            "value":null,"payload_expired":true,"script":{
                "failure":{"call":2,"operation":"scene.click","code":"fixture_failure"},
                "steps":[{"number":2,"operation":"scene.click","status":"completed",
                    "error":{"code":"fixture_failure","details":{"element_ref":"private"}},
                    "receipt":{"outcome":{"dispatch":"unknown","evidence":{"kind":"unverified"}}}
                }]
            }
        }));
        let projected = mcp_execution(reply);
        assert_eq!(projected.data["payload_expired"], true);
        assert_eq!(projected.data["failure"]["call"], 2);
        assert_eq!(projected.data["failure"]["operation"], "scene.click");
        assert_eq!(projected.data["failure"]["dispatch"], "unknown");
        assert_eq!(projected.data["effects"]["dispatch"]["unknown"], 1);
        assert!(!projected.data.to_string().contains("element_ref"));
        assert!(projected.data.get("script").is_none());
    }

    #[test]
    fn public_failure_keeps_focus_preparation_dispatch_separate() {
        let script = json!({
            "failure":{"call":2,"operation":"scene.capture","code":"capture_denied"},
            "steps":[
                {"number":1,"operation":"scene.click","receipt":{"outcome":{"dispatch":"unknown"}}},
                {"number":2,"operation":"scene.capture","receipt":null,
                 "resolution":{"focus_preparation":{"attempted":true,"receipt":{
                    "outcome":{"dispatch":"dispatched","delivery":{"reason":"private"}}
                 }}}}
            ]
        });
        let failure = public_failure(&script).unwrap();
        assert!(failure.get("dispatch").is_none());
        assert_eq!(
            failure["diagnostics"],
            json!({
                "focus_preparation":{"attempted":true,"dispatch":"dispatched"}
            })
        );
    }

    #[test]
    fn incomplete_selector_diagnostics_only_name_known_gaps() {
        let mut resolution = json!({"status":"unproven","coverage":{"complete":false,
            "reason":"node_unavailable"}});
        assert_eq!(
            selector_diagnostics(&resolution)["proof_gap"],
            "node_unavailable"
        );
        resolution["proof_gap"] = json!("name_incomplete");
        assert_eq!(
            selector_diagnostics(&resolution)["proof_gap"],
            "name_incomplete"
        );
        resolution["proof_gap"] = Value::Null;
        for reason in ["page_limit", "private app row"] {
            resolution["coverage"]["reason"] = json!(reason);
            assert!(selector_diagnostics(&resolution).get("proof_gap").is_none());
        }
    }

    #[test]
    fn public_execution_keeps_dispatch_but_hides_delivery_diagnostics() {
        let steps = vec![
            json!({"number":1,"operation":"focus","status":"completed","error":null,
            "receipt":{"outcome":{"dispatch":"dispatched","evidence":{"kind":"unverified"},
                "delivery":{"route":"foreground","reason":"explicit_focus"}},
                "interruption":null}}),
        ];
        let mut reply = successful_execution(steps);
        reply.data["value"] = json!({"agent_protocol":true});
        let projected = execution(reply.clone());
        assert_eq!(projected.data["effects"]["dispatch"]["dispatched"], 1);
        assert!(projected.data["effects"].get("delivery").is_none());
        assert!(projected.data["effects"].get("focus_return").is_none());
        assert_eq!(
            reply.data["script"]["steps"][0]["receipt"]["outcome"]["delivery"]["route"],
            "foreground"
        );
        assert!(projected.data["effects"].get("evidence").is_none());

        let mut read = successful_execution(vec![]);
        read.data["value"] = json!({"agent_protocol":true});
        assert!(execution(read).data.get("effects").is_none());
    }

    #[test]
    fn public_execution_never_hides_a_cleanup_failure() {
        let mut reply = successful_execution(vec![]);
        reply.is_error = true;
        reply.data["value"] = json!({"agent_protocol":true});
        let error = json!({"code":"execution_cleanup_failed","message":"Resource cleanup could not be confirmed"});
        reply.data["error"] = error.clone();
        reply.data["shutdown_error"] = error.clone();
        let compact = execution(reply);
        assert!(compact.is_error);
        assert_eq!(compact.data["error"], error);
        assert_eq!(compact.data["shutdown_error"], error);
        assert!(compact.data["effects"].get("focus_return").is_none());
    }

    #[test]
    fn cleanup_failure_explains_a_secondary_closed_context_without_hiding_script_errors() {
        for primary in ["closed", "script_exception"] {
            let mut reply = successful_execution(vec![]);
            reply.is_error = true;
            reply.data["value"] = json!({"agent_protocol":true});
            reply.data["error"] = json!({"code":primary,"message":"Original error"});
            let cleanup = json!({"code":"execution_cleanup_failed","message":"Original resource cleanup timed out"});
            reply.data["shutdown_error"] = cleanup.clone();
            let compact = execution(reply.clone());
            assert!(compact.is_error);
            assert_eq!(
                compact.data["error"],
                if primary == "closed" {
                    cleanup.clone()
                } else {
                    reply.data["error"].clone()
                }
            );
            assert_eq!(compact.data["shutdown_error"], cleanup);
            assert_eq!(reply.data["error"]["code"], primary);
        }
    }

    #[test]
    fn public_effects_include_only_the_requested_action() {
        let steps = ["dispatched", "unknown"].into_iter().enumerate().map(|(index, dispatch)| {
            json!({"number":index + 1,"operation":"scene.click","status":"completed","error":null,
                "receipt":{"outcome":{"dispatch":"not_dispatched","evidence":{"kind":"unverified"}},"interruption":null},
                "resolution":{"focus_preparation":{"attempted":true,"receipt":{
                    "outcome":{"dispatch":dispatch,"evidence":{"kind":"unverified"},
                        "delivery":{"route":"private_route","reason":"private_reason"}},
                    "interruption":if dispatch == "unknown" { json!({"code":"cancelled"}) } else { Value::Null }
                }}}})
        }).collect();
        let mut reply = successful_execution(steps);
        reply.data["value"] = json!({"agent_protocol":true});
        let diagnostics = summarize(reply.data["script"]["steps"].as_array().unwrap());
        let projected = execution(reply);
        assert_eq!(
            projected.data["effects"]["dispatch"],
            json!({"not_dispatched":2})
        );
        assert_eq!(
            diagnostics["focus_preparation"],
            json!({
            "attempted":2,"dispatch":{"dispatched":1,"unknown":1},
            "evidence":{"unverified":2},"interrupted":1})
        );
        assert!(projected.data["effects"].get("focus_preparation").is_none());
        assert!(!projected.data.to_string().contains("private_route"));
        assert!(!projected.data.to_string().contains("private_reason"));
    }

    fn inventory_step(number: u32, inventory: Value) -> Value {
        json!({"number":number,"line":number + 1,"operation":"windows","status":"completed",
            "error":null,"receipt":null,"inventory":inventory})
    }

    fn successful_execution(steps: Vec<Value>) -> Reply {
        Reply {
            data: json!({"version":1,"app":"example.app","execution_id":"execution_inventory",
                "status":"completed","value":{"result":[{"window_ref":"healthy_window"}]},
                "error":null,"payload_expired":false,
                "script":{"steps":steps,"failure":null,"state_committed":true,"shutdown_error":null}}),
            image: None,
            is_error: false,
        }
    }

    fn partial_inventory(status: &str) -> Value {
        json!({"coverage":{"scope":"application_instances","status":status,
                "complete_within_scope":false,"instance_count":2,
                "available_instances":1,"unavailable_instances":1},
            "diagnostics":{"provider":"macos.surface","counters":{"supported_count":1},
                "error_codes":[-25200],"errors":[{"code":"member_unavailable","message":"original failure",
                    "details":{"coverage":{"status":"unproven"},"diagnostics":{"error_codes":[-25204]}}}]}})
    }

    fn discovery_step(
        number: u32,
        window: &str,
        observation: &str,
        complete: bool,
        has_more: bool,
    ) -> Value {
        json!({"number":number,"line":number,"operation":"observe","status":"completed",
            "error":null,"receipt":null,"discovery":{
                "window_ref":window,"observation_ref":observation,"complete":complete,
                "reason":if complete || has_more {None} else {Some("node_unavailable")},
                "visited":3,"has_more":has_more}})
    }

    #[test]
    fn resolution_preparation_keeps_dispatch_delivery_without_fabricating_missing_receipt() {
        let delivery = json!({"route":"foreground","reason":null});
        let resolution = json!({"kind":"element","status":"focus_failed","candidates":[{"name":"private label"}],
            "focus_preparation":{"attempted":true,"trigger":{"reason":"content_unproven"},
                "receipt":{"outcome":{"dispatch":"unknown","error":{"code":"cancelled","message":"long message"}},
                    "provider_outcome":{"dispatch":"dispatched","delivery":delivery}}}});
        let compact = resolution_summary(&resolution);
        assert_eq!(
            compact["focus_preparation"],
            json!({"attempted":true,"dispatch":"unknown",
            "delivery":delivery,"error_code":"cancelled"})
        );
        assert!(compact.get("candidates").is_none());
        assert_eq!(
            resolution_summary(&json!({"focus_preparation":{"attempted":true,"receipt":null}})),
            json!({"focus_preparation":{"attempted":true}})
        );
        assert!(resolution_summary(&json!({"status":"resolved"}))
            .get("focus_preparation")
            .is_none());
    }

    #[test]
    fn compact_projection_preserves_delivery_without_double_counting_or_inventing_missing_data() {
        let delivery = json!({"route":"foreground","reason":"background_unavailable"});
        let step = json!({"number":1,"line":1,"operation":"focus","status":"completed","error":null,
            "receipt":{"outcome":{"dispatch":"unknown","error":null,"evidence":{"kind":"unverified"},"delivery":delivery},
                "provider_outcome":{"dispatch":"dispatched","error":null,"evidence":{"kind":"unverified"},"delivery":delivery},"interruption":null}});
        let original = successful_execution(vec![step]);
        let compact = execution(original.clone());
        let summary = &compact.data["script"]["summary"];
        assert_eq!(
            summary["actions"]["delivery"],
            json!({
                "reported":1,"routes":{"foreground":1},"reasons":{"background_unavailable":1}
            })
        );
        assert_eq!(summary["last_delivery"]["provider_outcome"], delivery);
        assert_eq!(summary["last_delivery"]["outcome"], delivery);
        assert_eq!(
            original.data["script"]["steps"][0]["receipt"]["outcome"]["delivery"]["route"],
            "foreground"
        );
        let plain = execution(successful_execution(vec![
            json!({"number":1,"operation":"press","status":"completed","error":null,
            "receipt":{"outcome":{"dispatch":"dispatched","evidence":{"kind":"unverified"},"error":null},"provider_outcome":null,"interruption":null}}),
        ]));
        assert!(plain.data["script"]["summary"]["actions"]
            .get("delivery")
            .is_none());
        assert!(plain.data["script"]["summary"]
            .get("last_delivery")
            .is_none());
    }

    #[test]
    fn fresh_complete_discovery_counts_recovery_without_erasing_prior_warnings() {
        let first = discovery_step(1, "window", "old", false, false);
        let second = discovery_step(2, "window", "second", false, false);
        let action = json!({"number":4,"line":4,"operation":"press","status":"completed",
            "error":null,"receipt":{"outcome":{"dispatch":"dispatched","evidence":{"kind":"unverified"},"error":null},
            "provider_outcome":null,"interruption":null}});
        // An action after proven recovery must not retroactively hide it.
        let original = successful_execution(vec![
            first,
            second.clone(),
            discovery_step(3, "window", "fresh", true, false),
            action,
        ]);
        let projected = execution(original.clone());
        let summary = &projected.data["script"]["summary"];
        assert_eq!(summary["incomplete_reads"], 2);
        assert_eq!(summary["recovered_incomplete_reads"], 2);
        assert_eq!(summary["last_issue"]["number"], 2);
        assert_eq!(summary["last_issue"]["discovery"], second["discovery"]);
        assert_eq!(summary["failed"], 0);
        assert_eq!(summary["actions"]["dispatch"]["dispatched"], 1);
        assert_eq!(original.data["script"]["steps"][1], second);
    }

    #[test]
    fn continuation_other_window_same_query_and_missing_refs_do_not_prove_recovery() {
        let mut missing_ref = discovery_step(2, "window", "fresh", true, false);
        missing_ref["discovery"]["observation_ref"] = Value::Null;
        for later in [
            discovery_step(2, "window", "fresh", false, true),
            discovery_step(2, "other_window", "fresh", true, false),
            discovery_step(2, "window", "old", true, false),
            missing_ref,
        ] {
            let projected = execution(successful_execution(vec![
                discovery_step(1, "window", "old", false, false),
                later,
            ]));
            let summary = &projected.data["script"]["summary"];
            assert_eq!(summary["incomplete_reads"], 1);
            assert!(
                summary.get("recovered_incomplete_reads").is_none(),
                "{summary}"
            );
            assert_eq!(summary["last_issue"]["number"], 1);
        }
    }

    #[test]
    fn action_error_and_pending_step_barriers_permanently_retire_prior_recovery_eligibility() {
        let mut barriers = vec![
            json!({"number":2,"line":2,"operation":"observe","status":"completed",
                "error":{"code":"permission_denied","message":"original native failure"},"receipt":null}),
            json!({"number":2,"line":2,"operation":"observe","status":"running","error":null,"receipt":null}),
        ];
        for dispatch in ["not_dispatched", "dispatched", "unknown"] {
            barriers.push(json!({"number":2,"line":2,"operation":"press","status":"completed",
                "error":null,"receipt":{"outcome":{"dispatch":dispatch,"evidence":{"kind":"unverified"},"error":null},
                "provider_outcome":null,"interruption":null}}));
        }
        for barrier in barriers {
            let original = successful_execution(vec![
                discovery_step(1, "window", "old", false, false),
                barrier.clone(),
                discovery_step(3, "window", "fresh", true, false),
                discovery_step(4, "window", "another_fresh", true, false),
            ]);
            let projected = execution(original.clone());
            let summary = &projected.data["script"]["summary"];
            assert_eq!(summary["incomplete_reads"], 1);
            assert!(
                summary.get("recovered_incomplete_reads").is_none(),
                "{summary}"
            );
            assert_eq!(original.data["script"]["steps"][1], barrier);
            if !barrier["error"].is_null() {
                assert_eq!(summary["last_issue"]["error"], barrier["error"]);
                assert_eq!(summary["failed"], 1);
            }
        }
    }

    #[test]
    fn later_read_recovery_cannot_recover_inventory_or_pre_barrier_discovery() {
        let inventory = inventory_step(1, partial_inventory("partial"));
        let before_barrier = discovery_step(2, "window", "old", false, false);
        let barrier = json!({"number":3,"line":3,"operation":"observe","status":"completed",
            "error":{"code":"backend_failed"},"receipt":null});
        let recent = discovery_step(4, "window", "recent", false, false);
        let projected = execution(successful_execution(vec![
            inventory,
            before_barrier,
            barrier,
            recent.clone(),
            discovery_step(5, "window", "fresh", true, false),
        ]));
        let summary = &projected.data["script"]["summary"];
        assert_eq!(summary["incomplete_reads"], 3);
        assert_eq!(summary["recovered_incomplete_reads"], 1);
        assert_eq!(summary["failed"], 1);
        assert_eq!(summary["last_issue"]["discovery"], recent["discovery"]);
    }

    #[test]
    fn mixed_inventory_warning_cannot_be_fully_recovered_by_complete_observation() {
        let projected = execution(successful_execution(vec![
            inventory_step(1, partial_inventory("partial")),
            discovery_step(2, "window", "old", false, false),
            discovery_step(3, "window", "fresh", true, false),
        ]));
        let summary = &projected.data["script"]["summary"];
        assert_eq!(summary["incomplete_reads"], 2);
        assert_eq!(summary["recovered_incomplete_reads"], 1);
        assert_eq!(summary["failed"], 0);
    }

    #[test]
    fn partial_and_unproven_inventory_remain_visible_without_failing_a_successful_script() {
        for status in ["partial", "unproven"] {
            let inventory = partial_inventory(status);
            let original = successful_execution(vec![inventory_step(1, inventory.clone())]);
            let retained = original.data.clone();
            let projected = execution(original.clone());
            let summary = &projected.data["script"]["summary"];
            assert_eq!(summary["steps"], 1);
            assert_eq!(summary["failed"], 0);
            assert_eq!(summary["pending"], 0);
            assert_eq!(summary["incomplete_reads"], 1);
            assert_eq!(summary["last_issue"]["inventory"], inventory);
            assert_eq!(summary["last_issue"]["status"], "completed");
            assert!(summary["last_issue"]["error"].is_null());
            assert!(!projected.is_error);
            assert_eq!(projected.data["status"], "completed");
            assert_eq!(projected.data["script"]["state_committed"], true);
            assert_eq!(projected.data["value"], retained["value"]);
            assert_eq!(
                original.data, retained,
                "the original ledger must not be projected in place"
            );
        }
    }

    #[test]
    fn incomplete_coverage_and_member_errors_each_make_inventory_visible() {
        for inventory in [
            json!({"coverage":{"complete_within_scope":false},"diagnostics":{"errors":[]}}),
            json!({"coverage":{"status":"partial"},"diagnostics":{"errors":[]}}),
            json!({"coverage":{"status":"unproven"},"diagnostics":{"errors":[]}}),
            json!({"coverage":{},"diagnostics":{"errors":[{"code":"native_member_failed"}]}}),
        ] {
            let projected = execution(successful_execution(vec![inventory_step(
                1,
                inventory.clone(),
            )]));
            assert_eq!(projected.data["script"]["summary"]["incomplete_reads"], 1);
            assert_eq!(
                projected.data["script"]["summary"]["last_issue"]["inventory"],
                inventory
            );
        }
    }

    #[test]
    fn complete_and_empty_inventory_do_not_report_incomplete_reads() {
        for status in ["available", "empty_within_scope"] {
            let inventory = json!({"coverage":{"status":status,"complete_within_scope":true},
                "diagnostics":{"counters":{"excluded_count":1},"error_codes":[-25200],"errors":[]}});
            let projected = execution(successful_execution(vec![inventory_step(1, inventory)]));
            let summary = &projected.data["script"]["summary"];
            assert_eq!(summary["incomplete_reads"], 0);
            assert_eq!(summary["failed"], 0);
            assert!(summary.get("last_issue").is_none());
            assert!(!projected.is_error);
        }
    }

    #[test]
    fn latest_issue_changes_without_losing_prior_incomplete_read_counts_or_action_evidence() {
        let inventory = partial_inventory("partial");
        let action = json!({"number":2,"line":3,"operation":"press","status":"completed",
            "error":{"code":"native_outcome_unknown"},"receipt":{
                "outcome":{"dispatch":"unknown","evidence":{"kind":"unverified"},"error":{"code":"native_outcome_unknown"}},
                "provider_outcome":{"dispatch":"unknown","evidence":{"kind":"unverified"},"error":{"code":"native_outcome_unknown"}},
                "interruption":null},"inventory":null});
        let first = inventory_step(1, inventory.clone());
        let projected = execution(successful_execution(vec![first.clone(), action.clone()]));
        let summary = &projected.data["script"]["summary"];
        assert_eq!(summary["incomplete_reads"], 1);
        assert_eq!(summary["failed"], 1);
        assert_eq!(summary["last_issue"]["number"], 2);
        assert_eq!(summary["last_issue"]["receipt"], action["receipt"]);
        assert!(summary["last_issue"].get("inventory").is_none());

        let projected = execution(successful_execution(vec![
            first,
            action,
            inventory_step(3, inventory.clone()),
        ]));
        let summary = &projected.data["script"]["summary"];
        assert_eq!(summary["incomplete_reads"], 2);
        assert_eq!(summary["failed"], 1);
        assert_eq!(summary["last_issue"]["number"], 3);
        assert_eq!(summary["last_issue"]["inventory"], inventory);
        assert_eq!(summary["actions"]["dispatch"]["unknown"], 1);
        assert_eq!(summary["actions"]["provider_dispatch"]["unknown"], 1);
        assert_eq!(summary["actions"]["interrupted"], 0);
    }

    #[test]
    fn incomplete_inventory_evidence_survives_evicted_return_payload() {
        let inventory = partial_inventory("partial");
        let mut original = successful_execution(vec![inventory_step(1, inventory.clone())]);
        original.data["value"] = Value::Null;
        original.data["payload_expired"] = json!(true);
        let projected = execution(original.clone());
        assert!(projected.data["value"].is_null());
        assert_eq!(projected.data["payload_expired"], true);
        assert_eq!(
            projected.data["script"]["summary"]["last_issue"]["inventory"],
            inventory
        );
        assert_eq!(original.data["script"]["steps"][0]["inventory"], inventory);
    }

    #[test]
    fn eviction_failure_and_recovery_metadata_survive_projection() {
        let original = Reply {
            data: json!({"version":1,"app":"example.app","execution_id":"execution_old",
                "status":"completed","value":null,"payload_expired":true,
                "context_reset":true,"state_reset":true,"error":{"code":"script_cancelled"},
                "shutdown_error":{"code":"shutdown_failed"},"shutdown_errors":[{"code":"cleanup_failed"}],
                "script":{"failure":{"kind":"cancelled","line":3},"state_committed":false,
                    "shutdown_error":{"code":"shutdown_failed"},"steps":[]}}),
            image: Some(Arc::new("original image".into())),
            is_error: true,
        };
        let projected = execution(original.clone());
        for key in [
            "app",
            "execution_id",
            "status",
            "value",
            "payload_expired",
            "context_reset",
            "state_reset",
            "error",
            "shutdown_error",
            "shutdown_errors",
        ] {
            assert_eq!(projected.data[key], original.data[key]);
        }
        for key in ["failure", "state_committed", "shutdown_error"] {
            assert_eq!(projected.data["script"][key], original.data["script"][key]);
        }
        assert!(projected.is_error);
        assert!(Arc::ptr_eq(
            projected.image.as_ref().unwrap(),
            original.image.as_ref().unwrap()
        ));
        assert!(original.data["script"]["steps"].is_array());
    }

    #[test]
    fn pre_admission_errors_are_not_given_a_fictitious_execution_summary() {
        let original =
            super::super::problem("invalid_arguments", "Only app and source are accepted");
        let projected = execution(original.clone());
        assert_eq!(projected.data, original.data);
        assert_eq!(projected.is_error, original.is_error);
    }
}
