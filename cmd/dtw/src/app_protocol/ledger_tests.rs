//! Controlled native provider. The object in slot 3 survives reordering.
//! Only the retained ancestry proof detects the change between resolution
//! and the payload. The journal is independent of the script receipt.
use super::*;
use crate::app_protocol::projection::mcp_execution;

const REVIEW: &str =
    "app.getByRole('button',{name:'Reviewed', exact:true,within:{role:'group',name:'Ledger 137'}})";
const VERIFY: &str = "{timeout:1500,verify:{role:'static_text',name:'Confirmed · 137',transition:'appeared',timeout:0}}";
const FIELD: &str = "app.getByRole('text_field',{name:'Summary',within:{role:'group',name:'Ledger 137'},inWindow:{title:'Ledger desk'}})";

#[derive(Default)]
struct Desk {
    mode: &'static str,
    reordered: bool,
    gate: Option<WorkerGate>,
    probes: usize,
    rescan_timed_out: bool,
    samples: usize,
    occluded_captures: Option<usize>,
    cleanup_attempts: usize,
    journal: Vec<(u64, u64)>,
    field: Option<(u64, u64, String)>,
    field_app: Option<AppInstance>,
}

impl Desk {
    fn key(&self, slot: u64) -> u64 {
        match slot {
            3 if self.reordered => 139,
            5 if self.reordered => 137,
            5 if matches!(self.mode, "duplicate" | "later_duplicate") => 137,
            _ => slot + 134,
        }
    }
    fn group(&self, slot: u64) -> Element {
        let mut group = row("group", slot + 1, &format!("Ledger {}", self.key(slot)));
        if self.mode == "truncated" && slot == 5 {
            group.name_incomplete = true;
        }
        if self.mode == "replace_parent" && self.probes > 0 {
            group.rebind_identity = Some(format!("other:{slot}"));
        }
        if self.mode == "no_proof" {
            group.rebind_identity = None;
        }
        group
    }
}

#[derive(Clone, Default)]
struct Ledger(Arc<Mutex<Desk>>);

