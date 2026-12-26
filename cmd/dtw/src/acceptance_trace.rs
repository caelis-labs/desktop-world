//! Opt-in supervisor diagnostics. This sink never sees JS values, application
//! content, native identifiers, filenames from a provider, or error messages.
//! One MCP process owns one exclusive JSONL file. Each reserved execution runs
//! on its coordinator thread. Its VM shares the sink for validation refusals.
use crate::computer::{ActionOutcome, DispatchState, Error, InputRoute, WindowTarget};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    fs::{File, OpenOptions},
    io::Write,
    path::Path,
    sync::{Arc, Mutex, OnceLock},
};

struct Sink {
    run: String,
    connection: String,
    file: Mutex<File>,
}

impl Sink {
    fn open(path: &Path, run: String) -> Option<Self> {
        // The Windows harness has no owner-only ACL proof yet.
        if !cfg!(unix)
            || !path.is_absolute()
            || !(1..=96).contains(&run.len())
            || !run
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        {
            return None;
        }
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
            let dir = path.parent()?.symlink_metadata().ok()?;
            // SAFETY: geteuid takes no pointers and has no failure return.
            if !dir.is_dir() || dir.mode() & 0o077 != 0 || dir.uid() != unsafe { libc::geteuid() } {
                return None;
            }
            options.mode(0o600);
        }
        Some(Self {
            run,
            connection: uuid::Uuid::new_v4().simple().to_string(),
            file: Mutex::new(options.open(path).ok()?),
        })
    }
}

fn sink() -> Option<&'static Sink> {
    static SINK: OnceLock<Option<Sink>> = OnceLock::new();
    SINK.get_or_init(|| {
        let file = std::env::var_os("DTW_EXECUTION_TRACE_FILE")?;
        Sink::open(
            Path::new(&file),
            std::env::var("DTW_EXECUTION_RUN_ID").ok()?,
        )
    })
    .as_ref()
}

#[cfg(unix)]
pub(crate) fn now_us() -> u64 {
    if sink().is_none() {
        return 0;
    }
    // CLOCK_UPTIME_RAW uses mach_absolute_time's epoch, as does Python
    // time.monotonic_ns() on Darwin. Do not mix this with wall time.
    #[cfg(target_os = "macos")]
    let clock = libc::CLOCK_UPTIME_RAW;
    #[cfg(not(target_os = "macos"))]
    let clock = libc::CLOCK_MONOTONIC;
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: t is a writable, aligned timespec.
    if unsafe { libc::clock_gettime(clock, &mut t) } != 0 {
        return 0;
    }
    t.tv_sec as u64 * 1_000_000 + t.tv_nsec as u64 / 1_000
}

#[cfg(windows)]
pub(crate) use crate::backends::windows::performance_us as now_us;

struct Trace {
    id: String,
    start: u64,
    seq: u64,
    calls: u32,
    refreshes: u32,
    op: String,
    primary_read: bool,
    saw_payload: bool,
    receivers: Vec<WindowTarget>,
    complete: bool,
}

thread_local! {
    static ACTIVE: RefCell<Option<Arc<Mutex<Trace>>>> = const { RefCell::new(None) };
}

fn with_trace(f: impl FnOnce(&mut Trace)) {
    ACTIVE.with(|active| {
        if let Some(trace) = active.borrow().as_ref() {
            if let Ok(mut trace) = trace.lock() {
                f(&mut trace);
            }
        }
    })
}

impl Trace {
    fn emit(&mut self, phase: &str, start: u64, mut fields: Value) {
        let Some(sink) = sink() else { return };
        let end = now_us();
        self.complete &= start != 0 && start <= end;
        self.seq += 1;
        let detached = matches!(phase, "complete" | "cleanup");
        let mut row = json!({
            "schema":1,"run_id":sink.run,"connection":sink.connection,
            "execution_id":self.id,"seq":self.seq,"phase":phase,
            "call":if detached {0} else {self.calls},
            "operation":self.op,"start_us":start,"end_us":end,
            "read_refreshes":u32::from(phase == "refresh")
        });
        row.as_object_mut()
            .unwrap()
            .append(fields.as_object_mut().unwrap());
        if phase == "complete" {
            row["trace_complete"] = json!(self.complete);
        }
        // Serialize before acquiring the file lock. Formatting JSON directly
        // into an unbuffered File can issue a write for each field and consume
        // the action's read budget. Preserve one complete line per event.
        let mut line = row.to_string().into_bytes();
        line.push(b'\n');
        if !sink
            .file
            .lock()
            .is_ok_and(|mut file| file.write_all(&line).is_ok())
        {
            self.complete = false;
        }
    }
}

