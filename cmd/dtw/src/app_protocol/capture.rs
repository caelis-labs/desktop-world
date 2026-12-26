//! An explicit Windows capture can use coordinated foreground preparation.
//! Automatic observations read without changing the foreground owner.
use super::*;

impl<B: Backend + 'static> Coordinator<B> {
    pub(super) fn capture_with_preparation(
        &self,
        submitted: Option<&Submit>,
        target: &WindowTarget,
        window_ref: &str,
        crop: Option<ForegroundCrop>,
        deadline: Instant,
    ) -> Work {
        self.state.lock().unwrap().observations.retain(|snapshot| {
            snapshot.window_ref != window_ref || snapshot.kind != ObservationKind::Pixels
        });
        let capture = || match crop {
            Some(crop) => self
                .runtime
                .capture_foreground_until(target, crop, deadline),
            None => self.runtime.capture_until(target, deadline),
        };
        let first = capture();
        let error = match first {
            Ok(observation) => return self.observation(window_ref, observation, None),
            Err(error) if matches!(&error, Error::NativeFailure { code, .. } if code == "windows_capture_occluded") => {
                error
            }
            Err(error) => return Work::read_error(error),
        };
        let Some(submitted) = submitted else {
            return Work::read_error(error);
        };
        // Mark this host call before checking policy. A denial must reach the
        // caller, not become an optional image error or trigger a new read.
        let reserved = self.reserve_capture_focus(&submitted.request_id);
        if let Some(error) = self.input_denial(&submitted.request_id, "prepare_focus") {
            return Work::read_error(error);
        }
        // Atomic diagnostic reads have no retained Host Call ledger. Keep
        // them read-only rather than silently dropping a focus action receipt.
        if !reserved {
            return Work::read_error(error);
        }
        let mut progress = json!({"kind":"capture", "status":"preparing_focus",
            "focus_preparation":{"attempted":true,"trigger":core_error(&error),"receipt":null}});
        self.record_resolution(&submitted.request_id, progress.clone());
        // This goes through the normal input admission, service policy, lease,
        // target verification and observation retirement. Never focus inside a
        // native read, where that mutation would have no action evidence.
        let focus = self.execute_atomic(
            &Submit {
                command: Command::Input(WindowInput::Focus),
                ..submitted.clone()
            },
            deadline,
        );
        let ready = focus.completed.receipt.as_ref().is_some_and(|receipt| {
            let ready = match receipt.outcome.dispatch {
                DispatchState::Dispatched => !matches!(receipt.outcome.evidence, EffectEvidence::Mismatch { .. }),
                DispatchState::NotDispatched => matches!(&receipt.outcome.evidence, EffectEvidence::Confirmed(condition) if condition == "window_focused"),
                DispatchState::Unknown => false,
            };
            ready && receipt.outcome.error.is_none()
                && receipt.interruption.is_none()
        });
        progress["focus_preparation"]["receipt"] = focus
            .completed
            .receipt
            .as_ref()
            .map(wire::receipt)
            .unwrap_or(Value::Null);
        if !ready {
            let error = focus
                .completed
                .error
                .unwrap_or_else(|| wire::core_error(&error));
            progress["status"] = json!("focus_failed");
            progress["error"] = error_json(&error);
            self.record_resolution(&submitted.request_id, progress);
            let mut work = Work::read_error(Error::NativeFailure {
                code: error.code.clone(),
                message: error.message.clone(),
            });
            work.completed.error = Some(error);
            return work;
        }
        progress["status"] = json!("capturing");
        self.record_resolution(&submitted.request_id, progress.clone());
        // Fresh bounds and image binding are computed by the native provider.
        // Preserve the original target and deadline; no recursion or retries.
        match capture() {
            Ok(observation) => {
                progress["status"] = json!("captured");
                self.record_resolution(&submitted.request_id, progress);
                self.observation(window_ref, observation, None)
            }
            Err(error) => {
                progress["status"] = json!("capture_failed");
                progress["error"] = core_error(&error);
                self.record_resolution(&submitted.request_id, progress);
                Work::read_error(error)
            }
        }
    }
}