#[derive(Default)]
struct Proof {
    before: Option<Instant>,
    absent: Option<AbsentReceipt>,
    parent: Option<(u64, u64)>,
    groups: Vec<(u64, u64)>,
}
impl Factory for Ledger {
    type Provider = Self;
    fn catalog(&self) -> Result<Vec<Application>, Error> {
        let mut apps = vec![Application {
            app_id: APP.into(),
            app: application(),
            name: "Ledger".into(),
        }];
        let desk = self.0.lock().unwrap();
        if desk.mode.starts_with("members_") || (desk.mode == "late_member" && desk.probes > 0) {
            let mut second = application();
            second.pid += 1;
            apps.push(Application {
                app_id: APP.into(),
                app: second,
                name: "Ledger".into(),
            });
        }
        Ok(apps)
    }
    fn connect(&self) -> Result<Self, Error> {
        Ok(self.clone())
    }
    fn close_catalog(&self) -> Result<(), Error> {
        Ok(())
    }
}
fn row(role: &str, id: u64, name: &str) -> Element {
    Element {
        id: ElementId(id),
        identity: Some(format!("presentation:{id}")),
        rebind_identity: Some(format!("object:{id}")),
        label: name.into(),
        role: role.into(),
        name: Some(name.into()),
        name_incomplete: false,
        value: None,
        value_truncated: false,
        enabled: Some(true),
        focused: false,
        actions: match role {
            "button" => vec!["press".into()],
            "text_field" => vec!["setValue".into()],
            _ => vec![],
        },
        can_press: role == "button",
    }
}
fn changed() -> Error {
    Error::NativeFailure {
        code: "scope_changed".into(),
        message: "Retained group now belongs to another record".into(),
    }
}
fn delivered() -> ActionOutcome {
    ActionOutcome {
        dispatch: DispatchState::Dispatched,
        evidence: EffectEvidence::Unverified,
        error: None,
        delivery: None,
    }
}
impl Backend for Ledger {
    type Binding = Proof;
    fn locator_actions() -> LocatorActions {
        LocatorActions::Scoped
    }
    fn bind_locator(
        binding: &mut Proof,
        before: Option<Instant>,
        absent: Option<AbsentReceipt>,
    ) -> Result<(), Error> {
        binding.absent = absent;
        binding.before = before;
        Ok(())
    }
    fn finish_execution(&self) -> Result<(), Error> {
        let mut desk = self.0.lock().unwrap();
        desk.cleanup_attempts += 1;
        if desk.mode == "cleanup_failure" {
            return Err(Error::NativeFailure {
                code: "scene_cleanup_failed".into(),
                message: "Controlled cleanup failure".into(),
            });
        }
        Ok(())
    }
    fn stamp(&self) -> ProviderStamp {
        ProviderStamp {
            id: "ledger".into(),
            generation: 1,
        }
    }
    fn supports(&self, _: Capability) -> bool {
        true
    }
    fn uses_foreground_capture(&self) -> bool {
        self.0.lock().unwrap().occluded_captures.is_some()
    }
    fn capture(
        &self,
        _: &WindowTarget,
        _: &CallContext<'_>,
    ) -> Result<BackendObservation<Proof>, Error> {
        let mut desk = self.0.lock().unwrap();
        *desk
            .occluded_captures
            .as_mut()
            .ok_or(Error::UnsupportedCapability)? += 1;
        Err(Error::NativeFailure {
            code: "windows_capture_occluded".into(),
            message: "The controlled ledger is covered".into(),
        })
    }
    fn windows(&self, app: &AppInstance, _: &CallContext<'_>) -> Result<WindowInventory, Error> {
        let mut desk = self.0.lock().unwrap();
        if desk.mode == "rescan_timeout" && desk.probes > 0 && !desk.rescan_timed_out {
            // Fail the next inventory only after the first traversal proved
            // the child absent. A short wall-clock budget could expire before
            // the second attempt even started on a loaded runner.
            desk.rescan_timed_out = true;
            return Err(Error::NativeFailure {
                code: "wait_timeout".into(),
                message: "Controlled inventory timeout".into(),
            });
        }
        let sibling = app.pid != application().pid;
        if desk.mode == "members_partial" && sibling {
            return Err(Error::NativeFailure {
                code: "member_unavailable".into(),
                message: "Failed inventory".into(),
            });
        }
        let titles = match desk.mode {
            "members_unique" if !sibling => ["Unrelated desk", "Secondary"],
            "members_vanished" if !sibling && desk.probes > 0 => return Ok(test_inventory(vec![])),
            "members_vanished" if sibling => ["New active", "Other visible"],
            "changed_baseline" if desk.samples > 0 => ["Replacement", "Ledger desk"],
            "new_document" if !desk.journal.is_empty() => ["New account", "Ledger desk"],
            "duplicate_window" => ["Ledger desk", "Ledger desk"],
            "untitled" => ["", "Ledger desk"],
            _ => ["Other", "Ledger desk"],
        };
        Ok(test_inventory(
            titles
                .into_iter()
                .enumerate()
                .map(|(i, title)| WindowInfo {
                    scene: None,
                    visible: true,
                    target: WindowTarget {
                        app: app.clone(),
                        native_id: i as u64 + 1,
                        generation: 1,
                    },
                    title: title.into(),
                })
                .collect(),
        ))
    }
    fn supports_observe_scope(&self, scope: ObserveScopeKind) -> bool {
        scope == ObserveScopeKind::Window
            || (matches!(
                scope,
                ObserveScopeKind::NamedWindow | ObserveScopeKind::Descendants
            ) && self.0.lock().unwrap().mode != "unsupported")
    }
    fn observe(
        &self,
        target: &WindowTarget,
        call: &CallContext<'_>,
    ) -> Result<BackendObservation<Proof>, Error> {
        self.observe_scoped(
            target,
            &ObserveQuery::default(),
            ObserveScope::Window,
            None,
            call,
        )
    }
    fn observe_page(
        &self,
        target: &WindowTarget,
        query: &ObserveQuery,
        call: &CallContext<'_>,
    ) -> Result<BackendObservation<Proof>, Error> {
        self.observe_scoped(target, query, ObserveScope::Window, None, call)
    }
    fn observe_scoped(
        &self,
        target: &WindowTarget,
        query: &ObserveQuery,
        scope: ObserveScope,
        prior: Option<&Proof>,
        call: &CallContext<'_>,
    ) -> Result<BackendObservation<Proof>, Error> {
        call.remaining()?;
        let mut desk = self.0.lock().unwrap();
        let mut binding = Proof::default();
        let mode = desk.mode;
        let mut elements = Vec::new();
        let mut next = false;
        let mut complete = true;
        if let ObserveScope::Descendants(parent) = scope {
            let slot = parent.0 - 1;
            let key = desk.key(slot);
            if !prior.is_some_and(|p| p.groups.contains(&(slot, key))) {
                return Err(changed());
            }
            binding.parent = Some((slot, key));
            desk.probes += 1;
            let mut child = row("button", 100 + slot, "Reviewed");
            match mode {
                "disabled" => child.enabled = Some(false),
                "delay" | "replace" if desk.probes == 1 => child.enabled = Some(false),
                "replace" => child.rebind_identity = Some("replacement".into()),
                "unknown_enabled" => child.enabled = None,
                "nonpressable" => child.actions.clear(),
                "slow" => std::thread::sleep(Duration::from_millis(40)),
                "partial_child" => complete = false,
                "two_children" => elements.push(row("button", 500, "Reviewed")),
                _ => {}
            }
            if !matches!(mode, "no_child" | "rescan_timeout")
                && !(mode == "replace_parent" && desk.probes > 1)
            {
                elements.push(child);
            }
            let mut field = row("text_field", 200 + slot, "Summary");
            field.value = Some(
                desk.field
                    .as_ref()
                    .map_or_else(String::new, |v| v.2.clone()),
            );
            if mode == "partial_value" {
                field.value_truncated = true;
            }
            if mode == "read_only" {
                field.actions.clear();
            }
            if mode == "private_ambiguity" {
                field.value = Some("private-form-sentinel".into());
                field.label = "Summary | private-form-sentinel".into();
                let mut second = field.clone();
                second.id = ElementId(902);
                second.identity = Some("second".into());
                second.rebind_identity = Some("different".into());
                elements.push(second);
            }
            elements.push(field);
        } else if query.role.as_deref() == Some("static_text") {
            desk.samples += 1;
            // The inventory before and after this transient document switch
            // still reports the original title. Only an observation bound
            // to that title will detect that this is the wrong document.
            if (scope == ObserveScope::NamedWindow
                && mode == "foreign_before"
                && desk.journal.is_empty())
                || (scope == ObserveScope::PressedWindow
                    && mode == "foreign_after"
                    && !desk.journal.is_empty())
            {
                return Err(changed());
            }
            // Same native window and title, but a different AX root or document
            // now contains a matching, pre-existing receipt. A fresh title-only
            // query would accept it. Only a post-press pinned query can refuse.
            if mode == "same_title_replaced"
                && !desk.journal.is_empty()
                && scope == ObserveScope::PressedWindow
            {
                return Err(changed());
            }
            if mode == "paged_baseline_gap" {
                next = true;
                complete = false;
            }
            if mode == "baseline_gap" || (!desk.journal.is_empty() && mode == "partial_receipt") {
                complete = false;
            }
            if mode == "old"
                || (!desk.journal.is_empty() && !matches!(mode, "lost" | "partial_receipt"))
            {
                elements.push(row("static_text", 50, "Confirmed · 137"));
                if mode == "two_receipts" {
                    elements.push(row("static_text", 51, "Confirmed · 137"));
                }
            }
        } else {
            for slot in 0..7 {
                if mode == "missing" && slot == 3 {
                    continue;
                }
                if slot == 5
                    && query.role.as_deref() == Some("group")
                    && matches!(mode, "later_duplicate" | "paged" | "paged_gap")
                {
                    next = true;
                    continue;
                }
                binding.groups.push((slot, desk.key(slot)));
                elements.push(desk.group(slot));
                elements.push(row("button", 100 + slot, "Reviewed"));
            }
            if mode == "paged_gap" && next {
                complete = false;
            }
            if mode == "partial_parent" {
                complete = false;
            }
        }
        elements.retain(|e| query.role.as_ref().is_none_or(|r| r == &e.role));
        let visited = elements.len() as u32;
        let discovery = Some(DiscoveryPage {
            visited,
            complete: complete && !next,
            has_more: next,
            reason: (!complete).then(|| {
                if mode.starts_with("paged_") {
                    "native_read_gap".into()
                } else {
                    "ownership_unproven".into()
                }
            }),
        });
        Ok(BackendObservation {
            target: target.clone(),
            binding,
            elements,
            image: None,
            discovery,
        })
    }
    fn continue_observation(
        &self,
        target: &WindowTarget,
        _: &Proof,
        _: &CallContext<'_>,
    ) -> Result<BackendObservationPage, Error> {
        let desk = self.0.lock().unwrap();
        Ok(BackendObservationPage {
            target: target.clone(),
            elements: vec![desk.group(5)],
            discovery: DiscoveryPage {
                visited: 7,
                complete: true,
                has_more: false,
                reason: None,
            },
        })
    }
    fn group_hints(
        &self,
        _: &WindowTarget,
        _: &Proof,
        elements: [ElementId; 2],
        _: &CallContext<'_>,
    ) -> Result<Option<[String; 2]>, Error> {
        let desk = self.0.lock().unwrap();
        Ok(Some(match desk.mode {
            "same_parent" => ["Ledger".into(), "Ledger".into()],
            "overlong" => ["L".repeat(81), "Other".into()],
            _ => elements.map(|el| format!("Ledger {}", desk.key(el.0 - 100))),
        }))
    }
    fn press(
        &self,
        target: &WindowTarget,
        binding: &Proof,
        id: ElementId,
        call: &CallContext<'_>,
    ) -> ActionOutcome {
        let gate = self.0.lock().unwrap().gate.take();
        if let Some(gate) = gate {
            gate.wait();
        }
        if let Err(error) = call.remaining() {
            return ActionOutcome::rejected(error);
        }
        let mut desk = self.0.lock().unwrap();
        if desk.mode == "slow_admission" {
            std::thread::sleep(Duration::from_millis(80));
        }
        if binding.before.is_some_and(|time| Instant::now() >= time) {
            return ActionOutcome::rejected(Error::NativeFailure {
                code: "wait_timeout".into(),
                message: "Late native admission".into(),
            });
        }
        let slot = id.0 - 100;
        let key = desk.key(slot);
        if binding.parent != Some((slot, key)) {
            return ActionOutcome::rejected(changed());
        }
        if let Some(receipt) = &binding.absent {
            assert_eq!(receipt.role, "static_text");
            assert_eq!(receipt.name, "Confirmed · 137");
            if matches!(desk.mode, "old" | "late_gap") {
                return ActionOutcome::rejected(Error::NativeFailure {
                    code: if desk.mode == "old" {
                        "condition_already_true"
                    } else {
                        "condition_unproven"
                    }
                    .into(),
                    message: "Final receipt check rejected the action".into(),
                });
            }
        }
        if matches!(desk.mode, "revoked_access" | "focus_switch") {
            return ActionOutcome::rejected(Error::NativeFailure {
                code: if desk.mode == "revoked_access" {
                    "permission_denied"
                } else {
                    "focus_changed"
                }
                .into(),
                message: "Controlled receiver no longer available".into(),
            });
        }
        if desk.mode == "silent_rejection" {
            return ActionOutcome {
                dispatch: DispatchState::NotDispatched,
                ..delivered()
            };
        }
        desk.journal.push((target.native_id, key));
        if desk.mode == "silent_unknown" {
            return ActionOutcome {
                dispatch: DispatchState::Unknown,
                ..delivered()
            };
        }
        if desk.mode == "unknown" {
            return ActionOutcome::unknown(Error::TimedOut);
        }
        delivered()
    }
    fn set_value(
        &self,
        target: &WindowTarget,
        binding: &Proof,
        id: ElementId,
        value: &str,
        _: &CallContext<'_>,
    ) -> ActionOutcome {
        let mut desk = self.0.lock().unwrap();
        let slot = id.0 - 200;
        let key = desk.key(slot);
        if binding.parent != Some((slot, key)) {
            return ActionOutcome::rejected(changed());
        }
        desk.field_app = Some(target.app.clone());
        desk.field = Some((target.native_id, key, value.into()));
        delivered()
    }
}

