//! Convenience resolution uses the existing observation owner and action path.
//! A complete fresh traversal proves uniqueness; it is not a UI snapshot lock.
use super::*;
use wire::{ElementSelector, ElementWaitState, SelectorScope};

pub(super) const POLL: Duration = Duration::from_millis(50);

pub(super) struct Scan {
    pub matches: Vec<Value>,
    pub complete: bool,
    pub final_page: Value,
}

impl<B: Backend + 'static> Coordinator<B> {
    /// A bounded optional diagnostic after ambiguity is already conclusive.
    /// A missing hint never changes candidate selection or permits input.
    fn group_hints(
        &self,
        submitted: &Submit,
        page: &Value,
        rows: &[Value],
        deadline: Instant,
    ) -> Option<[String; 2]> {
        let [a, b] = rows else { return None };
        if !cfg!(any(test, feature = "next-native"))
            || a["role"] != "button"
            || b["role"] != "button"
            || a["name"] != b["name"]
            || a["name"].as_str().is_none_or(str::is_empty)
            || a["name_incomplete"] == true
            || b["name_incomplete"] == true
        {
            return None;
        }
        let observation = page["observation_ref"].as_str()?;
        let (reference, first) = self
            .bound_element(observation, a["element_ref"].as_str()?)
            .ok()?;
        let (_, second) = self
            .bound_element(observation, b["element_ref"].as_str()?)
            .ok()?;
        let target = self
            .state
            .lock()
            .unwrap()
            .windows
            .get(submitted.target.window_ref.as_ref()?)?
            .clone();
        let names = self
            .runtime
            .group_hints(&target, reference, [first, second], deadline)
            .ok()??;
        if names[0] == names[1]
            || names.iter().any(|s| {
                s.trim().is_empty() || s.chars().count() > 80 || s.chars().any(char::is_control)
            })
        {
            return None;
        }
        Some(names)
    }

    /// Walk one retained provider traversal. A cursor from a later page still
    /// identifies the same Core observation, including its earlier elements.
    pub(super) fn scan_selection(
        &self,
        submitted: &Submit,
        selector: &ElementSelector,
        scope: Option<wire::DiscoveryScope>,
        progress: &mut Value,
        deadline: Instant,
        until: Option<Instant>,
    ) -> Result<Scan, WireError> {
        let folded_name = selector
            .name
            .as_deref()
            .filter(|_| !selector.exact)
            .map(str::to_lowercase);
        let mut matches = Vec::<Value>::new();
        let mut incomplete_name = false;
        let mut partial_traversal = false;
        progress
            .as_object_mut()
            .expect("selector progress")
            .remove("proof_gap");
        let query = ObserveQuery {
            role: selector.role.clone(),
            text: selector.text.clone(),
            // A name constraint is applied after discovery, so each page
            // may include several role matches that are not candidates.
            limit: if selector.name.is_some() {
                ObserveQuery::default().limit
            } else {
                2
            },
        };
        let mut command = if let Some(scope) = scope {
            Command::ObserveScoped { query, scope }
        } else {
            match selector.scope {
                SelectorScope::Window => Command::ObserveQuery(query),
                SelectorScope::Menu => Command::ObserveScoped {
                    query,
                    scope: wire::DiscoveryScope::Menu,
                },
            }
        };
        let mut pages = progress["pages"].as_u64().unwrap_or(0);
        let first = pages;
        let final_page = loop {
            if pages > first
                && until.is_some_and(|end| Instant::now() >= end || pages - first >= 128)
            {
                progress["status"] = json!("unproven");
                return Err(resolution_error(
                    "selector_unproven",
                    "The discovery budget ended before uniqueness was proven",
                    progress,
                ));
            }
            if let Err(error) = self.selection_live(deadline) {
                progress["status"] = json!("interrupted");
                progress["error"] = core_error(&error);
                self.record_resolution(&submitted.request_id, progress.clone());
                return Err(wire::core_error(&error));
            }
            // Keep the original execution deadline. The wait window stops
            // new probes; it must not turn a healthy final read into a
            // millisecond transport timeout and retire its provider.
            let mut read = self.execute_atomic(
                &Submit {
                    command,
                    ..submitted.clone()
                },
                deadline,
            );
            pages += 1;
            progress["pages"] = json!(pages);
            if let Some(error) = read.completed.error {
                progress["status"] = json!("read_failed");
                progress["error"] = error_json(&error);
                self.record_resolution(&submitted.request_id, progress.clone());
                return Err(error);
            }
            let page = read.completed.value.take().expect("observation result");
            // The next cursor and eventual action must resolve through the
            // same public/Core binding maps as an explicit observe call.
            apply_publication(&mut self.state.lock().unwrap(), read.publication);
            for row in page["elements"].as_array().expect("observation elements") {
                if progress.get("stage").is_some()
                    && selector.role.as_deref() != row["role"].as_str()
                {
                    continue;
                }
                if let Some(name) = selector.name.as_deref() {
                    if row["name_incomplete"] == true {
                        incomplete_name = true;
                        continue;
                    }
                    if !row["name"]
                        .as_str()
                        .is_some_and(|actual| match &folded_name {
                            Some(needle) => actual.to_lowercase().contains(needle),
                            None => actual == name,
                        })
                    {
                        continue;
                    }
                }
                matches.push(row.clone());
                if matches.len() == 2 {
                    break;
                }
            }
            if incomplete_name {
                progress["proof_gap"] = json!("name_incomplete");
            }
            progress["matches"] = json!(matches.len());
            partial_traversal |= crate::runtime::traversal_gap(
                page["coverage"]["reason"].as_str(),
                page["next"].is_string(),
            );
            progress["coverage"] = page["coverage"].clone();
            let scoped = progress.get("stage").is_some();
            progress["candidates"] = json!(matches
                .iter()
                .map(|row| candidate(row, scoped))
                .collect::<Vec<_>>());
            if matches.len() == 2
                && selector.scope == SelectorScope::Window
                && progress.get("stage").is_none()
            {
                if let Some([first, second]) =
                    self.group_hints(submitted, &page, &matches, deadline)
                {
                    progress["candidates"][0]["context"] = json!(first);
                    progress["candidates"][1]["context"] = json!(second);
                }
            }
            bound_candidates(&mut progress["candidates"]);
            progress["status"] = json!("reading");
            self.record_resolution(&submitted.request_id, progress.clone());
            if matches.len() >= 2 {
                break page;
            }
            // Ownership gaps are sticky within this retained traversal.
            // Stop paging it; a fresh query may still recover within the
            // existing polling window. Ordinary page limits keep paging.
            if page["coverage"]["reason"] == "ownership_unproven" {
                break page;
            }
            if let Some(cursor) = page["next"].as_str() {
                command = Command::ContinueObservation {
                    cursor: cursor.into(),
                };
            } else {
                break page;
            }
        };
        let complete =
            final_page["coverage"]["complete"] == true && !incomplete_name && !partial_traversal;
        Ok(Scan {
            matches,
            complete,
            final_page,
        })
    }

    // Count the entire per-instance inventory, including non-receiver rows.
    // Another application in this session does not invalidate the binding.
    pub(super) fn sole_selector_window(&self, rows: &[Value], reference: &str) -> bool {
        let state = self.state.lock().unwrap();
        let Some(expected) = state.windows.get(reference) else {
            return false;
        };
        let mut members = rows
            .iter()
            .filter_map(|row| state.windows.get(row["window_ref"].as_str()?))
            .filter(|target| target.app == expected.app);
        members.next() == Some(expected) && members.next().is_none()
    }

    pub(super) fn select_element(
        &self,
        submitted: &Submit,
        selector: &ElementSelector,
        timeout_ms: u64,
        deadline: Instant,
    ) -> Work {
        let wait_until = (Instant::now() + Duration::from_millis(timeout_ms)).min(deadline);
        self.select_element_until(submitted, selector, timeout_ms, deadline, wait_until)
    }

    // Keep the polling window separate from the enclosing execution deadline:
    // a completed native read can legitimately outlive the polling window.
    pub(super) fn select_element_until(
        &self,
        submitted: &Submit,
        selector: &ElementSelector,
        timeout_ms: u64,
        deadline: Instant,
        wait_until: Instant,
    ) -> Work {
        self.select_element_in_scene_until(
            submitted, selector, timeout_ms, deadline, wait_until, None,
        )
    }

    pub(super) fn select_scene_element(
        &self,
        submitted: &Submit,
        selector: &ElementSelector,
        timeout_ms: u64,
        deadline: Instant,
    ) -> Work {
        let instance = {
            let state = self.state.lock().unwrap();
            submitted
                .target
                .window_ref
                .as_ref()
                .and_then(|reference| state.windows.get(reference))
                .map(|target| target.app.clone())
        };
        let Some(instance) = instance else {
            return selection_error(submitted, wire::core_error(&Error::TargetChanged));
        };
        let wait_until = (Instant::now() + Duration::from_millis(timeout_ms)).min(deadline);
        self.select_element_in_scene_until(
            submitted,
            selector,
            timeout_ms,
            deadline,
            wait_until,
            Some(instance),
        )
    }

    fn select_element_in_scene_until(
        &self,
        submitted: &Submit,
        selector: &ElementSelector,
        timeout_ms: u64,
        deadline: Instant,
        wait_until: Instant,
        instance: Option<AppInstance>,
    ) -> Work {
        let (condition, expected_value) = match &submitted.command {
            Command::Wait { state, value, .. } => (Some(*state), value.as_deref()),
            _ => (None, None),
        };
        let read_only = matches!(
            submitted.command,
            Command::Find { .. } | Command::Wait { .. }
        );
        let pin_single = !read_only && self.runtime.single_window_selector_writes();
        let absent = condition == Some(ElementWaitState::Absent);
        let mut progress = json!({"kind":"element","attempts":0,"pages":0,"matches":0,"status":"reading",
                "scope":match selector.scope { SelectorScope::Window => "window", SelectorScope::Menu => "menu" }});
        if let Some(condition) = condition {
            progress["kind"] = json!("element_condition");
            progress["state"] = json!(condition.as_str());
        }
        self.record_resolution(&submitted.request_id, progress.clone());
        let mut attempts = 0_u32;
        let mut followed_surface_transition = false;
        let receiver_instance = instance
            .as_ref()
            .filter(|_| selector.scope == SelectorScope::Window);
        loop {
            // The public app selector follows its current top surface while it
            // is only reading. A popup may arrive after the preceding input.
            // Atomic window selectors and app menus keep their explicit target.
            let mut routed = submitted.clone();
            if let Some(instance) = receiver_instance {
                let inventory =
                    self.scene_atomic(&submitted.request_id, "windows", json!({}), deadline);
                if let Some(error) = inventory.completed.error {
                    return selection_error(submitted, error);
                }
                let rows = super::scene::ordered(
                    inventory.completed.value.unwrap()["windows"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default(),
                );
                let Some(window) = self.scene_receiver(&rows, Some(instance), false) else {
                    return selection_error(submitted, wire::core_error(&Error::TargetChanged));
                };
                if pin_single
                    && (submitted.target.window_ref.as_ref() != Some(&window)
                        || !self.sole_selector_window(&rows, &window))
                {
                    return selection_error(submitted, wire::core_error(&Error::TargetChanged));
                }
                routed.target.window_ref = Some(window);
                self.state.lock().unwrap().scene.active = routed.target.window_ref.clone();
            }
            let submitted = &routed;
            attempts += 1;
            progress["attempts"] = json!(attempts);
            let Scan {
                matches,
                complete,
                final_page,
            } = match self.scan_selection(submitted, selector, None, &mut progress, deadline, None)
            {
                Ok(result) => result,
                Err(error) => return selection_error(submitted, error),
            };
            let unique = matches.first().filter(|_| complete && matches.len() == 1);
            let disabled = !read_only && unique.is_some_and(|row| row["enabled"] == false);
            let mut condition_unproven = !complete && !(absent && !matches.is_empty());
            let condition_met = if absent {
                complete && matches.is_empty()
            } else if let Some(row) = unique {
                let enabled = match condition {
                    Some(ElementWaitState::Enabled) => row["enabled"].as_bool(),
                    Some(ElementWaitState::Disabled) => {
                        row["enabled"].as_bool().map(|value| !value)
                    }
                    _ => Some(!disabled),
                };
                let value_matches = if let Some(expected) = expected_value {
                    row["value"]
                        .as_str()
                        .filter(|_| row["value_truncated"] != true)
                        .map(|value| value == expected)
                } else {
                    Some(true)
                };
                condition_unproven = enabled != Some(false)
                    && value_matches != Some(false)
                    && (enabled.is_none() || value_matches.is_none());
                if condition_unproven {
                    progress["proof_gap"] = json!(if enabled.is_none() {
                        "enabled_unreadable"
                    } else {
                        "value_incomplete"
                    });
                }
                enabled == Some(true) && value_matches == Some(true)
            } else {
                false
            };
            let mut before = None;
            if let Some(instance) = receiver_instance {
                // A slow traversal can finish after both the selector polling
                // window and a newly opened dialog's arrival. Before choosing
                // any action (including absence), re-read the app's receiver.
                // Follow one proven same-instance surface transition through
                // reads only; never retry an action or extend its deadline.
                let inventory =
                    self.scene_atomic(&submitted.request_id, "windows", json!({}), deadline);
                if let Some(error) = inventory.completed.error {
                    return selection_error(submitted, error);
                }
                let rows = super::scene::ordered(
                    inventory.completed.value.unwrap()["windows"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default(),
                );
                let current = self.scene_receiver(&rows, Some(instance), false);
                // A provider with read-only siblings must not promote a read
                // to a write by waiting for one member of the pair to vanish.
                if pin_single
                    && !current
                        .as_deref()
                        .is_some_and(|w| self.sole_selector_window(&rows, w))
                {
                    return selection_error(submitted, wire::core_error(&Error::TargetChanged));
                }
                if current != submitted.target.window_ref {
                    if pin_single || current.is_none() || followed_surface_transition {
                        return selection_error(submitted, wire::core_error(&Error::TargetChanged));
                    }
                    followed_surface_transition = true;
                    continue;
                }
                if !read_only && complete && condition_met {
                    before = Some(self.scene_baseline_from_rows(instance, &rows));
                }
            }
            if matches.len() >= 2 && !absent {
                progress["status"] = json!("ambiguous");
                self.record_resolution(&submitted.request_id, progress.clone());
                let scope = match selector.scope {
                    SelectorScope::Window => "window",
                    SelectorScope::Menu => "menu",
                };
                return selection_error(
                    submitted,
                    selection_resolution_error(
                        &submitted.command,
                        "selector_ambiguous",
                        &format!("The selector matches multiple elements. Inspect the returned view for element IDs and surrounding context, or refresh it with app.look({{full:true, scope:'{scope}'}}) while the app is running"),
                        &progress,
                    ),
                );
            }
            if condition_met {
                let unsupported = match &submitted.command {
                    Command::PressSelected { .. } if matches[0]["can_press"] != true => {
                        Some(Error::ElementNotPressable)
                    }
                    Command::SetValueSelected { .. }
                        if !matches[0]["actions"].as_array().is_some_and(|actions| {
                            actions.iter().any(|action| action == "setValue")
                        }) =>
                    {
                        Some(Error::UnsupportedCapability)
                    }
                    _ => None,
                };
                if let Some(error) = unsupported {
                    progress["status"] = json!("unsupported");
                    self.record_resolution(&submitted.request_id, progress.clone());
                    let error = wire::core_error(&error);
                    return selection_error(
                        submitted,
                        selection_resolution_error(
                            &submitted.command,
                            &error.code,
                            &error.message,
                            &progress,
                        ),
                    );
                }
                progress["status"] = json!("resolved");
                self.record_resolution(&submitted.request_id, progress);
                if absent {
                    return Work {
                        completed: Completed {
                            value: Some(
                                json!({"window_ref":submitted.target.window_ref,"state":"absent"}),
                            ),
                            image: None,
                            receipt: None,
                            error: None,
                            payload_bytes: 0,
                            payload_expired: false,
                        },
                        publication: Publication::None,
                        state_update: None,
                    };
                }
                let observation_ref = final_page["observation_ref"]
                    .as_str()
                    .expect("observation ref")
                    .to_owned();
                let element_ref = matches[0]["element_ref"]
                    .as_str()
                    .expect("element ref")
                    .to_owned();
                let command = match &submitted.command {
                    Command::Find { .. } | Command::Wait { .. } => {
                        let mut value = json!({"window_ref":submitted.target.window_ref,
                            "observation_ref":observation_ref,"element_ref":element_ref,
                            "element":{"role":matches[0]["role"],"name":matches[0]["name"],
                                "value":matches[0]["value"],"label":matches[0]["label"],
                                "enabled":matches[0]["enabled"],"actions":matches[0]["actions"],
                                "can_press":matches[0]["can_press"]}});
                        for flag in ["name_incomplete", "value_truncated", "focused"] {
                            if matches[0][flag] == true {
                                value["element"][flag] = json!(true);
                            }
                        }
                        if let Some(condition) = condition {
                            value["state"] = json!(condition.as_str());
                        }
                        return Work {
                            completed: Completed {
                                value: Some(value),
                                image: None,
                                receipt: None,
                                error: None,
                                payload_bytes: 0,
                                payload_expired: false,
                            },
                            publication: Publication::None,
                            state_update: None,
                        };
                    }
                    Command::PressSelected { .. } => Command::Press {
                        observation_ref,
                        element_ref,
                    },
                    Command::SetValueSelected { value, .. } => Command::SetValue {
                        observation_ref,
                        element_ref,
                        value: value.clone(),
                    },
                    _ => unreachable!("selection command"),
                };
                // Exactly one original action path, including rejection and
                // unknown outcomes. Never return to discovery after dispatch.
                let action = Submit {
                    command,
                    ..submitted.clone()
                };
                return if instance.is_some() {
                    self.scene_execute_input(&action, deadline, before)
                } else {
                    self.execute_atomic(&action, deadline)
                };
            }
            // Incomplete semantics and menu scope never grant foreground focus.
            // Readiness may settle through reads; the native action still owns
            // exact destination admission and any clean foreground_required error.
            if timeout_ms != 0 && Instant::now() < wait_until {
                progress["status"] = json!("waiting");
                self.record_resolution(&submitted.request_id, progress.clone());
                crate::runtime::probe_delay(
                    POLL.min(wait_until.saturating_duration_since(Instant::now())),
                );
            }
            if timeout_ms == 0 || Instant::now() >= wait_until {
                if let Err(error) = self.selection_live(deadline) {
                    progress["status"] = json!("interrupted");
                    progress["error"] = core_error(&error);
                    self.record_resolution(&submitted.request_id, progress.clone());
                    return selection_error(submitted, wire::core_error(&error));
                }
                if let Some(condition) = condition {
                    if condition_unproven
                        && (instance.is_some()
                            || expected_value.is_some()
                            || selector.name.is_some())
                    {
                        progress["status"] = json!("unproven");
                        self.record_resolution(&submitted.request_id, progress.clone());
                        return selection_error(
                            submitted,
                            resolution_error(
                                "selector_unproven",
                                "Discovery could not prove the requested element state",
                                &progress,
                            ),
                        );
                    }
                    progress["status"] = json!("timeout");
                    self.record_resolution(&submitted.request_id, progress.clone());
                    return selection_error(submitted, resolution_error(
                        "wait_timeout",
                        &format!("The selector condition '{}' was not observed before the wait ended; only reads were performed. Inspect the original action receipt and current UI instead of repeating input", condition.as_str()),
                        &progress,
                    ));
                }
                let (code, status, message) = if disabled {
                    (
                        "selector_not_ready",
                        "not_ready",
                        "The unique element remained disabled",
                    )
                } else if complete
                    && selector.scope == SelectorScope::Window
                    && selector.role.as_deref() == Some("menu_item")
                {
                    ("selector_not_found", "not_found", "No menu item matched in window scope; for the application's menu use selector:{scope:'menu',role:'menu_item',text:...}")
                } else if complete {
                    (
                        "selector_not_found",
                        "not_found",
                        "No element matched the selector",
                    )
                } else {
                    (
                        "selector_unproven",
                        "unproven",
                        "Discovery remained incomplete; uniqueness is unproven. Inspect the returned view for element IDs and surrounding context, or refresh it with app.look() while the app is running",
                    )
                };
                progress["status"] = json!(status);
                self.record_resolution(&submitted.request_id, progress.clone());
                return selection_error(
                    submitted,
                    selection_resolution_error(&submitted.command, code, message, &progress),
                );
            }
        }
    }

    fn selection_live(&self, deadline: Instant) -> Result<(), Error> {
        if let Some(error) = &self.state.lock().unwrap().terminal {
            return Err(error.clone());
        }
        if Instant::now() >= deadline {
            return Err(Error::TimedOut);
        }
        Ok(())
    }
}

fn candidate(row: &Value, scoped: bool) -> Value {
    // Native labels can concatenate a title, a live form value and a
    // description. Filter at collection, before both JS error.details and
    // the public formatter. Preserve non-editable legacy labels only.
    let mut hint = json!({"role":row["role"],"name":row["name"],"enabled":row["enabled"],"actions":row["actions"]});
    if !scoped
        && row["value"].is_null()
        && !matches!(
            row["role"].as_str(),
            Some("text_field" | "text_area" | "combo_box" | "password" | "secure_text_field")
        )
        && !row["actions"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == "setValue"))
    {
        hint["label"] = row["label"].clone();
    }
    for field in ["role", "name", "label"] {
        if let Some(input) = hint[field].as_str() {
            let max = if scoped { 80 } else { 120 };
            let preview: String = input.chars().take(max).collect();
            if input.len() > preview.len() {
                hint["text_truncated"] = json!(true);
                hint[field] = json!(preview);
            }
        }
    }
    hint
}

