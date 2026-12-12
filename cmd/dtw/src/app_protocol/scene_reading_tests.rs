use super::*;

fn content(id: u64, value: &str) -> Element {
    Element {
        id: ElementId(id),
        identity: Some(format!("text:{id}")),
        rebind_identity: Some(format!("retained:{id}")),
        label: value.into(),
        role: "static_text".into(),
        name: None,
        name_incomplete: false,
        value: Some(value.into()),
        value_truncated: false,
        enabled: Some(true),
        actions: vec![],
        focused: false,
        can_press: false,
    }
}

#[test]
fn unsupported_text_read_explains_control_values_without_synthesizing_text() {
    let (server, catalog) = agent();
    let mut slider = content(1, "25");
    slider.role = "slider".into();
    catalog.backend.0.model.lock().unwrap().semantic_elements = Some(vec![slider]);
    let looked = exec(
        &server,
        "slider_value",
        "return (await app.look()).elements[0].value;",
    );
    assert_eq!(looked.data["value"]["result"], "25");
    catalog.backend.0.model.lock().unwrap().text_error = Some(Error::UnsupportedCapability);
    let failed = crate::app_protocol::projection::execution(exec(
        &server,
        "slider_text",
        "return await app.readText('w1.e1');",
    ));
    assert!(failed.is_error);
    assert_eq!(failed.data["error"]["code"], "unsupported_capability");
    let message = failed.data["error"]["message"].as_str().unwrap();
    assert!(message.contains("role slider") && message.contains("look().elements[].value"));
    assert!(failed.data.get("result").is_none());
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
}

#[test]
fn omitted_text_is_explicit_and_tail_only_edits_change_the_view() {
    let (server, catalog) = agent();
    let prefix = "文😀".repeat(125);
    catalog.backend.0.model.lock().unwrap().semantic_elements =
        Some(vec![content(1, &format!("{prefix}first"))]);
    let first = exec(&server, "long", "await app.look();");
    let view = &first.data["value"]["view"];
    let preview = &view["elements"][0];
    assert_eq!(preview["value"].as_str().unwrap().chars().count(), 240);
    assert_eq!(preview["value_length"], 255);
    assert_eq!(preview["value_truncated"], true);
    assert!(preview.get("name_truncated").is_none());
    assert_eq!(view["semantics"]["complete"], false);
    assert_eq!(view["semantics"]["reason"], "text_truncated");
    assert!(view["semantics"].get("hint").is_none());
    let revision = preview["value_revision"].clone();
    catalog.backend.0.model.lock().unwrap().semantic_elements =
        Some(vec![content(1, &format!("{prefix}other"))]);
    let changed = exec(&server, "tail_edit", "await app.look();");
    let view = &changed.data["value"]["view"];
    assert_eq!(view["kind"], "delta");
    let updated = &view["elements"]["changed"][0];
    assert_eq!(updated["value"], preview["value"]);
    assert_eq!(updated["value_length"], preview["value_length"]);
    assert_ne!(updated["value_revision"], revision);
    let unchanged =
        crate::app_protocol::projection::execution(exec(&server, "unchanged", "await app.look();"));
    assert_eq!(unchanged.data["view"], json!({"kind":"unchanged"}));
}

#[test]
fn native_query_reaches_content_beyond_the_default_budget_and_keeps_scope_explicit() {
    let (server, catalog) = agent();
    let mut elements: Vec<_> = (1..=200).map(|id| content(id, "unrelated")).collect();
    elements.push(content(201, "Unique needle in the final paragraph"));
    {
        let mut model = catalog.backend.0.model.lock().unwrap();
        model.filtered_observation = true;
        model.semantic_elements = Some(elements);
    }
    let narrowed = exec(
        &server,
        "needle",
        "await app.look({role:'static_text',text:'Unique needle'});",
    );
    assert!(!narrowed.is_error, "{}", narrowed.data);
    let view = &narrowed.data["value"]["view"];
    assert_eq!(view["elements"].as_array().unwrap().len(), 1);
    assert_eq!(
        view["elements"][0]["value"],
        "Unique needle in the final paragraph"
    );
    assert_eq!(
        view["semantics"]["query"],
        json!({"role":"static_text","text":"Unique needle"})
    );
    let absent = exec(
        &server,
        "absent",
        "await app.look({text:'does not exist'});",
    );
    assert!(!absent.is_error, "{}", absent.data);
    assert_eq!(
        absent.data["value"]["view"]["semantics"]["query"],
        json!({"text":"does not exist"})
    );
    assert_eq!(absent.data["value"]["view"]["semantics"]["complete"], true);
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
    assert_eq!(catalog.backend.0.captures.load(Ordering::SeqCst), 0);
}

#[test]
fn text_pages_are_requested_output_and_do_not_refresh_or_invent_input() {
    let (server, catalog) = agent();
    let text = format!("{}😀tail marker", "a".repeat(240));
    catalog.backend.0.model.lock().unwrap().semantic_elements = Some(vec![content(1, &text)]);
    let first = exec(
        &server,
        "page_one",
        "await app.look(); return await app.readText({target:'w1.e1',limit:241});",
    );
    assert!(!first.is_error, "{}", first.data);
    let first_page = &first.data["value"]["result"];
    assert_eq!(first_page["text"], "a".repeat(240));
    assert_eq!(first_page["next_offset"], 240);
    assert_eq!(first_page["unit"], "utf16");
    let second = crate::app_protocol::projection::execution(exec(
        &server,
        "page_two",
        "return await app.readText({target:'w1.e1',offset:240});",
    ));
    assert!(!second.is_error, "{}", second.data);
    assert_eq!(second.data["result"]["text"], "😀tail marker");
    assert!(second.data["result"]["next_offset"].is_null());
    assert!(second.data.get("view").is_none());
    assert_eq!(catalog.backend.0.observes.load(Ordering::SeqCst), 1);
    assert_eq!(catalog.backend.0.captures.load(Ordering::SeqCst), 0);
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
    let whole = exec(&server, "whole", "return await app.readText('w1.e1');");
    assert_eq!(whole.data["value"]["result"]["text"], text);
}

#[test]
fn invalid_text_ranges_keep_the_original_binding_and_removed_ids_cannot_be_read() {
    let (server, catalog) = agent();
    catalog.backend.0.model.lock().unwrap().semantic_elements = Some(vec![content(1, "a😀b")]);
    let looked = exec(&server, "looked", "await app.look();");
    assert!(!looked.is_error);
    let invalid = exec(
        &server,
        "split_surrogate",
        "await app.readText({target:'w1.e1',offset:2});",
    );
    assert!(invalid.is_error);
    assert_eq!(invalid.data["error"]["code"], "invalid_text_range");
    let valid = exec(
        &server,
        "valid",
        "return await app.readText({target:'w1.e1',offset:1});",
    );
    assert!(!valid.is_error, "{}", valid.data);
    assert_eq!(valid.data["value"]["result"]["text"], "😀b");
    catalog.backend.0.model.lock().unwrap().semantic_elements =
        Some(vec![content(2, "replacement")]);
    exec(&server, "new_look", "await app.look();");
    let removed = exec(&server, "removed", "await app.readText('w1.e1');");
    assert!(removed.is_error);
    assert_eq!(removed.data["error"]["code"], "target_changed");
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
}