fn desk(mode: &'static str) -> (Arc<Server<Ledger>>, Ledger) {
    let provider = Ledger::default();
    provider.0.lock().unwrap().mode = mode;
    (Server::new(provider.clone()), provider)
}
fn run(server: &Arc<Server<Ledger>>, id: &str, source: &str) -> Reply {
    let reply = match server.begin(json!(id), "exec", input(source)) {
        Started::Reply(reply) => reply,
        Started::Call(call) => server.run(&call),
        Started::InFlight(_) => panic!("unexpected replay in flight"),
    };
    mcp_execution(reply)
}
#[test]
fn bundled_review_example_reports_one_verified_write_without_a_repeated_view() {
    let skill = include_str!("../../../../skills/dtw/SKILL.md").replace("\r\n", "\n");
    let source = skill
        .split("```javascript\n")
        .skip(1)
        .map(|block| block.split_once("```").unwrap().0)
        .find(|block| block.contains("Ledger 137"))
        .expect("the Skill must show a scoped, verified press");
    let (server, ledger) = desk("normal");
    let reply = run(&server, "skill-review", source);
    assert_eq!(reply.data["result"], "satisfied", "{}", reply.data);
    assert_eq!(reply.data["effects"]["dispatch"], json!({"dispatched":1}));
    assert_eq!(
        reply.data["effects"]["verifications"][0]["status"],
        "satisfied"
    );
    assert!(reply.data.get("view").is_none());
    assert_eq!(ledger.0.lock().unwrap().journal, [(1, 137)]);

    let (server, ledger) = desk("old");
    let reply = run(&server, "skill-existing", source);
    assert_eq!(reply.data["failure"]["code"], "condition_already_true");
    assert_eq!(reply.data["failure"]["dispatch"], "not_dispatched");
    assert!(ledger.0.lock().unwrap().journal.is_empty());
}

#[test]
fn explicit_titles_count_all_members_but_route_only_to_the_unique_owner() {
    for (mode, expected) in [
        ("members_duplicate", Some("selector_ambiguous")),
        ("members_partial", Some("selector_unproven")),
        ("members_unique", None),
    ] {
        let (server, ledger) = desk(mode);
        let result = run(
            &server,
            "set",
            &format!("await {FIELD}.setValue('changed',{{timeout:0}});"),
        );
        let desk = ledger.0.lock().unwrap();
        if let Some(code) = expected {
            assert_eq!(
                result.data["failure"]["code"], code,
                "{mode}: {}",
                result.data
            );
            assert_eq!(result.data["failure"]["diagnostics"]["stage"], "window");
            assert!(desk.field.is_none());
        } else {
            assert!(!result.is_error, "{}", result.data);
            assert_eq!(desk.field.as_ref(), Some(&(2, 137, "changed".into())));
            assert_eq!(desk.field_app.as_ref().unwrap().pid, application().pid + 1);
        }
    }
}

