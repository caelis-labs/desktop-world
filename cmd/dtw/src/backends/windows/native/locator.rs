//! Scoped WinForms button proof. UIA discovery already proved exact uniqueness.
//! Keep the retained group and child HWND generations through preparation.
//! A new traversal, a Toggle/Select fallback or a coordinate fallback here
//! could authorize a different action than the one that was selected.
use super::*;

fn changed() -> Error {
    Error::NativeFailure {
        code: "scope_changed".into(),
        message: "The retained UIA group, button or window has changed".into(),
    }
}

fn guard_time(limit: &Value, now: u64) -> Result<(), Error> {
    if limit.is_null() {
        return Ok(());
    } // timeout:0 samples once
    let limit = limit.as_u64().ok_or(Error::InvalidObservation)?;
    if now == 0 || now >= limit {
        return Err(Error::NativeFailure {
            code: "wait_timeout".into(),
            message: "The locator read budget elapsed before input".into(),
        });
    }
    Ok(())
}

pub(super) fn deadline(request: &Value) -> Result<(), Error> {
    let limit = request
        .get("_locator_before_us")
        .ok_or(Error::InvalidObservation)?;
    guard_time(limit, crate::backends::windows::performance_us())
}

fn check_node(
    uia: &IUIAutomation,
    item: &ObservedElement,
    window: HWND,
    pid: u32,
    kind: UIA_CONTROLTYPE_ID,
) -> Result<HWND, Error> {
    let (child, _) = item.incarnation.ok_or(Error::UnsupportedCapability)?;
    let name = item.locator_name.as_deref().ok_or_else(changed)?;
    item.validate(window).map_err(|_| changed())?;
    unsafe {
        let fresh = uia.ElementFromHandle(child).map_err(|_| changed())?;
        let e = &item.element;
        let mut owner = 0;
        GetWindowThreadProcessId(child, Some(&mut owner));
        if owner != pid
            || !uia
                .CompareElements(e, &fresh)
                .map_err(|_| changed())?
                .as_bool()
            || e.CurrentNativeWindowHandle().map_err(|_| changed())?.0 != child.0
            || e.CurrentControlType().map_err(|_| changed())? != kind
            || e.CurrentIsPassword().map_err(|_| changed())?.as_bool()
            || !e
                .CurrentName()
                .map_err(|_| changed())?
                .as_wide()
                .iter()
                .copied()
                .eq(name.encode_utf16())
        {
            return Err(changed());
        }
    }
    Ok(child)
}

pub(super) fn group(
    uia: &IUIAutomation,
    item: &ObservedElement,
    window: HWND,
    pid: u32,
    root: &IUIAutomationElement,
    until: Instant,
) -> Result<HWND, Error> {
    check(until)?;
    owned(uia, &item.element, root, until).map_err(scope_error)?;
    let hwnd = check_node(uia, item, window, pid, UIA_GroupControlTypeId)?;
    check(until)?;
    Ok(hwnd)
}

fn scope_error(error: Error) -> Error {
    match error {
        Error::Closed | Error::TimedOut | Error::Cancelled => error,
        _ => changed(),
    }
}

// Both ancestry walks and the group provider can block while the app
// repurposes the same button HWND. Sample its readiness and identity last.
fn verify_ready_nodes<T>(
    parent: &T,
    button: &T,
    mut enabled: impl FnMut(&T) -> Result<bool, Error>,
    mut identity: impl FnMut(&T, UIA_CONTROLTYPE_ID) -> Result<(), Error>,
) -> Result<(), Error> {
    for (node, kind) in [
        (parent, UIA_GroupControlTypeId),
        (button, UIA_ButtonControlTypeId),
    ] {
        if !enabled(node)? {
            return Err(changed());
        }
        identity(node, kind)?;
    }
    Ok(())
}

/// Keep only native handles and expected names at the mutation boundary.
/// Rechecking UIA there could block input cleanup on an unresponsive provider.
pub(super) struct NativeScope<'a> {
    window: (HWND, u64),
    group: (HWND, u64),
    button: (HWND, u64),
    group_name: &'a str,
    button_name: &'a str,
    pid: u32,
    expires: Instant,
}