#[test]
fn a_later_text_failure_retires_pending_pixels_and_targets_until_a_fresh_look() {
    let (server, catalog) = agent();
    let mut image = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut image, 20, 10);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&vec![255; 20 * 10 * 4])
            .unwrap();
    }
    {
        let mut model = catalog.backend.0.model.lock().unwrap();
        model.semantic_elements = Some(vec![content(1, &"a".repeat(300))]);
        model.capture_png = Some(image);
        model.inventory = Some(test_inventory(vec![WindowInfo {
            target: WindowTarget {
                app: application(),
                native_id: 101,
                generation: 3,
            },
            title: "Text document".into(),
            visible: true,
            scene: WindowLayout::new([0., 0., 20., 10.], 0),
        }]));
    }
    let first = exec(
        &server,
        "first_text_page",
        "await app.look(); return await app.readText({target:'w1.e1',limit:240});",
    );
    assert!(!first.is_error, "{}", first.data);
    assert_eq!(first.data["value"]["result"]["next_offset"], 240);
    catalog.backend.0.model.lock().unwrap().text_error = Some(Error::PermissionRequired {
        capability: "accessibility".into(),
        message: "controlled revocation".into(),
        host_name: None,
        host_bundle_id: None,
        restart_may_be_required: false,
    });
    let failed = exec(
        &server,
        "text_permission",
        "await app.capture(); await app.readText({target:'w1.e1',offset:240});",
    );
    assert!(failed.is_error, "{}", failed.data);
    assert!(failed.image.is_none());
    let compact = crate::app_protocol::projection::execution(failed);
    assert!(compact.data.get("view").is_none(), "{}", compact.data);
    let stale = exec(&server, "old_text", "await app.readText('w1.e1');");
    assert!(stale.is_error);
    let fresh = exec(
        &server,
        "fresh_text",
        "await app.look(); return await app.readText('w1.e1');",
    );
    assert!(!fresh.is_error, "{}", fresh.data);
    assert_eq!(fresh.data["value"]["result"]["text"], "a".repeat(300));
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
}

#[test]
fn filtered_target_renewal_keeps_the_native_query_before_dispatch() {
    let (server, catalog) = agent();
    {
        let mut model = catalog.backend.0.model.lock().unwrap();
        model.filtered_observation = true;
        let mut target = content(500, "Edit the requested row");
        target.role = "button".into();
        target.can_press = true;
        target.actions = vec!["press".into()];
        model.semantic_elements = Some(vec![target]);
    }
    let look = exec(
        &server,
        "filtered_target",
        "await app.look({role:'button',text:'requested row'});",
    );
    assert!(!look.is_error, "{}", look.data);
    let clicked = exec(&server, "filtered_click", "await app.click('w1.e1');");
    assert!(!clicked.is_error, "{}", clicked.data);
    let queries = catalog.backend.0.observe_queries.lock().unwrap();
    assert!(queries.len() >= 2);
    for query in &queries[..2] {
        assert_eq!(query.role.as_deref(), Some("button"));
        assert_eq!(query.text.as_deref(), Some("requested row"));
    }
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 1);
}

#[test]
fn observation_filters_do_not_limit_text_input() {
    let (server, catalog) = agent();
    let source = format!(
        "await app.look(); await app.typeText({});",
        json!("多语言 paragraph 😀".repeat(100))
    );
    let reply = exec(&server, "long_input", &source);
    assert!(!reply.is_error, "{}", reply.data);
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 1);
}

#[test]
fn failed_text_read_after_input_does_not_repeat_readback_or_the_action() {
    let (server, catalog) = agent();
    let reply = exec(
        &server,
        "consumed_text",
        "await app.look(); await app.click('w1.e1'); await app.readText('w1.e1');",
    );
    assert!(reply.is_error, "{}", reply.data);
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 1);
    // One look, one renewal before the press, and one fresh first-page source
    // after input consumed its binding. Failure adds no settlement read/retry.
    assert_eq!(catalog.backend.0.observes.load(Ordering::SeqCst), 3);
    let compact = crate::app_protocol::projection::execution(reply);
    assert!(compact.data.get("view").is_none());
    assert_eq!(compact.data["effects"]["dispatch"]["dispatched"], 1);
}

#[test]
fn query_and_text_arguments_reject_before_native_reads() {
    let (server, catalog) = agent();
    let reply = exec(
        &server,
        "arguments",
        r#"
        const codes=[];
        for (const read of [
            () => app.look({role:''}), () => app.look({text:1}),
            () => app.readText({target:'w1.e1',limit:1}),
            () => app.readText({target:'w1.e1',offset:-1}),
            () => app.readText({target:'w1.e1',window_ref:'native'}),
            () => app.capture({text:'not a capture option'})
        ]) { try { await read(); } catch(e) { codes.push(e.code); } }
        return codes;
    "#,
    );
    assert_eq!(success(&reply), &json!(vec!["invalid_arguments"; 6]));
    assert_eq!(catalog.backend.0.observes.load(Ordering::SeqCst), 0);
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
}

fn queue_deep_target(model: &mut Model, last: ControlledSemanticPage) {
    model
        .semantic_pages
        .extend((0..7).map(|index| controlled_page(index, vec![], true)));
    model.semantic_pages.push_back(last);
}

pub(super) fn deep_button() -> Element {
    let mut target = content(137, "Audit checkpoint 137");
    target.role = "button".into();
    target.can_press = true;
    target.actions = vec!["press".into()];
    target
}

#[test]
fn observed_id_renews_the_same_object_beyond_four_native_pages() {
    let (server, catalog) = agent();
    let target = deep_button();
    {
        let mut model = catalog.backend.0.model.lock().unwrap();
        model.filtered_observation = true;
        model.semantic_elements = Some(vec![target.clone()]);
        queue_deep_target(&mut model, controlled_page(7, vec![target.clone()], false));
    }
    let looked = exec(
        &server,
        "deep_object",
        "return await app.look({text:'Audit checkpoint 137'});",
    );
    assert!(!looked.is_error, "{}", looked.data);
    let id = looked.data["value"]["result"]["elements"][0]["id"].clone();
    assert!(id.is_string(), "{}", looked.data);
    let mut renewed = target;
    renewed.id = ElementId(80137);
    queue_deep_target(
        &mut catalog.backend.0.model.lock().unwrap(),
        controlled_page(7, vec![renewed], false),
    );
    let clicked = exec(
        &server,
        "deep_object_click",
        &format!("await app.click({{target:{id}}});"),
    );
    assert!(!clicked.is_error, "{}", clicked.data);
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 1);
    let queries = catalog.backend.0.observe_queries.lock().unwrap();
    assert_eq!(queries[0].text.as_deref(), Some("Audit checkpoint 137"));
    assert_eq!(queries[1], queries[0]);
}

#[test]
fn deep_observed_id_never_dispatches_for_replaced_credentials_or_read_failures() {
    for read_failure in [false, true] {
        let (server, catalog) = agent();
        let target = deep_button();
        {
            let mut model = catalog.backend.0.model.lock().unwrap();
            model.filtered_observation = true;
            queue_deep_target(&mut model, controlled_page(7, vec![target.clone()], false));
        }
        let looked = exec(
            &server,
            "deep_reject_object",
            "return await app.look({text:'Audit checkpoint 137'});",
        );
        assert!(!looked.is_error, "{}", looked.data);
        let id = looked.data["value"]["result"]["elements"][0]["id"].clone();
        assert!(id.is_string(), "{}", looked.data);
        let last = if read_failure {
            Err(Error::NativeFailure {
                code: "ax_unavailable".into(),
                message: "controlled eighth-page renewal failure".into(),
            })
        } else {
            let mut replacement = target;
            replacement.rebind_identity = Some("retained:replacement".into());
            controlled_page(7, vec![replacement], false)
        };
        queue_deep_target(&mut catalog.backend.0.model.lock().unwrap(), last);
        let clicked = exec(
            &server,
            "deep_reject_click",
            &format!("await app.click({{target:{id}}});"),
        );
        assert!(clicked.is_error, "{}", clicked.data);
        assert_eq!(
            clicked.data["error"]["code"],
            if read_failure {
                "ax_unavailable"
            } else {
                "target_changed"
            }
        );
        assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
    }
}