#[test]
fn disappearing_window_must_not_retarget_a_sibling_with_the_same_groups() {
    let (server, ledger) = desk("members_vanished");
    let result = run(
        &server,
        "vanished",
        &format!("await {REVIEW}.click({{timeout:0}});"),
    );
    assert_eq!(
        result.data["failure"]["code"], "scope_changed",
        "{}",
        result.data
    );
    assert!(ledger.0.lock().unwrap().journal.is_empty());
}

#[test]
fn scoped_click_waits_for_the_entire_census_and_freezes_options() {
    let (server, ledger) = desk("paged");
    let result = run(
        &server,
        "click",
        "
        const within={role:'group',name:'Ledger 137'};
        const review=app.getByRole('button',{within,name:'Reviewed',exact:true});
        within.name='Ledger 139';
        return await review.click({timeout:0});",
    );
    assert!(!result.is_error, "{}", result.data);
    assert_eq!(result.data["effects"]["dispatch"], json!({"dispatched":1}));
    assert_eq!(ledger.0.lock().unwrap().journal, [(1, 137)]);
    assert!(!result.data.to_string().contains("object:"));
}

#[test]
fn ambiguous_form_labels_do_not_expose_values_in_diagnostics_or_js_errors() {
    for caught in [false, true] {
        let (server, ledger) = desk("private_ambiguity");
        let action = format!("await {FIELD}.setValue('blocked',{{timeout:0}});");
        let source = if caught {
            format!("try{{{action}}}catch(e){{return e.details}}")
        } else {
            action
        };
        let result = run(&server, "private", &source);
        assert_eq!(result.is_error, !caught, "{}", result.data);
        let hints = if caught {
            &result.data["result"]["candidates"]
        } else {
            &result.data["failure"]["diagnostics"]["selector"]["candidates"]
        };
        assert_eq!(hints.as_array().map(Vec::len), Some(2), "{}", result.data);
        assert!(
            !result.data.to_string().contains("private-form-sentinel"),
            "{}",
            result.data
        );
        assert!(ledger.0.lock().unwrap().field.is_none());
    }
}

#[test]
fn ambiguity_hints_distinguish_retained_buttons_without_field_data_or_authority() {
    for mode in ["normal", "same_parent", "overlong"] {
        let (server, ledger) = desk(mode);
        let reply = run(
            &server,
            "dup",
            "await app.getByRole('button',{name:'Reviewed',exact:true}).click()",
        );
        assert_eq!(
            reply.data["failure"]["code"], "selector_ambiguous",
            "{}",
            reply.data
        );
        let rows = reply.data["failure"]["diagnostics"]["selector"]["candidates"]
            .as_array()
            .unwrap();
        assert_eq!(rows.len(), 2);
        for (n, row) in rows.iter().enumerate() {
            if mode == "normal" {
                assert_eq!(row["context"], format!("Ledger {}", 134 + n));
            } else {
                assert!(row.get("context").is_none());
            }
            assert!(row.get("value").is_none() && row.get("id").is_none());
        }
        assert!(ledger.0.lock().unwrap().journal.is_empty());
    }
}

#[test]
fn controlled_reorder_before_first_payload_never_retargets() {
    let (server, ledger) = desk("normal");
    let (gate, barrier) = TestGate::pair();
    ledger.0.lock().unwrap().gate = Some(gate);
    let source = format!("await {REVIEW}.click();");
    let call = std::thread::spawn({
        let server = server.clone();
        let source = source.clone();
        move || run(&server, "first", &source)
    });
    barrier.entered();
    ledger.0.lock().unwrap().reordered = true;
    barrier.release();
    let result = call.join().unwrap();
    assert_eq!(
        result.data["failure"]["code"], "scope_changed",
        "{}",
        result.data
    );
    assert_eq!(
        result.data["effects"]["dispatch"],
        json!({"not_dispatched":1})
    );
    assert!(ledger.0.lock().unwrap().journal.is_empty());
    let second = run(&server, "new-query", &source);
    assert!(!second.is_error, "{}", second.data);
    assert_eq!(ledger.0.lock().unwrap().journal, [(1, 137)]);
}

#[test]
fn receipt_that_appears_during_preparation_stops_the_first_payload() {
    let (server, ledger) = desk("normal");
    let (gate, barrier) = TestGate::pair();
    ledger.0.lock().unwrap().gate = Some(gate);
    let call = std::thread::spawn(move || {
        run(
            &server,
            "wait-receipt",
            &format!("return await {REVIEW}.click({VERIFY});"),
        )
    });
    barrier.entered();
    ledger.0.lock().unwrap().mode = "old";
    barrier.release();
    let result = call.join().unwrap();
    assert_eq!(
        result.data["failure"]["code"], "condition_already_true",
        "{}",
        result.data
    );
    assert_eq!(result.data["failure"]["dispatch"], "not_dispatched");
    assert_eq!(result.data["failure"]["diagnostics"]["stage"], "verify");
    assert_eq!(
        result.data["effects"]["verifications"][0]["status"],
        "already_true"
    );
    assert!(ledger.0.lock().unwrap().journal.is_empty());
}

#[test]
fn cancel_between_resolution_and_payload_never_writes() {
    let (server, ledger) = desk("normal");
    let (gate, barrier) = TestGate::pair();
    ledger.0.lock().unwrap().gate = Some(gate);
    let source = format!("await {REVIEW}.click({VERIFY});");
    let worker = std::thread::spawn({
        let running = server.clone();
        move || run(&running, "pending", &source)
    });
    barrier.entered();
    server.cancel(&json!("pending"));
    barrier.release();
    let result = worker.join().unwrap();
    assert!(result.is_error, "{}", result.data);
    assert_eq!(result.data["error"]["code"], "cancelled", "{}", result.data);
    assert!(ledger.0.lock().unwrap().journal.is_empty());
}

