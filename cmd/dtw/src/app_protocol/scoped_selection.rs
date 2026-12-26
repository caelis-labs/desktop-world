//! Strict locator admission. All observations, cursors and the final input use
//! the ordinary Core. A query can be run again, a resolved input cannot move.
use super::*;
use selection::{selection_error, Scan, POLL};
use wire::{DiscoveryScope, ElementWaitState, LocatorRequest};

fn failure(code: &str, message: &str) -> WireError {
    WireError {
        code: code.into(),
        message: message.into(),
        details: None,
    }
}

fn changed() -> WireError {
    failure(
        "scope_changed",
        "The bound window, group or target changed. Observe again before new input",
    )
}
fn unproven() -> WireError {
    failure(
        "selector_unproven",
        "Incomplete discovery cannot establish the requested scope or state",
    )
}
fn timeout() -> WireError {
    failure(
        "wait_timeout",
        "The locator condition did not settle within the read budget",
    )
}
fn missing() -> WireError {
    failure("selector_not_found", "No match in the requested scope")
}
fn ambiguous() -> WireError {
    failure(
        "selector_ambiguous",
        "Multiple matches in the requested scope. Inspect the window and named groups",
    )
}

fn unique(scan: &Scan) -> Result<Option<&Value>, WireError> {
    if scan.matches.len() > 1 {
        return Err(ambiguous());
    }
    if !scan.complete {
        return Err(unproven());
    }
    Ok(scan.matches.first())
}

struct WindowProof {
    reference: String,
    target: WindowTarget,
    rows: Vec<Value>,
}
impl WindowProof {
    fn title(&self) -> Option<&str> {
        self.rows
            .iter()
            .find(|w| w["window_ref"] == self.reference)?
            .get("title")?
            .as_str()
            .filter(|s| !s.is_empty())
    }
}