fn controlled_page(index: u32, elements: Vec<Element>, has_more: bool) -> ControlledSemanticPage {
    Ok((
        elements,
        DiscoveryPage {
            has_more,
            complete: !has_more,
            reason: None,
            visited: index + 1,
        },
    ))
}

#[test]
fn explicit_subtree_keeps_native_continuation_failure_and_does_not_capture() {
    let (server, catalog) = agent();
    {
        let mut model = catalog.backend.0.model.lock().unwrap();
        model.subtree_scope = true;
        model.semantic_elements = Some(vec![content(1, "Parent")]);
    }
    let root = exec(&server, "root", "await app.look();");
    let target = &root.data["value"]["view"]["elements"][0]["id"];
    {
        let mut model = catalog.backend.0.model.lock().unwrap();
        model
            .semantic_pages
            .push_back(controlled_page(0, vec![content(2, "Partial child")], true));
        model.semantic_pages.push_back(Err(Error::TargetChanged));
    }
    let failed = exec(
        &server,
        "subtree",
        &format!("await app.look({{target:{target}}});"),
    );
    assert!(failed.is_error, "{}", failed.data);
    assert_eq!(failed.data["error"]["code"], "target_changed");
    assert!(failed.data["value"].get("view").is_none());
    assert_eq!(catalog.backend.0.observes.load(Ordering::SeqCst), 3);
    assert_eq!(catalog.backend.0.captures.load(Ordering::SeqCst), 0);
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
}

#[test]
fn oversized_role_and_actions_cannot_stall_a_look_page_or_advertise_partial_selectors() {
    let (server, catalog) = agent();
    let mut large = content(1, "Unusual widget");
    large.role = "r".repeat(26_000);
    large.actions = vec!["a".repeat(25_000), "press".into()];
    large.can_press = true;
    catalog.backend.0.model.lock().unwrap().semantic_elements =
        Some(vec![large, content(2, "Next widget")]);
    let checked = exec(&server, "large_metadata", "await app.look();");
    assert!(!checked.is_error, "{}", checked.data);
    let view = &checked.data["value"]["view"];
    assert_eq!(view["semantics"]["complete"], false);
    assert_eq!(view["semantics"]["reason"], "metadata_incomplete");
    assert_eq!(view["semantics"]["has_more"], false);
    assert!(view["semantics"].get("next").is_none());
    assert_eq!(view["elements"].as_array().unwrap().len(), 2);
    let large = &view["elements"][0];
    assert!(large["role"].is_null());
    assert_eq!(large["role_preview"], "r".repeat(64));
    assert_eq!(large["actions"], json!(["press"]));
    assert_eq!(large["actions_incomplete"], true);
    assert_eq!(view["elements"][1]["value"], "Next widget");
    assert!(view.to_string().len() < 2048);
    assert_eq!(catalog.backend.0.observes.load(Ordering::SeqCst), 1);
}

#[test]
fn native_text_gaps_and_distinguishing_context_reach_look_and_locator() {
    let (server, catalog) = agent();
    let mut field = content(1, &"x".repeat(512));
    field.role = "text_field".into();
    field.name = Some("Document".into());
    field.name_incomplete = true;
    field.value_truncated = true;
    field.label = format!("Document | {} | Draft A", field.value.as_ref().unwrap());
    {
        let mut model = catalog.backend.0.model.lock().unwrap();
        model.filtered_observation = true;
        model.semantic_elements = Some(vec![field]);
    }
    let seen = exec(&server, "native_prefix", "await app.look();");
    let view = &seen.data["value"]["view"];
    let row = &view["elements"][0];
    assert_eq!(view["semantics"]["window_id"], view["windows"][0]["id"]);
    assert_eq!(view["semantics"]["text_incomplete"], true);
    assert_eq!(view["semantics"]["text_truncated"], true);
    assert_eq!(row["name_incomplete"], true);
    assert_eq!(row["value_incomplete"], true);
    assert_eq!(row["value_observed_length"], 512);
    assert!(row["value_observed_revision"].is_string());
    assert!(row.get("value_length").is_none() && row.get("value_revision").is_none());
    assert_eq!(row["context"], "Draft A");
    let waited = exec(
        &server,
        "native_locator_prefix",
        "return await app.getByRole('text_field').waitFor({state:'attached',timeout:0});",
    );
    assert!(!waited.is_error, "{}", waited.data);
    let mut expected = row.clone();
    expected.as_object_mut().unwrap().remove("id");
    assert_eq!(waited.data["value"]["result"]["element"], expected);

    let mut button = deep_button();
    button.name = Some("Close".into());
    button.value = None;
    button.label = format!("Close | {}Document Alpha", "·".repeat(190));
    catalog.backend.0.model.lock().unwrap().semantic_elements = Some(vec![button]);
    let matched = exec(
        &server,
        "context_match",
        "await app.look({text:'Document Alpha'});",
    );
    let row = &matched.data["value"]["view"]["elements"][0];
    assert_eq!(row["name"], "Close");
    assert!(row["context"].as_str().unwrap().contains("Document Alpha"));
    assert_eq!(row["context"].as_str().unwrap().chars().count(), 160);
    assert!(row["context_offset"].as_u64().unwrap() > 0);
    assert_eq!(row["context_truncated"], true);
}

#[test]
fn look_cursor_covers_buffered_rows_and_the_original_native_frontier_once() {
    let (server, catalog) = agent();
    let element = |i: u64| {
        let mut row = content(i, &"x".repeat(260));
        row.name = Some(format!("item {i}"));
        row
    };
    {
        let mut model = catalog.backend.0.model.lock().unwrap();
        model.filtered_observation = true;
        model
            .semantic_pages
            .push_back(controlled_page(79, (1..=80).map(element).collect(), true));
        model.semantic_pages.push_back(controlled_page(
            92,
            (81..=93).map(element).collect(),
            false,
        ));
    }
    let first = exec(&server, "rows", "await app.look({role:'static_text'});");
    let view = &first.data["value"]["view"];
    let mut names: Vec<String> = Vec::new();
    let mut current = view.clone();
    let first_cursor = current["semantics"]["next"].clone();
    assert!(first_cursor.is_string(), "{current}");
    assert!(current["elements"].as_array().unwrap().len() < 80);
    for expected_page in 1..=5 {
        assert_eq!(current["semantics"]["page"], expected_page);
        assert_eq!(current["semantics"]["window_id"], view["windows"][0]["id"]);
        assert_eq!(current["semantics"]["query"], json!({"role":"static_text"}));
        names.extend(
            current["elements"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["name"].as_str().unwrap().to_owned()),
        );
        let Some(next) = current["semantics"].get("next") else {
            break;
        };
        let next = exec(
            &server,
            &format!("next-{expected_page}"),
            &format!("await app.look({{cursor:{next}}});"),
        );
        assert!(!next.is_error, "{}", next.data);
        current = next.data["value"]["view"].clone();
        assert_eq!(current["kind"], "full");
    }
    assert_eq!(current["semantics"]["has_more"], false);
    assert_eq!(current["semantics"]["traversal_complete"], true);
    assert_eq!(
        names,
        (1..=93).map(|i| format!("item {i}")).collect::<Vec<_>>()
    );
    let reused = exec(
        &server,
        "old_cursor",
        &format!("await app.look({{cursor:{first_cursor}}});"),
    );
    assert_eq!(reused.data["error"]["code"], "stale_cursor");
    assert_eq!(catalog.backend.0.observes.load(Ordering::SeqCst), 2);
    assert_eq!(catalog.backend.0.captures.load(Ordering::SeqCst), 0);
}