// Independent controlled cases for the six matrix injection points. Real
// permission changes and physical takeover need their own native evidence.
#[test]
fn controlled_matrix_injections_stop_without_replay() {
    for (fault, code) in [
        ("revoked_access", "permission_denied"),
        ("focus_switch", "focus_changed"),
    ] {
        let (server, ledger) = desk("normal");
        let (gate, barrier) = TestGate::pair();
        ledger.0.lock().unwrap().gate = Some(gate);
        let call = std::thread::spawn(move || {
            run(
                &server,
                "write",
                &format!("await {REVIEW}.click({VERIFY}); await {REVIEW}.click();"),
            )
        });
        barrier.entered();
        ledger.0.lock().unwrap().mode = fault;
        barrier.release();
        let result = call.join().unwrap();
        assert_eq!(
            result.data["failure"]["code"], code,
            "{fault}: {}",
            result.data
        );
        assert_eq!(result.data["failure"]["dispatch"], "not_dispatched");
        assert!(ledger.0.lock().unwrap().journal.is_empty());
    }

    // The first page has a match. Its continuation changes the result.
    let (server, ledger) = desk("later_duplicate");
    let result = run(&server, "pagination", &format!("await {REVIEW}.click();"));
    assert_eq!(result.data["failure"]["code"], "selector_ambiguous");
    assert_eq!(result.data["failure"]["dispatch"], "not_dispatched");
    assert!(ledger.0.lock().unwrap().journal.is_empty());

    let (server, ledger) = desk("unknown");
    let result = run(
        &server,
        "unknown_dispatch",
        &format!("await {REVIEW}.click({VERIFY}); await {REVIEW}.click();"),
    );
    assert_eq!(result.data["failure"]["dispatch"], "unknown");
    assert_eq!(
        result.data["effects"]["verifications"][0]["status"],
        "unknown"
    );
    assert_eq!(ledger.0.lock().unwrap().journal, [(1, 137)]);

    // Deliver a write and discard the complete response before the client
    // can see it. A fresh connection recovers only via an independent read.
    let (server, ledger) = desk("normal");
    drop(run(
        &server,
        "lost_write_reply",
        &format!("await {REVIEW}.click({VERIFY});"),
    ));
    drop(server);
    let fresh = Server::new(ledger.clone());
    let result = run(
        &fresh,
        "recovery",
        "const r = app.getByRole('static_text',{name:'Confirmed · 137',exact:true});
         return (await r.waitFor({state:'attached',timeout:0})).element.name;",
    );
    assert_eq!(result.data["result"], "Confirmed · 137", "{}", result.data);
    assert!(result.data["effects"].is_null());
    assert_eq!(ledger.0.lock().unwrap().journal, [(1, 137)]);

    let (server, ledger) = desk("cleanup_failure");
    let result = run(
        &server,
        "cleanup",
        &format!("await {REVIEW}.click(); return true;"),
    );
    assert!(result.is_error, "{}", result.data);
    assert_eq!(
        result.data["shutdown_error"]["code"], "scene_cleanup_failed",
        "{}",
        result.data
    );
    assert_eq!(result.data["effects"]["dispatch"]["dispatched"], 1);
    let desk = ledger.0.lock().unwrap();
    assert_eq!(desk.cleanup_attempts, 1);
    assert_eq!(desk.journal, [(1, 137)]);
}

#[test]
#[ignore = "100 fresh controlled trials at each of six matrix points"]
fn repeat_ledger_matrix_injections() {
    for _ in 0..100 {
        controlled_matrix_injections_stop_without_replay();
    }
}

#[test]
#[ignore = "100 barrier and journal trials for candidate acceptance"]
fn repeat_ledger_safety_injections() {
    // Each trial creates its own server and journal. Overlap the real
    // post-action waits without shortening any production deadline.
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..25 {
                    controlled_reorder_before_first_payload_never_retargets();
                    receipt_that_appears_during_preparation_stops_the_first_payload();
                    cancel_between_resolution_and_payload_never_writes();
                    no_click_for_old_or_incomplete_baseline_and_never_repeat_after_uncertainty();
                    unresolved_verification_fences_all_writes_even_after_a_catch_finally_or_pending_promise();
                }
            });
        }
    });
}

#[test]
fn timeout_during_inventory_keeps_the_last_proven_missing_target_stage() {
    let (server, ledger) = desk("rescan_timeout");
    let result = run(
        &server,
        "budget",
        &format!("await {REVIEW}.click({{timeout:10000}});"),
    );
    assert_eq!(
        result.data["failure"]["code"], "wait_timeout",
        "{}",
        result.data
    );
    assert_eq!(
        result.data["failure"]["diagnostics"]["stage"], "target",
        "{}",
        result.data
    );
    assert_eq!(
        result.data["failure"]["diagnostics"]["selector"]["attempts"], 2,
        "{}",
        result.data
    );
    assert_eq!(
        result.data["effects"]["dispatch"],
        json!({"not_dispatched":1})
    );
    let state = ledger.0.lock().unwrap();
    assert_eq!(state.probes, 1);
    assert!(state.rescan_timed_out);
    assert!(state.journal.is_empty());
}

#[test]
fn partial_ambiguous_unavailable_and_replaced_are_never_permission() {
    for (mode, code, stage) in [
        ("duplicate", "selector_ambiguous", "within"),
        ("later_duplicate", "selector_ambiguous", "within"),
        ("truncated", "selector_unproven", "within"),
        ("no_proof", "selector_unproven", "within"),
        ("two_children", "selector_ambiguous", "target"),
        ("partial_parent", "selector_unproven", "within"),
        ("paged_gap", "selector_unproven", "within"),
        ("partial_child", "selector_unproven", "target"),
        ("unknown_enabled", "selector_unproven", "target"),
        ("disabled", "wait_timeout", "target"),
        ("replace", "scope_changed", "target"),
        ("no_child", "wait_timeout", "target"),
        ("nonpressable", "element_not_pressable", "target"),
        ("unsupported", "unsupported_capability", "window"),
        ("slow", "wait_timeout", "target"),
        ("slow_admission", "wait_timeout", "target"),
    ] {
        let (server, ledger) = desk(mode);
        let ms = match mode {
            "replace" => 1000,
            "slow" => 20,
            "slow_admission" => 50,
            _ => 0,
        };
        let result = run(
            &server,
            "click",
            &format!("await {REVIEW}.click({{timeout:{ms}}});"),
        );
        assert_eq!(
            result.data["failure"]["code"], code,
            "{mode}: {}",
            result.data
        );
        assert_eq!(
            result.data["failure"]["diagnostics"]["stage"], stage,
            "{mode}: {}",
            result.data
        );
        assert_eq!(
            result.data["effects"]["dispatch"],
            json!({"not_dispatched":1})
        );
        assert!(ledger.0.lock().unwrap().journal.is_empty());
    }
}
#[test]
fn legacy_optional_undefined_is_omitted_but_nested_guards_remain_strict() {
    let (server, ledger) = desk("normal");
    let result = run(
        &server,
        "legacy",
        "return await app.getByRole('group',{name:'Ledger 137',exact:undefined}).waitFor({state:'attached',timeout:undefined});",
    );
    assert!(!result.is_error, "{}", result.data);
    assert!(ledger.0.lock().unwrap().journal.is_empty());
}