fn bound_candidates(hints: &mut Value) {
    // Control characters, quotes and non-ASCII text can expand on the wire.
    // Drop optional fields before sacrificing the distinguishing group name.
    for field in ["label", "actions", "name", "role", "context"] {
        if hints.to_string().len() <= 2048 {
            return;
        }
        for hint in hints.as_array_mut().expect("selector hints") {
            if hint.as_object_mut().unwrap().remove(field).is_some() {
                hint["text_truncated"] = json!(true);
            }
        }
    }
}

#[cfg(test)]
#[test]
fn escaped_private_candidates_are_bounded_before_the_js_error() {
    let row = json!({"role":"text_field","name":"\u{1}".repeat(400),"label":"private-sentinel",
        "actions":["setValue"], "enabled":true});
    let mut hints = json!([candidate(&row, false), candidate(&row, false)]);
    for hint in hints.as_array_mut().unwrap() {
        hint["context"] = json!("文".repeat(80));
    }
    bound_candidates(&mut hints);
    let encoded = hints.to_string();
    assert!(encoded.len() <= 2048 && !encoded.contains("private-sentinel"));
    assert!(hints[1]["context"].is_string());
    assert_eq!(hints[0]["text_truncated"], true);
}

fn resolution_error(code: &str, message: &str, progress: &Value) -> WireError {
    WireError {
        code: code.into(),
        message: message.into(),
        details: Some(progress.clone()),
    }
}

fn selection_resolution_error(
    command: &Command,
    code: &str,
    message: &str,
    progress: &Value,
) -> WireError {
    let conclusion = if matches!(command, Command::Find { .. } | Command::Wait { .. }) {
        "No unique element reference was returned; inspect candidates and coverage"
    } else {
        "The selected action was not dispatched"
    };
    resolution_error(code, &format!("{message}. {conclusion}"), progress)
}

pub(super) fn selection_error(submitted: &Submit, error: WireError) -> Work {
    let mut work = Work::rejected(
        &submitted.command,
        Error::NativeFailure {
            code: error.code.clone(),
            message: error.message.clone(),
        },
    );
    // Retain structured provider/read evidence too; the action receipt remains
    // explicitly not_dispatched when resolution failed before that action.
    work.completed.error = Some(error);
    work
}