#[test]
fn a_different_query_retires_the_previous_look_cursor_without_restarting_it() {
    let (server, catalog) = agent();
    {
        let mut model = catalog.backend.0.model.lock().unwrap();
        model.filtered_observation = true;
        model.semantic_pages = (0..4)
            .map(|index| controlled_page(index, vec![], true))
            .collect();
    }
    let first = exec(&server, "incomplete", "await app.look();");
    let cursor = &first.data["value"]["view"]["semantics"]["next"];
    assert!(cursor.is_string());
    let conflicted = exec(
        &server,
        "conflicting",
        &format!("await app.look({{role:'button',cursor:{cursor}}});"),
    );
    assert_eq!(conflicted.data["error"]["code"], "invalid_arguments");
    let fresh = exec(&server, "new_query", "await app.look({role:'button'});");
    assert!(!fresh.is_error, "{}", fresh.data);
    let observed = catalog.backend.0.observes.load(Ordering::SeqCst);
    let stale = exec(
        &server,
        "stale_query",
        &format!("await app.look({{cursor:{cursor}}});"),
    );
    assert_eq!(stale.data["error"]["code"], "stale_cursor");
    assert_eq!(catalog.backend.0.observes.load(Ordering::SeqCst), observed);
}

#[test]
fn page_handles_choose_exact_distinct_objects_even_when_native_identities_repeat() {
    for (strong_identity, use_first) in [(true, false), (true, true), (false, false), (false, true)]
    {
        let (server, catalog) = agent();
        let mut first_button = deep_button();
        if !strong_identity {
            first_button.rebind_identity = None;
        }
        let mut later_button = first_button.clone();
        later_button.id = ElementId(138);
        {
            let mut model = catalog.backend.0.model.lock().unwrap();
            model.menu_scope = true;
            model.filtered_observation = true;
            let mut rows: Vec<_> = (1..80).map(|i| content(i, "other")).collect();
            rows.push(first_button);
            model
                .semantic_pages
                .push_back(controlled_page(79, rows, true));
            model
                .semantic_pages
                .push_back(controlled_page(80, vec![later_button], false));
        }
        let seen = exec(
            &server,
            "menu_pages",
            r#"
            const first = await app.look({scope:'menu'});
            const last = await app.look({cursor:first.semantics.next});
            return {first:first.elements[0].id, last:last.elements[0].id, scope:last.semantics.query.scope};
        "#,
        );
        assert!(!seen.is_error, "{}", seen.data);
        let ids = &seen.data["value"]["result"];
        assert_eq!(ids["scope"], "menu");
        assert_ne!(ids["first"], ids["last"]);
        let id = &ids[if use_first { "first" } else { "last" }];
        let clicked = exec(
            &server,
            "pick_object",
            &format!("await app.click({{target:{id}}});"),
        );
        if use_first {
            assert_eq!(clicked.data["error"]["code"], "target_changed");
            assert!(catalog
                .backend
                .0
                .pressed_elements
                .lock()
                .unwrap()
                .is_empty());
        } else {
            assert!(!clicked.is_error, "{}", clicked.data);
            assert_eq!(
                *catalog.backend.0.pressed_elements.lock().unwrap(),
                vec![ElementId(138)]
            );
        }
    }
}