#[test]
fn baseline_must_belong_to_the_same_document_before_and_after_sampling() {
    let (server, ledger) = desk("changed_baseline");
    let result = run(
        &server,
        "change",
        &format!("return await {REVIEW}.click({VERIFY});"),
    );
    assert_eq!(
        result.data["failure"]["code"], "scope_changed",
        "{}",
        result.data
    );
    assert_eq!(
        result.data["effects"]["verifications"][0]["status"],
        "unproven"
    );
    assert_eq!(
        result.data["effects"]["dispatch"],
        json!({"not_dispatched":1})
    );
    assert!(ledger.0.lock().unwrap().journal.is_empty());
}

#[test]
fn nested_guard_never_leaks_into_legacy_or_disappears_on_validation() {
    let (server, ledger) = desk("normal");
    for (n,source) in [
        "await app.getByRole('button',{within:{role:'group',name:'Ledger 137',exact:false}}).click()",
        "await app.getByRole('button',{name:' ',within:{role:'group',name:'Ledger 137'}}).click()",
        "await app.getByRole('button',{name:'Reviewed\\0',within:{role:'group',name:'Ledger 137'}}).click()",
        "await app.getByRole('button',{within:{role:'group',name:'x'.repeat(257)}}).click()",
        "await app.getByRole('button',{within:{role:'group',name:'x',within:{}}}).click()",
        "await app.getByRole('button',{inWindow:{title:'Ledger desk',extra:true}}).click()",
        "await app.getByRole('button',{inWindow:{title:''}}).click()",
        "await app.getByRole('button',{within:null}).click()",
        "await app.getByRole('button',{within:undefined}).click()",
        "await app.getByRole('button',{within:{role:'group',name:'Ledger 137',unknown:undefined}}).click()",
        "await app.getByRole('button',{inWindow:undefined}).click()",
        "await app.getByRole('button').click({verify:undefined})",
        "await app.getByRole('button').click({timeout:10001})",
        "await app.getByRole('button').click({timeout:-1})",
        "await app.getByRole('button').click({timeout:1.2})",
        "await app.getByRole('button').click({verify:{role:'status',name:'ok',transition:'exists'}})",
        "await app.getByRole('button').click({verify:{role:'status',name:'ok',transition:'appeared',retries:2}})",
        "await app.getByRole('button').setValue('x',{verify:{}})",
        "await app.click({selector:{role:'button',within:{role:'group',name:'Ledger 137'}}})",
        "await app.click({locator:{role:'button',within:{role:'group',name:'Ledger 137'}}})",
        "await app.setValue({selector:{role:'text_field',inWindow:{title:'Ledger desk'}},value:'x'})",
    ].iter().enumerate() {
        let reply=run(&server,&format!("invalid-{n}"),source);
        assert!(reply.is_error,"{source}: {}",reply.data);
        assert!(matches!(reply.data["error"]["code"].as_str(),Some("invalid_arguments"|"invalid_json")),"{source}: {}",reply.data);
        assert!(reply.data["effects"].is_null(),"{source}: {}",reply.data);
    }
    let desk = ledger.0.lock().unwrap();
    assert!(desk.journal.is_empty() && desk.field.is_none());
    assert_eq!(desk.probes, 0);
}

#[test]
fn detached_requires_a_unique_parent_and_complete_descendant_proof() {
    for (mode, code) in [
        ("missing", "wait_timeout"),
        ("no_child", ""),
        ("partial_child", "selector_unproven"),
        ("duplicate", "selector_ambiguous"),
    ] {
        let (server, ledger) = desk(mode);
        let result = run(
            &server,
            "wait",
            &format!("return await {REVIEW}.waitFor({{state:'detached',timeout:0}});"),
        );
        if code.is_empty() {
            assert_eq!(
                result.data["result"],
                json!({"state":"detached"}),
                "{}",
                result.data
            );
        } else {
            assert_eq!(
                result.data["failure"]["code"], code,
                "{mode}: {}",
                result.data
            );
        }
        assert!(result.data["effects"].is_null());
        assert!(ledger.0.lock().unwrap().journal.is_empty());
    }
}

#[test]
fn scoped_wait_never_substitutes_an_enabled_child_or_certifies_detach_in_a_new_group() {
    for (mode, state) in [("replace", "enabled"), ("replace_parent", "detached")] {
        let (server, ledger) = desk(mode);
        let result = run(
            &server,
            "wait",
            &format!("return await {REVIEW}.waitFor({{state:'{state}',timeout:1000}});"),
        );
        assert_eq!(
            result.data["failure"]["code"], "scope_changed",
            "{mode}: {}",
            result.data
        );
        assert!(ledger.0.lock().unwrap().journal.is_empty());
    }
}

#[test]
fn named_window_never_uses_a_stale_list_of_app_instances() {
    let (server, ledger) = desk("late_member");
    let result = run(
        &server,
        "edit",
        &format!("await {FIELD}.setValue('do not write');"),
    );
    assert_eq!(
        result.data["failure"]["code"], "scope_changed",
        "{}",
        result.data
    );
    assert_eq!(result.data["failure"]["dispatch"], "not_dispatched");
    assert!(ledger.0.lock().unwrap().field.is_none());
}