impl NativeScope<'_> {
    // A blocking UIA getter on either control can rebind the other without
    // changing any HWND or generation. Require independently readable Win32
    // captions for this narrow WinForms route. Never send WM_GETTEXT to the
    // provider while holding the input cleanup guard.
    fn captions_match(&self, mut matches: impl FnMut(HWND, &str) -> bool) -> Result<(), Error> {
        if !matches(self.button.0, self.button_name) || !matches(self.group.0, self.group_name) {
            return Err(changed());
        }
        Ok(())
    }

    fn verify(
        &self,
        mut inspect: impl FnMut(HWND) -> Option<(u32, HWND, u64, bool)>,
        is_child: impl FnOnce(HWND, HWND) -> bool,
    ) -> Result<(), Error> {
        let root = self.window.0;
        if root == self.group.0 || root == self.button.0 || self.group.0 == self.button.0 {
            return Err(changed());
        }
        for (handle, generation) in [self.window, self.group, self.button] {
            if generation == 0 || inspect(handle) != Some((self.pid, root, generation, true)) {
                return Err(changed());
            }
        }
        // The root and all generation markers survive SetParent within a
        // single top-level window. Check this relationship last.
        if !is_child(self.group.0, self.button.0) {
            return Err(changed());
        }
        Ok(())
    }

    pub(super) fn confirm(&self, request: &Value, until: Instant) -> Result<(), Error> {
        self.verify(
            |handle| unsafe {
                let mut pid = 0;
                GetWindowThreadProcessId(handle, Some(&mut pid));
                Some((
                    pid,
                    GetAncestor(handle, GA_ROOT),
                    marker(handle, false).ok()?,
                    IsWindowEnabled(handle).as_bool(),
                ))
            },
            |group, button| unsafe { IsChild(group, button).as_bool() },
        )?;
        if self.pid == std::process::id() {
            return Err(changed());
        }
        self.captions_match(|handle, expected| {
            // At most 256 Unicode scalars. Leave room to detect truncation.
            let mut text = [0u16; 514];
            let count = unsafe { GetWindowTextW(handle, &mut text) };
            count > 0
                && text[..count as usize]
                    .iter()
                    .copied()
                    .eq(expected.encode_utf16())
        })?;
        if self.expires <= Instant::now() {
            return Err(changed());
        }
        check(until)?;
        deadline(request)
    }

    pub(super) fn before_invoke(self, request: &Value, until: Instant) -> Result<(), Error> {
        if input::closing() {
            return Err(Error::Closed);
        }
        if unsafe { GetForegroundWindow() } != self.window.0 {
            return Err(changed());
        }
        self.confirm(request, until)
    }
}