pub(crate) fn start(id: &str) {
    if sink().is_none() {
        return;
    }
    ACTIVE.with(|active| {
        active.replace(Some(Arc::new(Mutex::new(Trace {
            id: id.to_owned(),
            start: now_us(),
            seq: 0,
            calls: 0,
            refreshes: 0,
            op: String::new(),
            primary_read: false,
            saw_payload: false,
            receivers: vec![],
            complete: true,
        }))))
    });
}

pub(crate) fn finish(settled: bool, failed: bool) {
    ACTIVE.with(|active| {
        if let Some(trace) = active.take() {
            let Ok(mut t) = trace.lock() else { return };
            t.complete &= settled;
            t.op = "exec".into();
            let start = t.start;
            let fields = json!({"script_host_calls":t.calls,
                "read_refreshes":t.refreshes,"status":if failed {"failed"} else {"ok"}});
            t.emit("complete", start, fields);
        }
    })
}

// A rejected VM argument still crossed the host bridge. It has no native
// step and cannot issue input. Keep its call number without copying any value.
pub(crate) fn vm_trace() -> impl FnOnce() + Send {
    let handle = ACTIVE.with(|active| active.borrow().clone());
    move || {
        ACTIVE.with(|active| active.replace(handle));
    }
}

pub(crate) fn rejected_argument(number: u32, op: &str) {
    let mut record = call(number, op);
    record.1 = "invalid_arguments";
}

pub(crate) struct Call(u64, &'static str);
pub(crate) fn call(number: u32, op: &str) -> Call {
    with_trace(|t| {
        t.calls += 1;
        t.complete &= number == t.calls;
        t.op = op.to_owned();
        t.primary_read = false;
        t.saw_payload = false;
    });
    Call(now_us(), "ok")
}
impl Call {
    pub(crate) fn settle(&mut self, failed: bool, outcome: Option<&ActionOutcome>) {
        if failed {
            self.1 = "failed";
        }
        with_trace(|t| {
            if t.saw_payload {
                return;
            }
            if let Some(outcome) = outcome {
                if outcome.dispatch == DispatchState::NotDispatched {
                    let op = t.op.strip_prefix("scene.").unwrap_or(&t.op).to_owned();
                    t.emit("dispatch",now_us(),json!({"native_operation":op,"route":"refused","dispatch":"not_dispatched","target_verified":false,
                        "receiver":null,"release":"not_needed","keyboard_destination":"none"}));
                } else {
                    t.complete = false;
                }
            }
        });
    }
}
impl Drop for Call {
    fn drop(&mut self) {
        with_trace(|t| t.emit("call", self.0, json!({"status":self.1})));
    }
}

pub(crate) struct Stage(&'static str, u64);
pub(crate) fn stage(phase: &'static str) -> Stage {
    Stage(phase, now_us())
}
impl Drop for Stage {
    fn drop(&mut self) {
        with_trace(|t| t.emit(self.0, self.1, json!({})));
    }
}

pub(crate) fn cleanup(start: u64, success: bool) {
    with_trace(|t| {
        t.emit(
            "cleanup",
            start,
            json!({"operation":"finish_execution",
        "status":if success {"ok"} else {"failed"}}),
        )
    });
}

pub(crate) fn read<T>(name: &str, f: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
    if sink().is_none() {
        return f();
    }
    let start = now_us();
    let result = f();
    with_trace(|t| {
        // Exempt only the first requested provider read. Inventory for
        // routing, pagination, revalidation and automatic readback are extra.
        let primary = !t.primary_read
            && matches!(
                (t.op.as_str(), name),
                ("scene.look", "observe" | "continue")
                    | ("scene.capture", "capture")
                    | ("scene.readText", "readText")
                    | ("windows", "windows")
                    | ("observe", "observe" | "continue")
                    | ("capture", "capture")
                    | ("readText", "readText")
            );
        t.primary_read |= primary;
        t.refreshes += u32::from(!primary);
        let mut fields =
            json!({"native_operation":name,"status":if result.is_ok() {"ok"} else {"failed"}});
        if let Err(reason) = &result {
            // Only a fixed diagnostic vocabulary crosses this boundary.
            fields["reason"] = json!(match reason {
                Error::NativeFailure { code, .. } => match code.as_str() {
                    "visual_stack_unproven" => "stack",
                    "visual_display_unproven" => "display",
                    "geometry_unavailable" => "geometry",
                    "ax_unavailable" => "attribute",
                    "screen_locked" => "screen_locked",
                    "scope_changed" => "scope_changed",
                    "permission_denied" => "permission",
                    "target_changed" => "target_changed",
                    _ => "provider",
                },
                Error::StaleObservation => "stale",
                Error::InvalidObservation => "invalid",
                Error::TimedOut => "timed_out",
                Error::Cancelled => "cancelled",
                Error::UnsupportedCapability => "unsupported",
                Error::TargetChanged => "target_changed",
                _ => "other",
            });
        }
        t.emit(if primary { "read" } else { "refresh" }, start, fields);
    });
    result
}

fn receiver(t: &mut Trace, target: Option<&WindowTarget>) -> Option<String> {
    target.map(|target| {
        let i = t
            .receivers
            .iter()
            .position(|r| r == target)
            .unwrap_or_else(|| {
                t.receivers.push(target.clone());
                t.receivers.len() - 1
            });
        format!("r{}", i + 1)
    })
}

#[cfg(target_os = "macos")]
pub(crate) fn prepare_focus(start: u64, target: Option<&WindowTarget>, confirmed: bool) {
    with_trace(|t| {
        let receiver = receiver(t, target);
        t.emit("prepare",start,json!({"native_only":true,"native_operation":"focus","receiver":receiver,
            "route":"foreground","dispatch":if confirmed {"dispatched"} else {"unknown"},"target_verified":confirmed && target.is_some(),
            "release":"not_needed","keyboard_destination":"none"}));
    });
}

// A key chord may be implemented by exactly one AX menu action. This
// branch never opens a keyboard transport and has no key-up obligation.
// Keep scene.keypress in the bridge ledger, and use the provider's explicit
// delivery receipt to classify the native operation. A key name cannot prove it.
fn native_action<'a>(name: &'a str, outcome: &ActionOutcome) -> &'a str {
    if name == "keypress"
        && outcome.delivery.as_ref().is_some_and(|d| {
            d.route == Some(InputRoute::Background)
                && d.reason.as_deref() == Some("native_menu_equivalent")
        })
    {
        "invokeMenu"
    } else {
        name
    }
}