#[test]
fn exact_title_and_parent_are_shared_by_edit_and_wait() {
    for (mode, code) in [
        ("normal", ""),
        ("duplicate_window", "selector_ambiguous"),
        ("untitled", "selector_unproven"),
        ("read_only", "unsupported_capability"),
    ] {
        let (server, ledger) = desk(mode);
        let result = run(
            &server,
            "edit",
            &format!(
                "const f={FIELD}; await f.setValue('résumé 已复核',{{timeout:0}});return await f.waitFor({{value:'résumé 已复核',timeout:0}})"
            ),
        );
        let desk = ledger.0.lock().unwrap();
        if code.is_empty() {
            assert_eq!(
                result.data["result"]["element"]["value"], "résumé 已复核",
                "{}",
                result.data
            );
            assert_eq!(desk.field, Some((2, 137, "résumé 已复核".into())));
        } else {
            assert_eq!(
                result.data["failure"]["code"], code,
                "{mode}: {}",
                result.data
            );
            assert!(desk.field.is_none());
        }
        assert!(desk.journal.is_empty());
    }
    let (server, _) = desk("partial_value");
    let result = run(
        &server,
        "wait",
        &format!("return await {FIELD}.waitFor({{value:'',timeout:0}})"),
    );
    assert_eq!(
        result.data["failure"]["code"], "selector_unproven",
        "{}",
        result.data
    );
}

#[test]
fn delayed_enabled_waits_only_before_one_input_and_then_samples_receipt() {
    let (server, ledger) = desk("delay");
    let result = run(
        &server,
        "delayed",
        &format!("return await {REVIEW}.click({VERIFY});"),
    );
    assert!(!result.is_error, "{}", result.data);
    let expected = json!({"call":1,"predicate":"appeared","before":"absent","after":"present","status":"satisfied"});
    assert_eq!(result.data["effects"]["verifications"][0], expected);
    assert_eq!(result.data["result"]["verification"], expected);
    assert_eq!(
        result.data["result"]["outcome"]["evidence"]["kind"],
        "unverified"
    );
    let desk = ledger.0.lock().unwrap();
    assert_eq!(desk.probes, 2);
    assert_eq!(desk.samples, 2);
    assert_eq!(desk.journal, [(1, 137)]);
}

#[test]
fn verify_never_succeeds_on_an_unconfirmed_dispatch_without_a_provider_error() {
    for (mode, dispatch, writes) in [
        ("silent_unknown", "unknown", 1),
        ("silent_rejection", "not_dispatched", 0),
    ] {
        let (server, ledger) = desk(mode);
        let result = run(
            &server,
            "incomplete_reply",
            &format!("await {REVIEW}.click({VERIFY}); return 'done';"),
        );
        assert_eq!(
            result.data["failure"]["code"], "verification_unknown",
            "{mode}"
        );
        assert_eq!(result.data["failure"]["dispatch"], dispatch);
        assert_eq!(ledger.0.lock().unwrap().journal.len(), writes);
    }
}

#[test]
fn no_click_for_old_or_incomplete_baseline_and_never_repeat_after_uncertainty() {
    for (mode, code, writes, status) in [
        ("old", "condition_already_true", 0, "already_true"),
        ("late_gap", "condition_unproven", 0, "unproven"),
        ("foreign_before", "condition_unproven", 0, "unproven"),
        ("foreign_after", "verification_unknown", 1, "unknown"),
        ("same_title_replaced", "verification_unknown", 1, "unknown"),
        ("baseline_gap", "condition_unproven", 0, "unproven"),
        ("paged_baseline_gap", "condition_unproven", 0, "unproven"),
        ("lost", "verification_unsatisfied", 1, "unsatisfied"),
        ("partial_receipt", "verification_unknown", 1, "unknown"),
        ("new_document", "verification_unknown", 1, "unknown"),
        ("two_receipts", "verification_unknown", 1, "unknown"),
        ("unknown", "timed_out", 1, "unknown"),
    ] {
        let (server, ledger) = desk(mode);
        let result = run(
            &server,
            "submit",
            &format!("return await {REVIEW}.click({VERIFY});"),
        );
        assert_eq!(
            result.data["failure"]["code"], code,
            "{mode}: {}",
            result.data
        );
        assert_eq!(
            result.data["failure"]["dispatch"],
            if writes == 0 {
                "not_dispatched"
            } else if mode == "unknown" {
                "unknown"
            } else {
                "dispatched"
            }
        );
        assert_eq!(result.data["effects"]["verifications"][0]["status"], status);
        assert_eq!(
            result.data["failure"]["diagnostics"]["stage"], "verify",
            "{mode}: {}",
            result.data
        );
        let desk = ledger.0.lock().unwrap();
        assert_eq!(
            desk.samples,
            if writes == 0 || mode == "unknown" {
                1
            } else {
                2
            }
        );
        assert_eq!(desk.journal.len(), writes);
    }
}

#[test]
fn guarded_scene_capture_respects_the_unresolved_verification_fence() {
    for (mode, status) in [("lost", "unsatisfied"), ("partial_receipt", "unknown")] {
        let (server, ledger) = desk(mode);
        ledger.0.lock().unwrap().occluded_captures = Some(0);
        let result = run(
            &server,
            "verify_then_capture",
            &format!(
                "try {{await {REVIEW}.click({VERIFY})}} catch (_) {{await app.capture()}} return 'done';"
            ),
        );
        assert!(result.is_error && result.image.is_none(), "{}", result.data);
        assert_eq!(result.data["failure"]["code"], "observation_only");
        assert_eq!(
            result.data["failure"]["diagnostics"]["stage"],
            "prepare_focus"
        );
        assert_eq!(result.data["effects"]["verifications"][0]["status"], status);
        let desk = ledger.0.lock().unwrap();
        assert_eq!(desk.occluded_captures, Some(1));
        assert_eq!(desk.journal, [(1, 137)]);
    }
}

#[test]
fn unresolved_verification_fences_all_writes_even_after_a_catch_finally_or_pending_promise() {
    let (server, ledger) = desk("lost");
    let source = format!(
        r#"
        const r={REVIEW}, errors=[];
        const attempt=async fn=>{{try{{await fn()}}catch(e){{errors.push(e.code)}}}};
        const verify=r.click({VERIFY});
        const later=Promise.resolve().then(()=>attempt(()=>r.click()));
        try {{await verify}}catch (e) {{
            await attempt(()=>app.focus());
            await attempt(()=>app.keypress('enter'));
        }} finally {{
            await attempt(()=>{FIELD}.setValue('no'));
            await attempt(()=>app.quit());
        }}
        await later;
        await r.waitFor({{state:'attached',timeout:0}});
        return {{errors, effects:{{verifications:[{{status:'satisfied'}}]}}}};
    "#
    );
    let result = run(&server, "catch", &source);
    assert!(!result.is_error, "{}", result.data);
    assert_eq!(
        result.data["result"]["errors"],
        json!(vec!["observation_only"; 5]),
        "{}",
        result.data
    );
    assert_eq!(
        result.data["effects"]["dispatch"],
        json!({"dispatched":1,"not_dispatched":5})
    );
    assert_eq!(
        result.data["effects"]["verifications"][0]["status"],
        "unsatisfied"
    );
    assert_eq!(result.data["effects"]["verifications"][0]["call"], 1);
    assert_eq!(ledger.0.lock().unwrap().journal, [(1, 137)]);
    assert!(ledger.0.lock().unwrap().field.is_none());
}