/// A disabled object may become enabled. Only a provider credential, never
/// the row index or view-delta identity, can carry that wait across reads.
#[derive(Default)]
struct Pinned {
    window: Option<String>,
    parent: Option<String>,
    child: Option<String>,
    document: Option<String>,
}
fn retain(slot: &mut Option<String>, row: &Value) -> Result<(), WireError> {
    let credential = row["rebind_identity"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(unproven)?;
    if slot.as_ref().is_some_and(|value| value != credential) {
        return Err(changed());
    }
    *slot = Some(credential.into());
    Ok(())
}

struct Budget {
    deadline: Instant,
    until: Instant,
    single: bool,
}
impl Budget {
    fn check(&self) -> Result<(), WireError> {
        if !self.single && Instant::now() >= self.until {
            Err(timeout())
        } else {
            Ok(())
        }
    }
    fn paging(&self) -> Instant {
        if self.single {
            self.deadline
        } else {
            self.until
        }
    }
}

impl<B: Backend + 'static> Coordinator<B> {
    pub(super) fn scoped_selection(
        &self,
        id: &str,
        request: LocatorRequest,
        deadline: Instant,
    ) -> Work {
        let (selector, ms) = match &request.command {
            Command::PressSelected {
                selector,
                timeout_ms,
            }
            | Command::SetValueSelected {
                selector,
                timeout_ms,
                ..
            }
            | Command::Wait {
                selector,
                timeout_ms,
                ..
            } => (selector, *timeout_ms),
            _ => unreachable!("validated locator"),
        };
        let read_only = matches!(request.command, Command::Wait { .. });
        let budget = Budget {
            deadline,
            until: (Instant::now() + Duration::from_millis(ms)).min(deadline),
            single: ms == 0,
        };
        let mut progress = json!({"kind":if read_only {"element_condition"} else {"element"},
            "stage":"window","scope":"window","attempts":0,"pages":0});
        let mut submitted = Submit {
            request_id: id.into(),
            target: wire::Target {
                app_ref: self.app_ref.clone(),
                window_ref: None,
            },
            command: request.command.clone(),
        };
        // Never derive a new default from a later inventory if the
        // originally selected app instance disappears while waiting.
        let preferred = self.selected_instance();
        let mut pinned = Pinned::default();
        let mut attempts = 0;
        let mut last_waiting = None;
        let result = (|| {
            // Validation builds opt into the bounded action and predicate
            // contract separately from provider-specific ancestry evidence.
            let general = cfg!(any(test, all(target_os = "macos", feature = "next-native")));
            let winforms = cfg!(all(windows, feature = "next-windows-uia"))
                && matches!(request.command, Command::PressSelected { .. })
                && request.within.as_ref().and_then(|p| p.role.as_deref()) == Some("group")
                && request.title.is_none()
                && request.verify.is_none()
                && selector.role.as_deref() == Some("button")
                && selector.name.is_some()
                && selector.exact;
            if !general && !winforms {
                return Err(wire::core_error(&Error::UnsupportedCapability));
            }
            if (request.within.is_some()
                && !self
                    .runtime
                    .supports_observe_scope(ObserveScopeKind::Descendants))
                || ((request.title.is_some() || request.verify.is_some())
                    && !self
                        .runtime
                        .supports_observe_scope(ObserveScopeKind::NamedWindow))
            {
                return Err(wire::core_error(&Error::UnsupportedCapability));
            }
            if self.runtime.instances().is_empty() {
                return Err(unproven());
            }
            loop {
                self.check_execution_wait(id, deadline)
                    .map_err(|e| wire::core_error(&e))?;
                budget.check()?;
                attempts += 1;
                progress["attempts"] = json!(attempts);
                progress["stage"] = json!("window");
                let attempt = (|| {
                    let window = self.locator_window(
                        id,
                        request.title.as_deref(),
                        pinned.window.as_deref(),
                        preferred.as_ref(),
                        deadline,
                    )?;
                    pinned.window = Some(window.reference.clone());
                    submitted.target.window_ref = pinned.window.clone();
                    // A window can reuse both its handle and the same buttons
                    // for another document. Pin its registered title through
                    // the baseline, last native admission and verification.
                    if request.verify.is_some() {
                        let title = window.title().ok_or_else(unproven)?;
                        if pinned
                            .document
                            .as_deref()
                            .is_some_and(|saved| saved != title)
                        {
                            return Err(changed());
                        }
                        pinned.document = Some(title.to_owned());
                    }
                    let mut scope = (request.title.is_some() || request.verify.is_some())
                        .then_some(DiscoveryScope::NamedWindow);
                    if let Some(parent) = &request.within {
                        progress["stage"] = json!("within");
                        budget.check()?;
                        let scan = self.scan_selection(
                            &submitted,
                            parent,
                            scope,
                            &mut progress,
                            deadline,
                            Some(budget.paging()),
                        )?;
                        let Some(row) = unique(&scan)? else {
                            return Err(if pinned.parent.is_some() {
                                changed()
                            } else {
                                missing()
                            });
                        };
                        retain(&mut pinned.parent, row)?;
                        scope = Some(DiscoveryScope::Descendants {
                            observation_ref: scan.final_page["observation_ref"]
                                .as_str()
                                .unwrap()
                                .into(),
                            element_ref: row["element_ref"].as_str().unwrap().into(),
                        });
                    }
                    progress["stage"] = json!("target");
                    budget.check()?;
                    let scan = self.scan_selection(
                        &submitted,
                        selector,
                        scope,
                        &mut progress,
                        deadline,
                        Some(budget.paging()),
                    )?;
                    let row = unique(&scan)?;
                    let action = match &request.command {
                        Command::Wait { state, value, .. } => {
                            // A disabled control may become enabled in place.
                            // A replacement cannot satisfy the original wait.
                            if let Some(element) = row {
                                if pinned.child.is_some()
                                    || *state != ElementWaitState::Present
                                    || value.is_some()
                                {
                                    retain(&mut pinned.child, element)?;
                                }
                            } else if pinned.child.is_some() && *state != ElementWaitState::Absent {
                                return Err(changed());
                            }
                            let result = wait_result(*state, value.as_deref(), row)?;
                            budget.check()?;
                            self.locator_window(
                                id,
                                request.title.as_deref(),
                                Some(&window.reference),
                                Some(&window.target.app),
                                deadline,
                            )?;
                            return Ok(scene::data(result));
                        }
                        _ => {
                            let Some(row) = row else {
                                return Err(if pinned.child.is_some() {
                                    changed()
                                } else {
                                    missing()
                                });
                            };
                            if pinned.child.is_some() || row["enabled"] == false {
                                retain(&mut pinned.child, row)?;
                            }
                            match row["enabled"].as_bool() {
                                Some(true) => {}
                                Some(false) => {
                                    return Err(failure(
                                        "selector_not_ready",
                                        "The unique element is disabled",
                                    ))
                                }
                                None => {
                                    progress["proof_gap"] = json!("enabled_unreadable");
                                    return Err(unproven());
                                }
                            }
                            input(&submitted.command, &scan.final_page, row)?
                        }
                    };
                    budget.check()?;
                    // Once the target is actionable, a subsequent failure is
                    // about this attempt, not a previous absent target.
                    last_waiting = None;
                    let provider = self.runtime.provider_stamp();
                    if let Some(predicate) = &request.verify {
                        progress["stage"] = json!("verify");
                        self.verify_absent(
                            id,
                            &window.target,
                            predicate,
                            deadline,
                            budget.paging(),
                        )?;
                        budget.check()?;
                    }
                    progress["stage"] = json!("window");
                    let proof = self.locator_window(
                        id,
                        request.title.as_deref(),
                        Some(&window.reference),
                        Some(&window.target.app),
                        deadline,
                    )?;
                    if proof.target != window.target
                        || self.runtime.provider_stamp() != provider
                        || (request.verify.is_some() && proof.title() != window.title())
                    {
                        if request.verify.is_some() {
                            self.record_verification(
                                id,
                                "unknown",
                                "not_sampled",
                                "unproven",
                                false,
                            );
                        }
                        return Err(changed());
                    }
                    let before = self.scene_baseline_from_rows(&window.target.app, &proof.rows);
                    progress["stage"] = json!("target");
                    let (observation, _) = self
                        .bound_element(
                            scan.final_page["observation_ref"].as_str().unwrap(),
                            row.unwrap()["element_ref"].as_str().unwrap(),
                        )
                        .map_err(|e| wire::core_error(&e))?;
                    self.runtime
                        .bind_locator(
                            &window.target,
                            observation,
                            (!budget.single).then_some(budget.until),
                            request.verify.as_ref().map(|test| AbsentReceipt {
                                role: test.role.clone(),
                                name: test.name.clone(),
                            }),
                        )
                        .map_err(|e| wire::core_error(&e))?;
                    self.check_execution_wait(id, deadline)
                        .map_err(|e| wire::core_error(&e))?;
                    budget.check()?;
                    progress["status"] = json!("resolved");
                    self.record_resolution(id, progress.clone());
                    let method = if matches!(action, Command::Press { .. }) {
                        "press"
                    } else {
                        "setValue"
                    };
                    // A Work, even one with an error or an unknown dispatch,
                    // exits the probe loop permanently. Only read errors above
                    // this boundary can be considered for another probe.
                    let mut work = self.scene_execute_input(
                        &Submit {
                            command: action,
                            ..submitted.clone()
                        },
                        deadline,
                        Some(before),
                    );
                    self.finish_scene_input(
                        &work,
                        method,
                        Some(window.reference.clone()),
                        false,
                        false,
                    );
                    if let Some(predicate) = &request.verify {
                        self.verify_after(
                            id,
                            &window.target,
                            predicate,
                            deadline,
                            &mut work,
                            || {
                                if self.runtime.provider_stamp() != provider {
                                    return false;
                                }
                                let current = self.locator_window(
                                    id,
                                    request.title.as_deref(),
                                    Some(&window.reference),
                                    Some(&window.target.app),
                                    deadline,
                                );
                                current.is_ok_and(|live| {
                                    live.target == window.target && live.title() == proof.title()
                                }) && self.runtime.provider_stamp() == provider
                            },
                        );
                    }
                    Ok(work)
                })();
                match attempt {
                    Ok(work) => return Ok(work),
                    Err(e)
                        if matches!(
                            e.code.as_str(),
                            "selector_not_found" | "selector_not_ready"
                        ) =>
                    {
                        if ms == 0 || Instant::now() + POLL >= budget.until {
                            last_waiting = None;
                            return Err(if read_only || request.timeout.is_some() {
                                timeout()
                            } else {
                                e
                            });
                        }
                        // A new attempt can run out of time while re-reading
                        // the window or ancestor. Keep the last *complete*
                        // result together with the diagnostics that proved it.
                        let outcome = if read_only || request.timeout.is_some() {
                            timeout()
                        } else {
                            e
                        };
                        last_waiting = Some((outcome, progress.clone()));
                        progress["status"] = json!("waiting");
                        self.record_resolution(id, progress.clone());
                        crate::runtime::probe_delay(POLL);
                    }
                    Err(e) => return Err(e),
                }
            }
        })();
        match result {
            Ok(work) => {
                if read_only {
                    progress["status"] = json!("resolved");
                    self.record_resolution(id, progress);
                }
                work
            }
            Err(mut error) => {
                if error.code == "wait_timeout" {
                    if let Some((prior, mut evidence)) = last_waiting {
                        evidence["attempts"] = progress["attempts"].take();
                        evidence["pages"] = progress["pages"].take();
                        progress = evidence;
                        error = prior;
                    }
                }
                progress["status"] = json!(match error.code.as_str() {
                    "selector_ambiguous" => "ambiguous",
                    "selector_not_found" => "not_found",
                    "wait_timeout" => "timeout",
                    "selector_not_ready" => "not_ready",
                    "unsupported_capability" | "element_not_pressable" => "unsupported",
                    "selector_unproven" | "condition_unproven" => "unproven",
                    "cancelled" | "timed_out" => "interrupted",
                    _ => "read_failed",
                });
                self.record_resolution(id, progress.clone());
                error.details = Some(progress);
                selection_error(&submitted, error)
            }
        }
    }

    fn confirm_members(&self, id: &str, deadline: Instant) -> Result<(), WireError> {
        self.check_execution_wait(id, deadline)
            .map_err(|e| wire::core_error(&e))?;
        // The inventory is complete only for the instances known at exec
        // admission. Recheck the catalog after the read, outside all locks.
        // Never reconcile or switch instances inside a locator operation.
        let read = self
            .session
            .lock()
            .unwrap()
            .as_ref()
            .map(|s| s.read_instances.clone())
            .ok_or_else(unproven)?;
        let expected = self.runtime.instances();
        let found = crate::runtime::provider_read("resolveMembers", || {
            read(deadline.saturating_duration_since(Instant::now()))
        });
        self.check_execution_wait(id, deadline)
            .map_err(|e| wire::core_error(&e))?;
        let found = found.map_err(|_| unproven())?;
        if found.is_empty() {
            return Err(changed());
        }
        crate::runtime::validate_app_instances(&found).map_err(|_| unproven())?;
        if found.iter().any(|a| !expected.contains(a))
            || expected.iter().any(|a| !found.contains(a))
        {
            return Err(changed());
        }
        Ok(())
    }

    fn locator_window(
        &self,
        id: &str,
        title: Option<&str>,
        pinned: Option<&str>,
        preferred: Option<&AppInstance>,
        deadline: Instant,
    ) -> Result<WindowProof, WireError> {
        let work = self.scene_atomic(id, "windows", json!({}), deadline);
        if let Some(error) = work.completed.error {
            return Err(error);
        }
        let inventory = work.completed.value.unwrap();
        let rows = scene::ordered(inventory["windows"].as_array().cloned().unwrap_or_default());
        let reference = if let Some(title) = title {
            self.confirm_members(id, deadline)?;
            if inventory["coverage"]["complete_within_scope"] != true
                || rows
                    .iter()
                    .any(|row| row["title"].as_str().is_none_or(str::is_empty))
            {
                return Err(unproven());
            }
            let mut candidates = rows.iter().filter(|row| row["title"] == title);
            let first = candidates.next();
            if candidates.next().is_some() {
                return Err(if pinned.is_some() {
                    changed()
                } else {
                    ambiguous()
                });
            }
            first
                .filter(|row| row["visible"] == true && row["scene"]["semantic_candidate"] != false)
                .and_then(|row| row["window_ref"].as_str())
                .map(str::to_owned)
        } else {
            let selected = self.scene_receiver(&rows, preferred, false);
            if selected.is_none()
                && preferred.is_some()
                && rows.iter().any(|row| row["visible"] == true)
            {
                return Err(changed());
            }
            selected
        };
        if pinned.is_some() && reference.as_deref() != pinned {
            return Err(changed());
        }
        let reference = reference.ok_or_else(missing)?;
        let state = self.state.lock().unwrap();
        let target = state.windows.get(&reference).cloned().ok_or_else(changed)?;
        if rows.iter().any(|row| {
            row["scene"]["keyboard_modal"] == true
                && row["window_ref"] != reference
                && row["window_ref"]
                    .as_str()
                    .and_then(|w| state.windows.get(w))
                    .is_some_and(|w| w.app == target.app)
        }) {
            return Err(changed());
        }
        Ok(WindowProof {
            reference,
            target,
            rows,
        })
    }
}