#[test]
fn a_semantic_window_below_the_inventory_limit_still_has_a_named_window_row() {
    let (server, catalog) = agent();
    let windows = (0..34)
        .map(|n| {
            let mut layout = WindowLayout::new([0., 0., 500., 400.], n).unwrap();
            layout.semantic_candidate = Some(n == 33);
            WindowInfo {
                target: WindowTarget {
                    app: application(),
                    native_id: 101 + u64::from(n),
                    generation: 3,
                },
                title: format!("Window {n}"),
                visible: true,
                scene: Some(layout),
            }
        })
        .collect();
    catalog.backend.0.model.lock().unwrap().inventory = Some(test_inventory(windows));
    let reply = exec(&server, "many_surfaces", "await app.look();");
    assert!(!reply.is_error, "{}", reply.data);
    let view = &reply.data["value"]["view"];
    let windows = view["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 32);
    assert_eq!(view["coverage"]["windows_truncated"], true);
    let source = windows
        .iter()
        .find(|r| r["id"] == view["semantics"]["window_id"])
        .unwrap();
    assert_eq!(source["title"], "Window 33");
}

#[test]
fn subtree_cursor_keeps_its_original_window_and_rejects_a_disappeared_source() {
    let window = |id, rank| WindowInfo {
        target: WindowTarget {
            app: application(),
            native_id: id,
            generation: 3,
        },
        title: format!("Document {id}"),
        visible: true,
        scene: WindowLayout::new([0., 0., 500., 400.], rank),
    };
    for original_present in [true, false] {
        let (server, catalog) = agent();
        {
            let mut model = catalog.backend.0.model.lock().unwrap();
            model.inventory = Some(test_inventory(vec![window(101, 0)]));
            model.subtree_scope = true;
            model.semantic_elements = Some(vec![content(1, "Parent")]);
        }
        let initial = exec(&server, "parent", "await app.look();");
        let target = &initial.data["value"]["view"]["elements"][0]["id"];
        {
            let mut model = catalog.backend.0.model.lock().unwrap();
            model.semantic_pages.push_back(controlled_page(
                79,
                (1..=80).map(|i| content(i, "Child")).collect(),
                true,
            ));
            model.semantic_pages.push_back(controlled_page(
                80,
                vec![content(81, "Last child")],
                false,
            ));
        }
        let children = exec(
            &server,
            "children",
            &format!("await app.look({{target:{target}}});"),
        );
        assert!(!children.is_error, "{}", children.data);
        let metadata = &children.data["value"]["view"]["semantics"];
        let cursor = &metadata["next"];
        assert!(cursor.is_string(), "{}", children.data);
        let mut windows = vec![window(102, 0)];
        if original_present {
            windows.push(window(101, 1));
        }
        catalog.backend.0.model.lock().unwrap().inventory = Some(test_inventory(windows));
        let next = exec(
            &server,
            "subtree_next",
            &format!("await app.look({{cursor:{cursor}}});"),
        );
        if original_present {
            assert!(!next.is_error, "{}", next.data);
            let view = &next.data["value"]["view"];
            assert_eq!(view["semantics"]["query"]["target"], *target);
            assert_eq!(view["semantics"]["window_id"], metadata["window_id"]);
            assert_ne!(view["windows"][0]["id"], metadata["window_id"]);
            assert_eq!(view["elements"][0]["value"], "Last child");
        } else {
            assert_eq!(next.data["error"]["code"], "stale_cursor");
        }
        assert_eq!(
            *catalog.backend.0.observe_scopes.lock().unwrap(),
            vec![ObserveScopeKind::Subtree]
        );
        assert_eq!(catalog.backend.0.captures.load(Ordering::SeqCst), 0);
        assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn locator_requires_complete_pages_and_native_names_to_prove_detachment() {
    for (index, (name_incomplete, complete)) in [(true, true), (false, false), (false, true)]
        .into_iter()
        .enumerate()
    {
        let (server, catalog) = agent();
        let mut row = deep_button();
        row.name = Some("another button".into());
        row.name_incomplete = name_incomplete;
        {
            let mut model = catalog.backend.0.model.lock().unwrap();
            model.filtered_observation = true;
            model
                .semantic_pages
                .push_back(controlled_page(0, vec![], true));
            model.semantic_pages.push_back(Ok((
                vec![row],
                DiscoveryPage {
                    complete,
                    has_more: false,
                    reason: (!complete).then(|| "visit_limit".into()),
                    visited: 2,
                },
            )));
        }
        let reply = exec(&server, &format!("locator-coverage-{index}"), "return await app.getByRole('button',{name:'Save',exact:true}).waitFor({state:'detached',timeout:0});");
        if complete && !name_incomplete {
            assert_eq!(*success(&reply), json!({"state":"detached"}));
        } else {
            assert_eq!(
                reply.data["error"]["code"], "selector_unproven",
                "{}",
                reply.data
            );
        }
        assert_eq!(catalog.backend.0.observes.load(Ordering::SeqCst), 2);
        assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn locator_polls_for_enabled_and_exact_value_using_fresh_reads() {
    let (server, catalog) = agent();
    let mut previous = deep_button();
    previous.name = Some("Save".into());
    previous.enabled = Some(false);
    let mut current = previous.clone();
    current.enabled = Some(true);
    current.value = Some(String::new());
    {
        let mut model = catalog.backend.0.model.lock().unwrap();
        model.filtered_observation = true;
        model
            .semantic_pages
            .push_back(controlled_page(0, vec![previous], false));
        model
            .semantic_pages
            .push_back(controlled_page(0, vec![current], false));
    }
    let reply = exec(&server, "locator-poll", "return await app.getByRole('button',{name:'Save',exact:true}).waitFor({state:'enabled',value:'',timeout:1000});");
    let result = success(&reply);
    assert_eq!(result["state"], "enabled");
    assert_eq!(result["element"]["value"], "");
    assert_eq!(catalog.backend.0.observes.load(Ordering::SeqCst), 2);
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
}

#[test]
fn locator_will_not_act_on_one_exact_match_with_a_clipped_competitor() {
    let (server, catalog) = agent();
    let mut matches = deep_button();
    matches.name = Some("Save".into());
    let mut clipped = matches.clone();
    clipped.id = ElementId(138);
    clipped.name_incomplete = true;
    {
        let mut model = catalog.backend.0.model.lock().unwrap();
        model.filtered_observation = true;
        model.semantic_elements = Some(vec![matches, clipped]);
    }
    let reply = exec(
        &server,
        "locator-clipped",
        "await app.getByRole('button',{name:'Save',exact:true}).click();",
    );
    assert_eq!(
        reply.data["error"]["code"], "selector_unproven",
        "{}",
        reply.data
    );
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
}

#[test]
fn filtered_look_continues_beyond_four_native_pages_to_the_match() {
    for query in ["{text:'Audit checkpoint 137'}", "{role:'static_text'}"] {
        let (server, catalog) = agent();
        {
            let mut model = catalog.backend.0.model.lock().unwrap();
            model.filtered_observation = true;
            model.semantic_pages = (0..7)
                .map(|index| controlled_page(index, vec![], true))
                .collect();
            model.semantic_pages.push_back(controlled_page(
                7,
                vec![content(137, "Audit checkpoint 137")],
                false,
            ));
        }
        let reply = exec(
            &server,
            "deep_filtered_look",
            &format!("await app.look({query});"),
        );
        assert!(!reply.is_error, "{}", reply.data);
        let view = &reply.data["value"]["view"];
        assert_eq!(
            view["elements"][0]["value"], "Audit checkpoint 137",
            "{view}"
        );
        assert_eq!(view["semantics"]["complete"], true);
        assert_eq!(view["semantics"]["has_more"], false);
        assert_eq!(catalog.backend.0.observes.load(Ordering::SeqCst), 8);
        assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn look_native_page_limits_distinguish_explicit_filters_from_scope_only() {
    for (query, expected_pages) in [("{}", 4), ("{scope:'window'}", 4), ("{text:'absent'}", 32)] {
        let (server, catalog) = agent();
        {
            let mut model = catalog.backend.0.model.lock().unwrap();
            model.filtered_observation = true;
            model.semantic_pages = (0..40)
                .map(|index| controlled_page(index, vec![], true))
                .collect();
        }
        let reply = exec(
            &server,
            "bounded_look",
            &format!("await app.look({query});"),
        );
        assert!(!reply.is_error, "{}", reply.data);
        let view = &reply.data["value"]["view"];
        assert_eq!(view["elements"], json!([]));
        assert_eq!(view["semantics"]["complete"], false);
        assert_eq!(view["semantics"]["has_more"], true);
        assert_eq!(
            view["semantics"].get("hint").is_some(),
            query != "{text:'absent'}"
        );
        assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
        assert_eq!(
            catalog.backend.0.observes.load(Ordering::SeqCst),
            expected_pages
        );
    }
}

#[test]
fn filtered_look_late_page_failure_discards_candidates_and_previous_targets() {
    for code in ["ax_unavailable", "permission_required"] {
        let (server, catalog) = agent();
        let first = exec(&server, "baseline_target", "await app.look();");
        assert!(!first.is_error, "{}", first.data);
        {
            let mut model = catalog.backend.0.model.lock().unwrap();
            model.filtered_observation = true;
            model.semantic_pages.push_back(controlled_page(
                0,
                vec![content(137, "Audit checkpoint 137")],
                true,
            ));
            model
                .semantic_pages
                .extend((1..5).map(|index| controlled_page(index, vec![], true)));
            model.semantic_pages.push_back(Err(Error::NativeFailure {
                code: code.into(),
                message: "controlled late native read failure".into(),
            }));
        }
        let reply = exec(
            &server,
            "failed_deep_look",
            "return await app.look({text:'Audit checkpoint 137'});",
        );
        if code == "ax_unavailable" {
            assert!(!reply.is_error, "{}", reply.data);
            let view = &reply.data["value"]["result"];
            assert_eq!(view["elements"], json!([]));
            assert_eq!(view["semantics"]["complete"], false);
            assert_eq!(view["semantics"]["reason"], code);
        } else {
            assert!(reply.is_error, "{}", reply.data);
            assert_eq!(reply.data["error"]["code"], code);
        }
        assert_eq!(catalog.backend.0.observes.load(Ordering::SeqCst), 7);
        let stale = exec(&server, "retired_target", "await app.readText('w1.e1');");
        assert!(stale.is_error, "{}", stale.data);
        assert_eq!(stale.data["error"]["code"], "target_changed");
        assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn public_set_value_replaces_native_text_by_selector_or_id_without_keyboard_input() {
    let (server, catalog) = agent();
    let mut field = content(77, "old");
    field.role = "text_field".into();
    field.name = Some("Native note".into());
    field.label = "Native note".into();
    field.actions = vec!["setValue".into()];
    {
        let mut model = catalog.backend.0.model.lock().unwrap();
        model.filtered_observation = true;
        model.semantic_elements = Some(vec![field]);
    }
    let first = exec(&server, "replace", "return await app.setValue({selector:{role:'text_field',text:'Native note'},value:'中文 🌍 café'});");
    assert!(!first.is_error, "{}", first.data);
    let looked = exec(&server, "read", "return await app.look();");
    assert!(!looked.is_error, "{}", looked.data);
    let cleared = exec(
        &server,
        "clear",
        "return await app.setValue({target:'w1.e1',value:''});",
    );
    assert!(!cleared.is_error, "{}", cleared.data);
    assert_eq!(
        *catalog.backend.0.set_values.lock().unwrap(),
        vec![
            (ElementId(77), "中文 🌍 café".into()),
            (ElementId(77), "".into())
        ]
    );
    assert!(catalog.backend.0.input_targets.lock().unwrap().is_empty());
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 2);
}

#[test]
fn malformed_public_set_value_has_no_native_write_or_keyboard_input() {
    let (server, catalog) = agent();
    for (n, args) in [
        json!({"target":"w1.e1"}),
        json!({"value":"x"}),
        json!({"target":"w1.e1","value":3}),
        json!({"target":"w1.e1","selector":{"text":"field"},"value":"x"}),
        json!({"target":"w1.e1","value":"x\u{0000}y"}),
        json!({"target":"w1.e1","value":"x".repeat(16385)}),
    ]
    .into_iter()
    .enumerate()
    {
        let result = exec(
            &server,
            &format!("bad-{n}"),
            &format!("await app.setValue({args});"),
        );
        assert!(result.is_error, "{}", result.data);
    }
    assert!(catalog.backend.0.set_values.lock().unwrap().is_empty());
    assert!(catalog.backend.0.input_targets.lock().unwrap().is_empty());
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
}

#[test]
fn public_look_subtree_uses_exact_retained_source_and_hides_native_refs() {
    let (server, catalog) = agent();
    {
        let mut m = catalog.backend.0.model.lock().unwrap();
        m.menu_scope = true;
        m.subtree_scope = true;
        let mut file = content(7, "File");
        file.name = Some("File".into());
        file.role = "menu_item".into();
        m.semantic_elements = Some(vec![file]);
    }
    let menu = exec(&server, "menu", "await app.look({scope:'menu'});");
    assert!(!menu.is_error, "{}", menu.data);
    catalog.backend.0.model.lock().unwrap().semantic_elements =
        Some(vec![content(8, "Open fixture")]);
    let sub = exec(
        &server,
        "subtree",
        "return await app.look({target:'w1.e1'});",
    );
    assert!(!sub.is_error, "{}", sub.data);
    let projected = crate::app_protocol::projection::execution(sub);
    assert_eq!(
        projected.data["view"]["semantics"]["query"],
        json!({"scope":"menu","target":"w1.e1"})
    );
    assert!(!projected.data.to_string().contains("observation_ref"));
    assert_eq!(
        *catalog.backend.0.observe_scopes.lock().unwrap(),
        vec![ObserveScopeKind::Menu, ObserveScopeKind::Subtree]
    );
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
    assert_eq!(catalog.backend.0.captures.load(Ordering::SeqCst), 0);
}

#[test]
fn unsupported_or_unknown_subtree_never_broadens_to_window_or_pixels() {
    let (server, catalog) = agent();
    let looked = exec(&server, "look", "await app.look();");
    assert!(!looked.is_error);
    let unsupported = exec(&server, "subtree", "await app.look({target:'w1.e1'});");
    assert!(unsupported.is_error, "{}", unsupported.data);
    assert_eq!(
        unsupported.data["script"]["failure"]["code"],
        "unsupported_capability"
    );
    let unknown = exec(&server, "unknown", "await app.look({target:'w1.e9999'});");
    assert!(unknown.is_error);
    let mixed = exec(
        &server,
        "mixed",
        "await app.look({target:'w1.e1',scope:'menu'});",
    );
    assert!(mixed.is_error);
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
    assert_eq!(catalog.backend.0.captures.load(Ordering::SeqCst), 0);
}

#[test]
fn exact_object_ids_survive_filters_without_preserving_omitted_input_authority() {
    let (server, catalog) = agent();
    let mut a = content(70, "First");
    a.name = Some("First".into());
    a.identity = Some("same weak identity".into());
    let mut b = content(71, "Other");
    b.name = Some("Other".into());
    b.identity = a.identity.clone();
    {
        let mut m = catalog.backend.0.model.lock().unwrap();
        m.filtered_observation = true;
        m.semantic_elements = Some(vec![a.clone(), b.clone()]);
    }
    let first = exec(&server, "first", "return await app.look();");
    let original = first.data["value"]["view"]["elements"][0]["id"].clone();
    let filtered = exec(&server, "filter", "return await app.look({text:'Other'});");
    assert!(!filtered.is_error);
    let stale = exec(&server, "omitted", &format!("await app.click({original});"));
    assert!(stale.is_error);
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
    let again = exec(&server, "again", "return await app.look({text:'First'});");
    assert_eq!(again.data["value"]["view"]["elements"][0]["id"], original);
    a.rebind_identity = None;
    catalog.backend.0.model.lock().unwrap().semantic_elements = Some(vec![a.clone()]);
    let gap = exec(
        &server,
        "credential-gap",
        "return await app.look({text:'First',full:true});",
    );
    assert_eq!(gap.data["value"]["view"]["elements"][0]["id"], original);
    a.rebind_identity = Some("new exact object with reused weak identity".into());
    catalog.backend.0.model.lock().unwrap().semantic_elements = Some(vec![a]);
    let replacement = exec(
        &server,
        "replacement",
        "return await app.look({text:'First',full:true});",
    );
    assert_ne!(
        replacement.data["value"]["view"]["elements"][0]["id"],
        original
    );
    let stale = exec(
        &server,
        "replaced",
        &format!("await app.click({original});"),
    );
    assert!(stale.is_error);
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
}

#[test]
fn duplicate_exact_credentials_do_not_establish_display_identity() {
    let (server, catalog) = agent();
    let mut a = content(1, "First");
    a.identity = None;
    let mut b = content(2, "Other");
    b.identity = None;
    b.rebind_identity = a.rebind_identity.clone();
    catalog.backend.0.model.lock().unwrap().semantic_elements = Some(vec![a, b]);
    let first = exec(&server, "first", "return await app.look({full:true});");
    let next = exec(&server, "next", "return await app.look({full:true});");
    assert_ne!(
        first.data["value"]["view"]["elements"][0]["id"],
        next.data["value"]["view"]["elements"][0]["id"]
    );
}

#[test]
fn changing_query_publishes_a_compact_baseline_instead_of_removed_ids() {
    let (server, catalog) = agent();
    {
        let mut m = catalog.backend.0.model.lock().unwrap();
        m.filtered_observation = true;
        m.semantic_elements = Some(vec![content(1, "First"), content(2, "Other")]);
    }
    exec(&server, "first", "await app.look();");
    let filtered = crate::app_protocol::projection::execution(exec(
        &server,
        "filter",
        "await app.look({text:'Other'});",
    ));
    assert_eq!(filtered.data["view"]["kind"], "full");
    assert!(filtered.data["view"]["elements"].is_array());
    assert_eq!(
        filtered.data["view"]["elements"].as_array().unwrap().len(),
        1
    );
    assert!(!filtered.data.to_string().contains("removed"));
    let unchanged = crate::app_protocol::projection::execution(exec(
        &server,
        "same",
        "await app.look({text:'Other'});",
    ));
    assert_eq!(unchanged.data["view"], json!({"kind":"unchanged"}));
}

#[test]
fn filtered_native_handle_renews_exact_object_before_single_value_write() {
    let (server, catalog) = agent();
    let mut field = content(77, "Native note");
    field.role = "text_field".into();
    field.name = Some("Native note".into());
    field.actions = vec!["setValue".into()];
    {
        let mut m = catalog.backend.0.model.lock().unwrap();
        m.filtered_observation = true;
        m.semantic_elements = Some(vec![field, content(78, "Other")]);
    }
    let first = exec(&server, "first", "return await app.look();");
    let target = first.data["value"]["view"]["elements"][0]["id"].clone();
    exec(&server, "other", "await app.look({text:'Other'});");
    let write = exec(
        &server,
        "write",
        &format!("return await app.setValue({{target:{target},value:'fresh 中文 🌍'}});"),
    );
    assert!(!write.is_error, "{}", write.data);
    assert_eq!(
        *catalog.backend.0.set_values.lock().unwrap(),
        vec![(ElementId(77), "fresh 中文 🌍".into())]
    );
    assert!(catalog.backend.0.input_targets.lock().unwrap().is_empty());
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 1);
}

#[test]
fn historical_native_handle_never_writes_removed_replaced_or_changed_meaning() {
    for change in [
        "removed", "replaced", "disabled", "renamed", "actions", "context",
    ] {
        let (server, catalog) = agent();
        let mut field = content(77, "Native note");
        field.role = "text_field".into();
        field.name = Some("Native note".into());
        field.actions = vec!["setValue".into()];
        if change == "context" {
            field.label = "Native note | Document A".into();
        }
        {
            let mut m = catalog.backend.0.model.lock().unwrap();
            m.filtered_observation = true;
            m.semantic_elements = Some(vec![field.clone(), content(78, "Other")]);
        }
        let first = exec(&server, "first", "return await app.look();");
        let target = first.data["value"]["view"]["elements"][0]["id"].clone();
        exec(&server, "filter", "await app.look({text:'Other'});");
        match change {
            "replaced" => {
                field.rebind_identity = Some("different object, same label and weak ID".into())
            }
            "disabled" => field.enabled = Some(false),
            "renamed" => field.name = Some("Different meaning".into()),
            "actions" => field.actions.clear(),
            "context" => field.label = "Native note | Document B".into(),
            _ => {}
        }
        catalog.backend.0.model.lock().unwrap().semantic_elements = Some(if change == "removed" {
            vec![]
        } else {
            vec![field]
        });
        let result = exec(
            &server,
            "write",
            &format!("await app.setValue({{target:{target},value:'must not write'}});"),
        );
        assert!(result.is_error, "{change}: {}", result.data);
        assert!(
            catalog.backend.0.set_values.lock().unwrap().is_empty(),
            "{change}"
        );
        assert_eq!(
            catalog.backend.0.actions.load(Ordering::SeqCst),
            0,
            "{change}"
        );
    }
}

#[test]
fn historical_subtree_obtains_fresh_source_without_input_or_pixels() {
    let (server, catalog) = agent();
    let mut parent = content(7, "File");
    parent.name = Some("File".into());
    parent.role = "menu_item".into();
    {
        let mut m = catalog.backend.0.model.lock().unwrap();
        m.filtered_observation = true;
        m.menu_scope = true;
        m.subtree_scope = true;
        m.semantic_elements = Some(vec![parent, content(8, "Other")]);
    }
    let first = exec(&server, "first", "return await app.look({scope:'menu'});");
    let target = first.data["value"]["view"]["elements"][0]["id"].clone();
    exec(&server, "filter", "await app.look({text:'Other'});");
    let sub = exec(
        &server,
        "sub",
        &format!("return await app.look({{target:{target}}});"),
    );
    assert!(!sub.is_error, "{}", sub.data);
    let scopes = catalog.backend.0.observe_scopes.lock().unwrap();
    assert_eq!(
        scopes
            .iter()
            .filter(|s| **s == ObserveScopeKind::Menu)
            .count(),
        2
    );
    assert_eq!(scopes.last(), Some(&ObserveScopeKind::Subtree));
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
    assert_eq!(catalog.backend.0.captures.load(Ordering::SeqCst), 0);
}

#[test]
fn first_text_read_after_historical_setter_uses_new_binding_then_keeps_pages() {
    let (server, catalog) = agent();
    let mut field = content(77, "Native note");
    field.role = "text_field".into();
    field.name = Some("Native note".into());
    field.value = Some("old".into());
    field.actions = vec!["setValue".into()];
    let mut changed = field.clone();
    changed.value = Some("new 中文 🌍".into());
    {
        let mut m = catalog.backend.0.model.lock().unwrap();
        m.filtered_observation = true;
        m.semantic_elements = Some(vec![field, content(78, "Other")]);
        m.semantics_after_action = Some(vec![changed]);
    }
    let first = exec(&server, "first", "return await app.look();");
    let target = first.data["value"]["view"]["elements"][0]["id"].clone();
    exec(&server, "filter", "await app.look({text:'Other'});");
    let result=exec(&server,"write-read",&format!("await app.setValue({{target:{target},value:'new 中文 🌍'}}); const first=await app.readText({{target:{target},limit:4}}); const next=await app.readText({{target:{target},offset:first.next_offset}}); return {{text:first.text+next.text}};"));
    assert!(!result.is_error, "{}", result.data);
    assert_eq!(result.data["value"]["result"]["text"], "new 中文 🌍");
    assert_eq!(catalog.backend.0.set_values.lock().unwrap().len(), 1);
}

#[test]
fn intervening_look_cannot_silently_rebind_a_text_continuation() {
    let (server, catalog) = agent();
    {
        let mut m = catalog.backend.0.model.lock().unwrap();
        m.filtered_observation = true;
        m.semantic_elements = Some(vec![
            content(1, "Long text to paginate"),
            content(2, "Other"),
        ]);
    }
    let first = exec(&server, "first", "return await app.look();");
    let target = first.data["value"]["view"]["elements"][0]["id"].clone();
    let page = exec(
        &server,
        "page",
        &format!("return await app.readText({{target:{target},limit:4}});"),
    );
    assert!(!page.is_error, "{}", page.data);
    exec(&server, "other", "await app.look({text:'Other'});");
    let before = catalog.backend.0.observes.load(Ordering::SeqCst);
    let next = exec(
        &server,
        "next",
        &format!("return await app.readText({{target:{target},offset:4}});"),
    );
    assert!(next.is_error, "{}", next.data);
    assert_eq!(catalog.backend.0.observes.load(Ordering::SeqCst), before);
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
}

#[test]
fn invalid_text_page_arguments_name_the_field_and_explain_the_end_marker() {
    let (server, catalog) = agent();
    for (argument, message) in [
        ("offset:null", "next_offset:null means the text has ended"),
        ("offset:-1", "readText offset must be an integer from 0"),
        (
            "limit:1",
            "readText limit must be an integer from 2 to 16384",
        ),
    ] {
        let result = exec(
            &server,
            argument,
            &format!("await app.readText({{target:'w1.e1',{argument}}});"),
        );
        assert_eq!(
            result.data["error"]["code"], "invalid_arguments",
            "{}",
            result.data
        );
        assert!(
            result.data["error"]["message"]
                .as_str()
                .unwrap()
                .contains(message),
            "{}",
            result.data
        );
    }
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
    assert_eq!(catalog.backend.0.observes.load(Ordering::SeqCst), 0);
}

#[test]
fn unknown_look_cursor_preserves_the_current_page_and_unrelated_object_handles() {
    let (server, catalog) = agent();
    {
        let mut model = catalog.backend.0.model.lock().unwrap();
        model.semantic_elements = Some(vec![content(200, "Earlier control")]);
        model.filtered_observation = true;
    }
    let history = exec(&server, "earlier_control", "await app.look();");
    let target = &history.data["value"]["view"]["elements"][0]["id"];
    {
        let mut model = catalog.backend.0.model.lock().unwrap();
        model.semantic_pages.push_back(controlled_page(
            79,
            (1..=80).map(|i| content(i, "Current row")).collect(),
            true,
        ));
        model
            .semantic_pages
            .push_back(controlled_page(80, vec![content(81, "Last row")], false));
    }
    let page = exec(
        &server,
        "current_page",
        "await app.look({role:'static_text'});",
    );
    let cursor = &page.data["value"]["view"]["semantics"]["next"];
    assert!(cursor.is_string(), "{}", page.data);
    let typo = exec(
        &server,
        "foreign_cursor",
        "await app.look({cursor:'another-page'});",
    );
    assert_eq!(typo.data["error"]["code"], "stale_cursor");
    let last = exec(
        &server,
        "finish_current",
        &format!("await app.look({{cursor:{cursor}}});"),
    );
    assert_eq!(
        last.data["value"]["view"]["elements"][0]["value"],
        "Last row"
    );
    let earlier = exec(
        &server,
        "earlier_text",
        &format!("return await app.readText({target});"),
    );
    assert_eq!(earlier.data["value"]["result"]["text"], "Earlier control");
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
}

#[test]
fn an_expired_look_cursor_clears_the_old_view_and_input_handles() {
    let (server, catalog) = agent();
    {
        let mut model = catalog.backend.0.model.lock().unwrap();
        // The first native page fits in the runtime but needs multiple model
        // pages. A locator read of the same window replaces its native binding.
        model.semantic_elements = Some(vec![content(1, "Still present")]);
        model.filtered_observation = true;
        model.semantic_pages.push_back(controlled_page(
            79,
            (1..=80).map(|i| content(i, &"x".repeat(260))).collect(),
            false,
        ));
    }
    let failed = exec(
        &server,
        "expired_page",
        r#"
        const first = await app.look();
        await app.getByRole('button').waitFor({state:'detached', timeout:0});
        await app.look({cursor:first.semantics.next});
    "#,
    );
    assert_eq!(
        failed.data["error"]["code"], "stale_cursor",
        "{}",
        failed.data
    );
    assert!(failed.data["value"]["view"].is_null() && failed.image.is_none());
    let old = exec(&server, "expired_id", "return await app.readText('w1.e1');");
    assert_eq!(old.data["error"]["code"], "target_changed", "{}", old.data);
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
}

#[test]
fn buffered_control_can_be_verified_after_press_without_renewing_duplicates() {
    for duplicate in [false, true] {
        let (server, catalog) = agent();
        let first = deep_button();
        let mut second = Element {
            role: "button".into(),
            actions: vec!["press".into()],
            can_press: true,
            ..content(138, "Second")
        };
        if duplicate {
            second.identity = first.identity.clone();
            second.rebind_identity = first.rebind_identity.clone();
        }
        let mut changed = second.clone();
        changed.value = Some("Pressed".into());
        {
            let mut model = catalog.backend.0.model.lock().unwrap();
            model.semantic_elements = Some(vec![first.clone(), second]);
            model.semantics_after_action = Some(vec![first, changed]);
        }
        let reply = exec(
            &server,
            "verify_buffered",
            r#"
            const first = await app.look({limit:1});
            const last = await app.look({cursor:first.semantics.next});
            const target = last.elements[0].id;
            await app.click(target);
            return (await app.readText({target})).text;
        "#,
        );
        assert_eq!(
            *catalog.backend.0.pressed_elements.lock().unwrap(),
            [ElementId(138)],
            "{}",
            reply.data
        );
        if duplicate {
            assert_code(&reply, "target_changed");
        } else {
            assert!(!reply.is_error, "{}", reply.data);
            assert_eq!(reply.data["value"]["result"], "Pressed");
        }
    }
}

#[test]
fn native_cursor_can_revoke_but_not_grant_renewal_on_a_mixed_output_page() {
    for (collision, index) in [(false, 0), (true, 0), (false, 1)] {
        let (server, catalog) = agent();
        let buffered = content(3, "Buffered");
        let mut next = content(4, "New");
        if collision {
            next.rebind_identity = buffered.rebind_identity.clone();
        }
        {
            let mut model = catalog.backend.0.model.lock().unwrap();
            model.semantic_pages.extend([
                controlled_page(
                    2,
                    vec![content(1, "One"), content(2, "Two"), buffered.clone()],
                    true,
                ),
                controlled_page(3, vec![next.clone()], false),
            ]);
            // After consumption, the requested row appears on its own. A
            // later unique match must not promote an unproven credential.
            model.semantic_elements = Some(vec![if index == 0 { buffered } else { next }]);
        }
        let reply = exec(
            &server,
            "mixed_page",
            &format!(
                r#"
            const first = await app.look({{limit:2}});
            const last = await app.look({{cursor:first.semantics.next}});
            const target = last.elements[{index}].id;
            await app.keypress('ESC');
            return (await app.readText(target)).text;
        "#
            ),
        );
        assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 1);
        if !collision && index == 0 {
            assert_eq!(reply.data["value"]["result"], "Buffered", "{}", reply.data);
        } else {
            assert_code(&reply, "target_changed");
        }
    }
}

#[test]
fn interactive_pages_keep_the_filter_and_budget_across_buffer_and_native_cursor() {
    let (server, catalog) = agent();
    let button = |id| Element {
        id: ElementId(id),
        name: Some(format!("Control {id}")),
        ..deep_button()
    };
    {
        let mut model = catalog.backend.0.model.lock().unwrap();
        model.filtered_observation = true;
        model.semantic_pages.extend([
            controlled_page(
                3,
                vec![content(1, "noise"), button(2), button(3), button(4)],
                true,
            ),
            controlled_page(5, vec![content(5, "more noise"), button(6)], false),
        ]);
    }
    let first = exec(
        &server,
        "first",
        "await app.look({interactive:true,limit:2});",
    );
    let view = &first.data["value"]["view"];
    let cursor = &view["semantics"]["next"];
    assert!(cursor.is_string(), "{}", first.data);
    let last = exec(
        &server,
        "second",
        &format!("await app.look({{cursor:{cursor}}});"),
    );
    let tail = &last.data["value"]["view"];
    for (page, names) in [
        (view, ["Control 2", "Control 3"]),
        (tail, ["Control 4", "Control 6"]),
    ] {
        assert_eq!(
            page["semantics"]["query"],
            json!({"interactive":true,"limit":2})
        );
        assert_eq!(page["elements"].as_array().unwrap().len(), 2);
        assert_eq!(page["elements"][0]["name"], names[0]);
        assert_eq!(page["elements"][1]["name"], names[1]);
    }
    assert_eq!(tail["semantics"]["traversal_complete"], true);
    assert_eq!(tail["semantics"]["complete"], false);
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
}

#[test]
fn interactive_reads_skip_noise_keep_real_ids_and_reset_the_default_view() {
    let (server, catalog) = agent();
    let mut set_only = content(91, "draft");
    set_only.role = "text_field".into();
    set_only.actions = vec!["setValue".into()];
    let mut rows: Vec<_> = (1..=60)
        .map(|i| content(i, &format!("Receipt {i}")))
        .collect();
    rows.extend([deep_button(), set_only]);
    catalog.backend.0.model.lock().unwrap().semantic_elements = Some(rows);
    let controls = exec(&server, "controls", "await app.look({interactive:true});");
    let view = &controls.data["value"]["view"];
    assert_eq!(view["elements"].as_array().unwrap().len(), 2, "{view}");
    assert_eq!(view["elements"][1]["actions"], json!(["setValue"]));
    let id = &view["elements"][0]["id"];
    let all = exec(&server, "all", "await app.look();");
    let all = &all.data["value"]["view"];
    assert_eq!(all["kind"], "full");
    assert_eq!(all["elements"][0]["id"], *id);
    assert_eq!(all["elements"].as_array().unwrap().len(), 62);
    let click = exec(&server, "target", &format!("await app.click({id});"));
    assert!(!click.is_error, "{}", click.data);
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 1);
}

#[test]
fn filtering_a_passive_duplicate_cannot_make_a_display_id_renewable() {
    let (server, catalog) = agent();
    let button = deep_button();
    let mut passive = button.clone();
    passive.id = ElementId(138);
    passive.can_press = false;
    passive.actions.clear();
    catalog.backend.0.model.lock().unwrap().semantic_elements = Some(vec![button.clone()]);
    let source = "await app.look({interactive:true,limit:1,full:true});";
    let first = exec(&server, "unique", source);
    let old = &first.data["value"]["view"]["elements"][0]["id"];
    assert!(old.is_string(), "{}", first.data);
    catalog.backend.0.model.lock().unwrap().semantic_elements = Some(vec![passive, button]);
    let next = exec(&server, "duplicate", source);
    let rows = next.data["value"]["view"]["elements"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_ne!(rows[0]["id"], *old);
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
}

#[test]
fn empty_interactive_query_has_no_automatic_pixel_cost() {
    let (server, catalog) = agent();
    let mut heading = content(2, "Menu only");
    heading.actions.push("showMenu".into());
    catalog.backend.0.model.lock().unwrap().semantic_elements =
        Some(vec![content(1, "passive"), heading]);
    let reply = exec(&server, "sparse", "await app.look({interactive:true});");
    let view = &reply.data["value"]["view"];
    assert_eq!(view["elements"], json!([]), "{}", reply.data);
    assert_eq!(view["semantics"]["query"]["interactive"], true);
    assert!(view.get("image").is_none());
    assert!(reply.image.is_none());
}