pub(crate) fn dispatch(
    start: u64,
    name: &str,
    target: Option<&WindowTarget>,
    outcome: &ActionOutcome,
) {
    with_trace(|t| {
        let receiver = receiver(t, target);
        let dispatch = match outcome.dispatch {
            DispatchState::Dispatched => "dispatched",
            DispatchState::NotDispatched => "not_dispatched",
            DispatchState::Unknown => "unknown",
        };
        let route = match outcome.delivery.as_ref().and_then(|d| d.route) {
            Some(InputRoute::Background) => "addressed",
            Some(InputRoute::Semantic) => "semantic",
            Some(InputRoute::Foreground) => "foreground",
            None if outcome.dispatch == DispatchState::NotDispatched => "refused",
            None => "unknown",
        };
        let sent = outcome.dispatch != DispatchState::NotDispatched;
        let name = native_action(name, outcome);
        let keys = matches!(name, "typeText" | "keypress");
        let paired = keys || matches!(name, "click" | "drag");
        let phase = if name == "launch" || (name == "focus" && t.op != "scene.focus") {
            "prepare"
        } else {
            "dispatch"
        };
        t.saw_payload |= phase == "dispatch";
        // Delivery alone does not prove release or actual keyboard receipt.
        t.emit(phase, start, json!({"native_operation":name,"receiver":receiver,
            "route":route,"dispatch":dispatch,"target_verified":target.is_some() && outcome.dispatch == DispatchState::Dispatched && route != "unknown",
            "release":if sent && paired {"unknown"} else {"not_needed"},
            "keyboard_destination":if sent && keys {"unknown"} else {"none"}}));
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer::{EffectEvidence, InputDelivery};

    #[test]
    fn shortcut_requires_a_positive_provider_menu_receipt_to_omit_key_pairing() {
        let mut action = ActionOutcome {
            dispatch: DispatchState::Dispatched,
            evidence: EffectEvidence::Unverified,
            error: None,
            delivery: None,
        };
        assert_eq!(native_action("keypress", &action), "keypress");
        for (route, reason, expected) in [
            (InputRoute::Background, "background_supported", "keypress"),
            (InputRoute::Foreground, "native_menu_equivalent", "keypress"),
            (
                InputRoute::Background,
                "native_menu_equivalent",
                "invokeMenu",
            ),
        ] {
            action.delivery = Some(InputDelivery {
                route: Some(route),
                reason: Some(reason.into()),
            });
            assert_eq!(native_action("keypress", &action), expected);
            assert_eq!(native_action("typeText", &action), "typeText");
        }
    }
}
