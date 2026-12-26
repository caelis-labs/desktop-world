//! Postconditions are separate evidence. Neither delivery nor a UI transition
//! establishes a business write count. In particular, no branch sends input.
use super::*;
use crate::runtime::{Presence, ReceiptPhase};
use wire::Appeared;

fn problem(code: &str, message: &str) -> WireError {
    WireError {
        code: code.into(),
        message: message.into(),
        details: None,
    }
}

fn unknown_verification() -> WireError {
    problem(
        "verification_unknown",
        "Could not verify the new receipt. Check the original record without repeating the click",
    )
}

impl<B: Backend + 'static> Coordinator<B> {
    pub(super) fn verify_absent(
        &self,
        id: &str,
        target: &WindowTarget,
        test: &Appeared,
        deadline: Instant,
        until: Instant,
    ) -> Result<(), WireError> {
        #[cfg(target_os = "macos")]
        let _passive = crate::backends::macos::PassiveCall::enter();
        let before = self.runtime.sample_presence(
            target,
            ReceiptPhase::Before,
            &test.role,
            &test.name,
            until,
            deadline,
        );
        self.observe_cleanup_failure(id);
        self.check_execution_wait(id, deadline)
            .map_err(|e| wire::core_error(&e))?;
        match before {
            Ok(Presence::Absent) => Ok(()),
            Ok(Presence::Unique | Presence::Multiple) => {
                self.record_verification(id, "present", "not_sampled", "already_true", false);
                Err(problem(
                    "condition_already_true",
                    "The requested receipt was already present. No click was sent",
                ))
            }
            _ => {
                self.record_verification(id, "unknown", "not_sampled", "unproven", false);
                Err(problem(
                    "condition_unproven",
                    "Could not prove initial absence. No click was sent",
                ))
            }
        }
    }

    pub(super) fn verify_after(
        &self,
        id: &str,
        target: &WindowTarget,
        test: &Appeared,
        deadline: Instant,
        work: &mut Work,
        same_window: impl Fn() -> bool,
    ) {
        let Some(receipt) = work.completed.receipt.as_ref() else {
            return;
        };
        if receipt.outcome.dispatch == DispatchState::NotDispatched {
            let (before, status) = match receipt.outcome.error.as_ref() {
                Some(Error::NativeFailure { code, .. }) if code == "condition_already_true" => {
                    ("present", "already_true")
                }
                Some(Error::NativeFailure { code, .. }) if code == "condition_unproven" => {
                    ("unknown", "unproven")
                }
                _ => ("absent", "not_dispatched"),
            };
            self.record_verification(id, before, "not_sampled", status, false);
            work.completed
                .error
                .get_or_insert_with(unknown_verification);
            return;
        }
        if receipt.outcome.dispatch == DispatchState::Unknown
            || receipt.interruption.is_some()
            || work.completed.error.is_some()
            || self.check_execution_wait(id, deadline).is_err()
        {
            self.record_verification(id, "absent", "unknown", "unknown", true);
            // A provider can report unknown dispatch without supplying a
            // separate error. That is still an unsatisfied proof obligation.
            work.completed
                .error
                .get_or_insert_with(unknown_verification);
            return;
        }
        #[cfg(target_os = "macos")]
        let _passive = crate::backends::macos::PassiveCall::enter();
        let until = (Instant::now() + Duration::from_millis(test.timeout)).min(deadline);
        let mut status = "unknown";
        let mut after = "unknown";
        loop {
            if self.check_execution_wait(id, deadline).is_err() {
                break;
            }
            let sample = self.runtime.sample_presence(
                target,
                ReceiptPhase::After,
                &test.role,
                &test.name,
                if test.timeout == 0 { deadline } else { until },
                deadline,
            );
            self.observe_cleanup_failure(id);
            // A window may have acquired a modal or changed document while
            // the action was pending. A cached window_ref cannot prove scope.
            if self.check_execution_wait(id, deadline).is_err()
                || !same_window()
                || self.check_execution_wait(id, deadline).is_err()
            {
                break;
            }
            match sample {
                Ok(Presence::Unique) => {
                    status = "satisfied";
                    after = "present";
                    break;
                }
                Ok(Presence::Absent) => {
                    // Reserve the end of the poll interval for a final
                    // comparable sample, even for a sub-50 ms timeout.
                    let left = until.saturating_duration_since(Instant::now());
                    if left <= Duration::from_millis(1) {
                        status = "unsatisfied";
                        after = "absent";
                        break;
                    }
                    crate::runtime::probe_delay(
                        selection::POLL.min(left - Duration::from_millis(1)),
                    );
                    if Instant::now() >= until {
                        status = "unsatisfied";
                        after = "absent";
                        break;
                    }
                }
                Ok(Presence::Multiple) => {
                    after = "ambiguous";
                    break;
                }
                _ => break,
            }
        }
        self.record_verification(id, "absent", after, status, status != "satisfied");
        work.completed.error = match status {
            "satisfied" => None,
            "unsatisfied" => Some(problem(
                "verification_unsatisfied",
                "No new receipt was observed. Check the original record without repeating the click",
            )),
            _ => Some(unknown_verification()),
        };
    }
}