#[test]
fn all_mutations_are_fenced_before_native_admission_after_a_lost_receipt() {
    for (index, action) in [
        "app.click({selector:{role:'button'}})",
        "app.click({x:5,y:8})",
        "app.showMenu({target:'w1.e1'})",
        "app.setValue({target:'w1.e1',value:'test'})",
        "app.typeText('Hello')",
        "app.move({x:1,y:1})",
        "app.keypress('enter')",
        "app.focus()",
        "app.quit()",
        "app.getByRole('button').click({timeout:0})",
        "app.scroll({delta_y:1})",
        "app.drag({path:[{x:5,y:8},{x:7,y:9}]})",
        "app.getByRole('button',{within:{role:'group',name:'test'}}).click()",
        "app.invokeMenu({path:['File','Open']})",
        "app.selectOption({target:'w1.e1',option:'one'})",
    ]
    .iter()
    .enumerate()
    {
        let (server, ledger) = desk("lost");
        let result = run(
            &server,
            &format!("action-{index}"),
            &format!("try{{await {REVIEW}.click({VERIFY})}}catch(e){{}} await {action}"),
        );
        assert_eq!(
            result.data["failure"]["code"], "observation_only",
            "{action}: {}",
            result.data
        );
        assert_eq!(result.data["failure"]["dispatch"], "not_dispatched");
        assert_eq!(ledger.0.lock().unwrap().journal, [(1, 137)]);
    }
}

/// Spawn only this test under a private environment. The process sink is a
/// OnceLock. Never alter the test runner's environment or trace other tests.
#[cfg(unix)]
#[test]
fn bridge_trace_joins_real_calls_deduplicates_requests_and_survives_vm_interrupt() {
    const CHILD: &str = "DTW_TRACE_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let (server, ledger) = desk("normal");
        let source = format!(
            r#"
            if(false) await app.typeText('secret-body');
            for(let i=0;i<3;i++) await {REVIEW}.click({{timeout:0}});
            try{{await app.wait({{ms:-1}})}}catch(_){{}}
            await app.wait(1);
            return 'private result';
        "#
        );
        let one = run(&server, "first", &source);
        assert!(!one.is_error, "{}", one.data);
        let replay = run(&server, "first", &source);
        assert_eq!(one.data["execution_id"], replay.data["execution_id"]);
        let next = run(&server, "new", &source);
        assert!(!next.is_error, "{}", next.data);
        assert_ne!(one.data["execution_id"], next.data["execution_id"]);
        assert_eq!(ledger.0.lock().unwrap().journal, vec![(1, 137); 6]);
        let (owner, backend) = coordinator();
        let command = Command::Script {
            source: "await app.windows(); while(true){}".into(),
            timeout_ms: 200,
            max_calls: 5,
        };
        let result = super::super::super::run(&owner, "vm-stop", None, command);
        assert!(result.is_error, "{}", result.data);
        assert_eq!(backend.0.windows.load(Ordering::SeqCst), 1);
        return;
    }
    let root = std::env::temp_dir().join(format!("dtw-trace-{}", uuid::Uuid::new_v4()));
    let directory = std::fs::DirBuilder::new();
    #[cfg(unix)]
    let directory = {
        let mut directory = directory;
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
        directory
    };
    directory.create(&root).unwrap();
    let path = root.join("events.jsonl");
    for enabled in [false, true] {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .arg("bridge_trace_joins_real_calls_deduplicates_requests_and_survives_vm_interrupt")
            .arg("--nocapture")
            .env(CHILD, "1")
            .env("DTW_EXECUTION_TRACE_FILE", &path)
            .env_remove("DTW_EXECUTION_RUN_ID");
        if enabled {
            command.env("DTW_EXECUTION_RUN_ID", "controlled");
        }
        let out = command.output().unwrap();
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "{} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if !enabled {
            assert!(!path.exists());
            continue;
        }
        let raw = std::fs::read_to_string(&path).unwrap();
        for secret in [
            "Ledger",
            "Reviewed",
            "private result",
            "secret-body",
            "org.example",
            "object:",
        ] {
            assert!(
                !raw.contains(secret),
                "unexpected raw trace field: {secret}"
            );
        }
        let rows: Vec<Value> = raw
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        let terminal: Vec<_> = rows.iter().filter(|r| r["phase"] == "complete").collect();
        assert_eq!(terminal.len(), 3, "{raw}");
        assert!(terminal.iter().all(|t| t["trace_complete"] == true));
        assert_eq!(terminal[0]["script_host_calls"], 6, "{raw}"); // 3 clicks, invalid wait, real wait, after
        assert_eq!(terminal[1]["script_host_calls"], 6);
        assert_eq!(terminal[2]["script_host_calls"], 1);
        assert_eq!(terminal[2]["status"], "failed");
        assert_eq!(
            rows.iter()
                .filter(|r| r["phase"] == "dispatch" && r["dispatch"] == "dispatched")
                .count(),
            6
        );
        assert_eq!(
            rows.iter()
                .filter(|r| r["phase"] == "call" && r["status"] == "invalid_arguments")
                .count(),
            2
        );
        assert!(rows
            .iter()
            .all(|r| r["end_us"].as_u64() >= r["start_us"].as_u64()));
        for last in terminal {
            let group: Vec<_> = rows
                .iter()
                .filter(|r| r["execution_id"] == last["execution_id"])
                .collect();
            assert!(group.iter().enumerate().all(|(i, r)| r["seq"] == i + 1));
            assert_eq!(
                last["read_refreshes"],
                group.iter().filter(|r| r["phase"] == "refresh").count()
            );
        }
        std::fs::remove_file(&path).unwrap();
    }
    std::fs::remove_dir(root).unwrap();
}