pub(super) fn prove<'a>(
    uia: &IUIAutomation,
    query: &'a Query,
    item: &'a ObservedElement,
    window: HWND,
    request: &Value,
    until: Instant,
) -> Result<NativeScope<'a>, Error> {
    deadline(request)?;
    let parent = query.parent.as_ref().ok_or(Error::UnsupportedCapability)?;
    if query.expires <= Instant::now()
        || query.gap.is_some()
        || !query.frontier.is_empty()
        || query.pending.is_some()
        || request["operation"] != "press"
    {
        return Err(changed());
    }
    let pid = query.target.app.pid;
    let root = unsafe { uia.ElementFromHandle(window) }.map_err(|_| changed())?;
    if !unsafe { uia.CompareElements(&root, &query.root) }
        .map_err(|_| changed())?
        .as_bool()
    {
        return Err(changed());
    }
    owned(uia, &item.element, &parent.element, until).map_err(scope_error)?;
    owned(uia, &parent.element, &root, until).map_err(scope_error)?;
    verify_ready_nodes(
        parent,
        item,
        |node| {
            check(until)?;
            deadline(request)?;
            unsafe { node.element.CurrentIsEnabled() }
                .map(|enabled| enabled.as_bool())
                .map_err(|_| changed())
        },
        |node, kind| check_node(uia, node, window, pid, kind).map(|_| ()),
    )?;
    let scope = NativeScope {
        window: (window, query.target.generation),
        group: parent.incarnation.ok_or_else(changed)?,
        button: item.incarnation.ok_or_else(changed)?,
        group_name: parent.locator_name.as_deref().ok_or_else(changed)?,
        button_name: item.locator_name.as_deref().ok_or_else(changed)?,
        pid,
        expires: query.expires,
    };
    scope.confirm(request, until)?;
    Ok(scope)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> NativeScope<'static> {
        NativeScope {
            window: (hwnd(1), 101),
            group: (hwnd(2), 102),
            button: (hwnd(3), 103),
            group_name: "Ledger 137",
            button_name: "Reviewed",
            pid: 7,
            expires: Instant::now() + Duration::from_secs(1),
        }
    }

    #[test]
    fn final_provider_read_cannot_rebind_a_retained_caption() {
        for (group, button, expected) in [
            ("Ledger 137", "Reviewed", Ok(())),
            ("Ledger 139", "Reviewed", Err(changed())),
            ("Ledger 137", "Delete", Err(changed())),
            ("", "Reviewed", Err(changed())),
            ("Ledger 137", "", Err(changed())),
        ] {
            assert_eq!(
                scope().captions_match(|h, name| {
                    (h == hwnd(2) && name == group) || (h == hwnd(3) && name == button)
                }),
                expected
            );
        }
    }

    #[test]
    fn group_read_cannot_leave_a_stale_button_ready_for_invoke() {
        use std::cell::Cell;

        for (name, enabled, expected) in [
            ("Reviewed", true, Ok(())),
            ("Delete", true, Err(changed())),
            ("Reviewed", false, Err(changed())),
        ] {
            let button_name = Cell::new("Reviewed");
            let button_enabled = Cell::new(true);
            let result = verify_ready_nodes(
                &"group",
                &"button",
                |node| Ok(*node == "group" || button_enabled.get()),
                |node, kind| match *node {
                    "group" if kind == UIA_GroupControlTypeId => {
                        button_name.set(name);
                        button_enabled.set(enabled);
                        Ok(())
                    }
                    "button"
                        if kind == UIA_ButtonControlTypeId && button_name.get() == "Reviewed" =>
                    {
                        Ok(())
                    }
                    _ => Err(changed()),
                },
            );
            assert_eq!(result, expected);
        }
    }

    #[test]
    fn same_window_reparent_during_provider_call_invalidates_the_admission() {
        let scope = scope();
        let inspect = |handle| Some((7, hwnd(1), id(handle) + 100, true));
        let mut current_parent = hwnd(2);
        assert!(scope
            .verify(inspect, |group, button| {
                group == current_parent && button == hwnd(3)
            })
            .is_ok());
        // The blocking call returns with both HWNDs, markers, top window
        // and enabled state unchanged, but a different group now owns it.
        current_parent = hwnd(4);
        let mut invokes = 0;
        let result = scope
            .verify(inspect, |group, button| {
                group == current_parent && button == hwnd(3)
            })
            .map(|_| invokes += 1);
        assert_eq!(result, Err(changed()));
        assert_eq!(invokes, 0);
    }

    #[test]
    fn every_retained_handle_requires_its_original_enabled_incarnation() {
        let scope = scope();
        for altered in [scope.window.0, scope.group.0, scope.button.0] {
            let generation = id(altered) + 100;
            for wrong in [
                None,
                Some((8, hwnd(1), generation, true)),
                Some((7, hwnd(9), generation, true)),
                Some((7, hwnd(1), generation + 1, true)),
                Some((7, hwnd(1), generation, false)),
            ] {
                assert_eq!(
                    scope.verify(
                        |handle| if handle == altered {
                            wrong
                        } else {
                            Some((7, hwnd(1), id(handle) + 100, true))
                        },
                        |_, _| true,
                    ),
                    Err(changed())
                );
            }
        }
    }

    #[test]
    fn bounded_admission_never_extends_or_guesses_a_clock() {
        assert!(guard_time(&json!(100), 99).is_ok());
        assert!(guard_time(&json!(null), 110).is_ok());
        for t in [0, 100, 101] {
            assert!(guard_time(&json!(100), t).is_err());
        }
        assert!(guard_time(&json!("100"), 10).is_err());
        assert!(deadline(&json!({})).is_err());
    }
}