fn input(command: &Command, page: &Value, row: &Value) -> Result<Command, WireError> {
    let observation_ref = page["observation_ref"].as_str().unwrap().to_owned();
    let element_ref = row["element_ref"].as_str().unwrap().to_owned();
    match command {
        Command::PressSelected { .. }
            if row["can_press"] == true
                && row["actions"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == "press")) =>
        {
            Ok(Command::Press {
                observation_ref,
                element_ref,
            })
        }
        Command::PressSelected { .. } => Err(wire::core_error(&Error::ElementNotPressable)),
        Command::SetValueSelected { value, .. }
            if row["actions"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == "setValue")) =>
        {
            Ok(Command::SetValue {
                observation_ref,
                element_ref,
                value: value.clone(),
            })
        }
        _ => Err(wire::core_error(&Error::UnsupportedCapability)),
    }
}

fn wait_result(
    state: ElementWaitState,
    value: Option<&str>,
    row: Option<&Value>,
) -> Result<Value, WireError> {
    if state == ElementWaitState::Absent {
        return if row.is_none() {
            Ok(json!({"state":"detached"}))
        } else {
            Err(failure(
                "selector_not_ready",
                "The element is still present",
            ))
        };
    }
    let row = row.ok_or_else(missing)?;
    if matches!(
        state,
        ElementWaitState::Enabled | ElementWaitState::Disabled
    ) && row["enabled"].as_bool().ok_or_else(unproven)? != (state == ElementWaitState::Enabled)
    {
        return Err(failure(
            "selector_not_ready",
            "The requested enabled state was not observed",
        ));
    }
    if let Some(value) = value {
        if row["value_truncated"] == true || !row["value"].is_string() {
            return Err(unproven());
        }
        if row["value"] != value {
            return Err(failure(
                "selector_not_ready",
                "The requested value was not observed",
            ));
        }
    }
    Ok(
        json!({"state":if state==ElementWaitState::Present {"attached"} else {state.as_str()},
        "element":scene::public_element(row,None)}),
    )
}
