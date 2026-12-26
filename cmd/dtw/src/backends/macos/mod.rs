//! Narrow macOS provider. All native objects and SCK clients belong to its worker.
use super::process::{StopReason, TransportError, TransportErrorKind, Worker};
use crate::computer::*;
use base64::Engine;
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
mod associated_proof;
mod cua_input;
mod cursor_session;
mod execution_guard;
mod input_route;
mod local_socket;
mod overlay;
mod pointer_presentation;
mod scroll_guard;
pub use cursor_session::CursorSession;
pub use overlay::worker_entry as overlay_worker_entry;
#[cfg(test)]
mod execution_scope_tests;
mod worker;
pub use worker::worker_entry;

// Private capture-only classification. Neither stale references nor arbitrary
// native errors are eligible for another read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureGeometryStage {
    Scene,
    Resident,
}
impl CaptureGeometryStage {
    fn reply(self) -> Value {
        let stage = match self {
            Self::Scene => "scene",
            Self::Resident => "resident",
        };
        json!({"error":"capture_geometry_changed",
            "message":format!("Window geometry changed during {stage} capture validation; no image was published"),
            "details":{"capture_stage":stage}})
    }
    fn from_reply(reply: &Value) -> Option<Self> {
        if reply["error"] != "capture_geometry_changed" || reply.get("dispatch").is_some() {
            return None;
        }
        match reply["details"]["capture_stage"].as_str()? {
            "scene" => Some(Self::Scene),
            "resident" => Some(Self::Resident),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CapturePolicy {
    Fresh,
    FrameCheck,
}

fn capture_reply(
    target: &WindowTarget,
    call: &CallContext<'_>,
    policy: CapturePolicy,
    mut capture: impl FnMut(Value, &CallContext<'_>) -> Result<Value, (Error, bool)>,
) -> Result<Value, Error> {
    let request = json!({"operation":"capture","target":target_json(target)});
    for attempt in 0..2 {
        if call.remaining()?.is_zero() {
            return Err(Error::TimedOut);
        }
        let reply = capture(request.clone(), call).map_err(|(error, _)| error)?;
        if policy == CapturePolicy::Fresh
            && attempt == 0
            && CaptureGeometryStage::from_reply(&reply).is_some()
        {
            // Discard this entire frame. The next invocation binds and validates
            // the same target from scratch under the original live budget.
            continue;
        }
        if let Some(error) = reply_error(&reply) {
            return Err(error);
        }
        return Ok(reply);
    }
    unreachable!("at most one fresh geometry read")
}

pub struct AppInfo {
    pub app_id: String,
    pub app: AppInstance,
    pub name: String,
}
pub struct NativeBackend {
    worker: Arc<Worker>,
    passive_reads: bool,
    scene: SceneOwner,
    stamp: ProviderStamp,
    cleanup_failure: Mutex<Option<Error>>,
    foreground_active: AtomicBool,
    script_input: Mutex<ScriptInput>,
    permissions: Mutex<Option<Value>>,
    cursor: Arc<CursorSession>,
    cursor_operation: AtomicU64,
}

// Set this only on the verified child process. Association proof helpers
// inherit the same ceiling from that worker. No request field can relax it.
const PASSIVE_READS_ENV: &str = "DTW_NATIVE_PASSIVE_READS";

// The coordinator performs every synchronous host call on its own thread.
// A predicate or a fenced script can tighten one call on a standard connection.
// Copy the restriction into each private RPC before it crosses a process or
// thread boundary. Dropping the guard never overrides the connection ceiling.
thread_local! { static PASSIVE_CALL: std::cell::Cell<bool> = const {std::cell::Cell::new(false)}; }
#[must_use]
pub(crate) struct PassiveCall(bool, std::marker::PhantomData<*const ()>);
impl PassiveCall {
    pub(crate) fn enter() -> Self {
        Self(PASSIVE_CALL.replace(true), std::marker::PhantomData)
    }
}
impl Drop for PassiveCall {
    fn drop(&mut self) {
        PASSIVE_CALL.set(self.0);
    }
}

#[test]
fn passive_read_limit_is_nested_and_does_not_escape_the_call() {
    assert!(!PASSIVE_CALL.get());
    {
        let _outer = PassiveCall::enter();
        {
            let _inner = PassiveCall::enter();
            assert!(PASSIVE_CALL.get());
        }
        assert!(PASSIVE_CALL.get());
        assert!(!std::thread::spawn(|| PASSIVE_CALL.get()).join().unwrap());
    }
    assert!(!PASSIVE_CALL.get());
}
const PASSIVE_DENIAL: &str = "This macOS worker permits only non-activating reads";

fn spawn_native_worker(role: &str, passive_reads: bool) -> Result<Worker, Error> {
    let mode = if passive_reads { "1" } else { "0" };
    super::worker_image::spawn(&[role], &[(PASSIVE_READS_ENV, mode.to_owned())])
        .map_err(transport_error)
}

fn passive_denial() -> Error {
    Error::NativeFailure {
        code: "observation_only".into(),
        message: PASSIVE_DENIAL.into(),
    }
}

#[derive(Default)]
struct ScriptInput {
    leases: std::collections::HashMap<(u32, u64), std::fs::File>,
    // The AX worker retains the actual editor. This bit tracks continuity
    // across all routes, including pointer actions in a different worker.
    editor_confirmed: bool,
}

impl ScriptInput {
    // Only after an ended acknowledgement or confirmed worker cleanup.
    // Close-on-exec still lets an unrelated fork briefly retain the same
    // open file description. Explicit unlock makes the handoff immediate.
    fn settle(&mut self) -> Result<(), Error> {
        self.editor_confirmed = false;
        self.leases
            .drain()
            .try_for_each(|(_, lease)| lease.unlock().map_err(failed))
    }

    fn selects_all(keys: &Value) -> bool {
        let Some([modifier, key]) = keys.as_array().map(Vec::as_slice) else {
            return false;
        };
        modifier.as_str().is_some_and(|s| {
            ["meta", "cmd", "command", "super", "win"]
                .iter()
                .any(|m| s.eq_ignore_ascii_case(m))
        }) && key.as_str().is_some_and(|s| s.eq_ignore_ascii_case("a"))
    }

    fn prepare(&mut self, request: &mut Value) {
        if !self.editor_confirmed {
            return;
        }
        let select_all = request["operation"] == "keypress" && Self::selects_all(&request["keys"]);
        if select_all || (request["operation"] == "type_text" && request.get("binding").is_none()) {
            request["_use_confirmed_editor"] = json!(true);
        }
        // A pointer action, Tab or another shortcut can deliberately move
        // focus. Never carry the previous field across such an action.
        self.editor_confirmed = select_all;
    }
}

#[derive(Default)]
struct SceneState {
    closed: bool,
    worker: Option<Arc<Worker>>,
    failure: Option<Error>,
    guard: Option<Arc<scroll_guard::Owner>>,
}

/// Owns a short-lived child of the MCP process, never a child of its AX worker.
/// The slot is retained until cleanup succeeds; stopping cannot miss a spawn.
#[derive(Default)]
struct SceneOwner {
    state: Mutex<SceneState>,
}
impl SceneOwner {
    fn cleanup_error(&self) -> Option<Error> {
        self.state.lock().unwrap().failure.clone()
    }

    fn check(&self) -> Result<(), Error> {
        let state = self.state.lock().unwrap();
        if let Some(error) = &state.failure {
            Err(error.clone())
        } else if state.closed {
            Err(Error::Closed)
        } else {
            Ok(())
        }
    }

    fn start(
        &self,
        spawn: impl FnOnce() -> Result<Worker, Error>,
    ) -> Result<SceneFlight<'_>, Error> {
        let mut state = self.state.lock().unwrap();
        if let Some(error) = &state.failure {
            return Err(error.clone());
        }
        if state.closed {
            return Err(Error::Closed);
        }
        if state.worker.is_some() {
            return Err(Error::Busy);
        }
        // Spawn and publication share the close lock. The spawned process is
        // either recorded here or returned as an owned transport spawn failure.
        let worker = Arc::new(spawn()?);
        state.worker = Some(worker.clone());
        Ok(SceneFlight {
            owner: self,
            worker,
            finished: false,
        })
    }

    fn finish(&self, worker: &Arc<Worker>) -> Result<(), Error> {
        if let Some(guard) = self.state.lock().unwrap().guard.as_ref() {
            guard.invalidate();
        }
        let result = worker.stop().map_err(transport_error);
        let mut state = self.state.lock().unwrap();
        if let Err(error) = &result {
            state.failure.get_or_insert_with(|| error.clone());
            state.closed = true;
        } else if state
            .worker
            .as_ref()
            .is_some_and(|owned| Arc::ptr_eq(owned, worker))
        {
            state.worker = None;
            state.guard = None;
        }
        result
    }

    fn close(&self) -> Result<(), Error> {
        let worker = {
            let mut state = self.state.lock().unwrap();
            state.closed = true;
            if let Some(guard) = &state.guard {
                guard.invalidate();
            }
            state.worker.clone()
        };
        if let Some(worker) = worker {
            self.finish(&worker)?;
        }
        let state = self.state.lock().unwrap();
        state.failure.clone().map_or(Ok(()), Err)
    }
    fn attach_guard(
        &self,
        worker: &Arc<Worker>,
        guard: Arc<scroll_guard::Owner>,
    ) -> Result<(), Error> {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            guard.invalidate();
            return Err(Error::Closed);
        }
        if !state
            .worker
            .as_ref()
            .is_some_and(|owned| Arc::ptr_eq(owned, worker))
        {
            guard.invalidate();
            return Err(Error::Busy);
        }
        state.guard = Some(guard);
        Ok(())
    }
}

struct SceneFlight<'a> {
    owner: &'a SceneOwner,
    worker: Arc<Worker>,
    finished: bool,
}
impl SceneFlight<'_> {
    fn finish(mut self) -> Result<(), Error> {
        self.finished = true;
        self.owner.finish(&self.worker)
    }
}
impl Drop for SceneFlight<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.owner.finish(&self.worker);
        }
    }
}

// Preserve successful last-pointer feedback, but retire this exact generation
// on any RPC failure. A failed older app cannot hide another app's newer marker.
struct CursorAttempt<'a> {
    cursor: &'a CursorSession,
    operation: Option<u64>,
}
impl Drop for CursorAttempt<'_> {
    fn drop(&mut self) {
        if let Some(operation) = self.operation {
            self.cursor.hide(operation);
        }
    }
}

pub struct NativeBinding {
    locator: Option<LocatorAdmission>,
    worker: Arc<Worker>,
    semantic: Option<String>,
    pixels: Option<(Value, u32, u32)>,
}
/// Rust Instant and Swift share an uptime clock on Darwin. Sample uptime
/// first so scheduling delays in the conversion cannot extend the deadline.
struct LocatorAdmission {
    before_ns: Option<u64>,
    absent: Option<AbsentReceipt>,
}
impl LocatorAdmission {
    fn new(before: Option<Instant>, absent: Option<AbsentReceipt>) -> Result<Self, Error> {
        let before_ns = if let Some(end) = before {
            let mut now = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: now is an initialized, writable timespec.
            if unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut now) } != 0 {
                return Err(Error::UnsupportedCapability);
            }
            let ns = now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64;
            Some(ns.saturating_add(end.saturating_duration_since(Instant::now()).as_nanos() as u64))
        } else {
            None
        };
        Ok(Self { before_ns, absent })
    }
}
impl NativeBinding {
    fn locator_request(&self, mut request: Value) -> Value {
        if let Some(guard) = &self.locator {
            request["_locator_input"] = json!(true);
            if let Some(test) = &guard.absent {
                request["_locator_absent"] = json!({"role":test.role, "name":test.name});
            }
            if let Some(ns) = guard.before_ns {
                request["_locator_before_ns"] = json!(ns);
            }
        }
        request
    }
}
impl Drop for NativeBinding {
    fn drop(&mut self) {
        if let Some(token) = self.semantic.take() {
            // Cleanup only releases objects. It cannot invoke input, and a failed
            // worker is never revived.
            let until = Instant::now() + Duration::from_millis(300);
            let _ = self.worker.call(
                json!({"operation":"release","binding":token,"request_id":unique_generation()})
                    .to_string()
                    .as_bytes(),
                || {
                    let left = until.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        Err(StopReason::TimedOut)
                    } else {
                        Ok(left)
                    }
                },
            );
        }
    }
}
const COVERAGE: &str =
    "application surfaces and native service dialogs with a proven public-AX relationship; AX semantics remain an exact-surface capability";
const CONDITIONS: &[&str] = &[
    "semantic and input operations require macOS Accessibility permission",
    "capture and pixel pointer gestures require macOS Screen Recording permission",
    "DTW handles input readiness internally; inspect the returned state to verify the requested effect",
    "semantic scopes include retained subtrees, capture-pixel regions and the app menu; region geometry does not prove pixel visibility",
    "readText requires native textual content and preserves one content revision across UTF-16 pages; titles and descriptions are not document text",
    "input requires the authorized app's current target; uncertain input is never replayed",
];
impl NativeBackend {
    fn capture_window(
        &self,
        target: &WindowTarget,
        call: &CallContext<'_>,
        policy: CapturePolicy,
    ) -> Result<BackendObservation<NativeBinding>, Error> {
        let reply = capture_reply(target, call, policy, |request, call| {
            self.scene_rpc(request, call)
        })?;
        let width = u32::try_from(number(&reply, "width")?).map_err(failed)?;
        let height = u32::try_from(number(&reply, "height")?).map_err(failed)?;
        let png = base64::engine::general_purpose::STANDARD
            .decode(string(&reply, "png")?)
            .map_err(failed)?;
        let bounds = &reply["bounds"];
        let coords = bounds
            .as_array()
            .filter(|a| a.len() == 4)
            .ok_or(Error::InvalidObservation)?;
        if coords
            .iter()
            .any(|n| n.as_f64().is_none_or(|f| !f.is_finite()))
            || coords[2].as_f64().unwrap() <= 0.0
            || coords[3].as_f64().unwrap() <= 0.0
        {
            return Err(Error::InvalidObservation);
        }
        Ok(BackendObservation {
            target: parse_target(&reply["target"])?,
            elements: vec![],
            image: Some(ImageFrame {
                width,
                height,
                png,
                masked: false,
                foreground: None,
            }),
            discovery: None,
            binding: NativeBinding {
                locator: None,
                worker: self.worker.clone(),
                semantic: None,
                pixels: Some((bounds.clone(), width, height)),
            },
        })
    }

    fn supports_capability(capability: Capability) -> bool {
        matches!(
            capability,
            Capability::Windows
                | Capability::Observe
                | Capability::Press
                | Capability::Capture
                | Capability::Click
                | Capability::Move
                | Capability::Drag
                | Capability::Focus
                | Capability::TypeText
                | Capability::Keypress
                | Capability::Scroll
                | Capability::SetValue
                | Capability::InvokeMenu
                | Capability::ShowMenu
                | Capability::SelectOption
                | Capability::ReadText
                | Capability::Launch
                | Capability::Quit
                | Capability::CloseWindow
        )
    }
    pub fn description() -> Value {
        json!({"provider":"dtw-macos-native", "coverage":COVERAGE,"conditions":CONDITIONS,
            "supported_capabilities":Capability::ALL.into_iter().filter(|c|Self::supports_capability(*c)).map(Capability::as_str).collect::<Vec<_>>(),
            "supported_observe_scopes":ObserveScopeKind::ALL.map(ObserveScopeKind::as_str),
            "supported_window_wait_states":WindowWaitState::ALL.map(WindowWaitState::as_str)})
    }

    pub fn spawn() -> Result<Self, Error> {
        Self::spawn_with_cursor(Arc::new(CursorSession::default()))
    }

    pub fn spawn_with_cursor(cursor: Arc<CursorSession>) -> Result<Self, Error> {
        Self::spawn_for_session(cursor, false)
    }

    pub(crate) fn spawn_for_session(
        cursor: Arc<CursorSession>,
        passive_reads: bool,
    ) -> Result<Self, Error> {
        let worker = spawn_native_worker("--dtw-native-worker", passive_reads)?;
        Ok(Self {
            worker: Arc::new(worker),
            passive_reads,
            scene: SceneOwner::default(),
            cleanup_failure: Mutex::new(None),
            script_input: Mutex::default(),
            foreground_active: AtomicBool::new(false),
            permissions: Mutex::new(None),
            cursor,
            cursor_operation: AtomicU64::new(0),
            stamp: ProviderStamp {
                id: "dtw-macos-native".into(),
                generation: unique_generation(),
            },
        })
    }
    pub fn permissions(&self) -> Option<Value> {
        self.permissions.lock().unwrap().clone()
    }
    /// Low-permission process metadata only. AX window discovery is in Runtime.
    pub fn catalog(&self, timeout: Duration) -> Result<Vec<AppInfo>, Error> {
        let deadline = Instant::now() + timeout;
        let poll = || {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                Err(Error::TimedOut)
            } else {
                Ok(left)
            }
        };
        let reply = self.read_rpc(json!({"operation":"catalog"}), &CallContext { poll: &poll })?;
        *self.permissions.lock().unwrap() = reply.get("permissions").cloned();
        array(&reply, "apps")?
            .iter()
            .map(|entry| {
                Ok(AppInfo {
                    app_id: string(entry, "bundle_id")?.into(),
                    app: parse_app(&entry["app"])?,
                    name: string(entry, "name")?.into(),
                })
            })
            .collect()
    }
    pub fn discover(&self, timeout: Duration) -> Result<Value, Error> {
        let deadline = Instant::now() + timeout;
        let poll = || {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                Err(Error::TimedOut)
            } else {
                Ok(left)
            }
        };
        let reply = self.read_rpc(
            json!({"operation":"discover_apps"}),
            &CallContext { poll: &poll },
        )?;
        if !reply["apps"].is_array() || !reply["coverage"].is_object() {
            return Err(Error::InvalidObservation);
        }
        Ok(reply)
    }
    pub fn resolve_target(
        &self,
        app_id: &str,
        timeout: Duration,
    ) -> Result<ApplicationTarget, Error> {
        let deadline = Instant::now() + timeout;
        let poll = || {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                Err(Error::TimedOut)
            } else {
                Ok(left)
            }
        };
        let reply = self.read_rpc(
            json!({"operation":"resolve_app","app_id":app_id}),
            &CallContext { poll: &poll },
        )?;
        Ok(ApplicationTarget {
            app_id: string(&reply, "app_id")?.into(),
            name: string(&reply, "name")?.into(),
            instances: array(&reply, "apps")?
                .iter()
                .map(|a| parse_app(&a["app"]))
                .collect::<Result<_, _>>()?,
        })
    }
    fn rpc(&self, request: Value, call: &CallContext<'_>) -> Result<Value, (Error, bool)> {
        self.scene.check().map_err(|error| (error, false))?;
        self.rpc_on(&self.worker, request, call)
    }

    fn rpc_on(
        &self,
        worker: &Worker,
        request: Value,
        call: &CallContext<'_>,
    ) -> Result<Value, (Error, bool)> {
        self.rpc_on_guarded(worker, request, call, None)
    }
    fn rpc_on_guarded(
        &self,
        worker: &Worker,
        mut request: Value,
        call: &CallContext<'_>,
        guard: Option<(&Arc<scroll_guard::Owner>, &Value)>,
    ) -> Result<Value, (Error, bool)> {
        if self.passive_reads || PASSIVE_CALL.get() {
            if !worker::passive_operation(&request) {
                return Err((passive_denial(), false));
            }
            request["_passive_read"] = json!(true);
        }
        let execution_scoped = request["_execution_foreground"] == true;
        let mut cursor_attempt = CursorAttempt {
            cursor: &self.cursor,
            operation: None,
        };
        let request_id = unique_generation();
        request["request_id"] = json!(request_id);
        if pointer_presentation::observes_operation(request["operation"].as_str()) {
            // scene_rpc already validated the retained target before this point.
            // Presentation never grants input admission or changes its outcome.
            if let Some(endpoint) = self.cursor.begin(call) {
                cursor_attempt.operation = Some(endpoint.operation);
                self.cursor_operation
                    .store(endpoint.operation, Ordering::Release);
                request["_cursor_endpoint"] = json!(endpoint);
            }
            let left = call.remaining().map_err(|error| (error, false))?;
            let mut candidates = overlay::discover_candidates(Instant::now() + left);
            if let Some(identity) = self.cursor.identity() {
                if !candidates.contains(&identity) {
                    candidates.push(identity);
                }
            }
            request["_overlay_candidates"] = json!(candidates);
        }
        let left = call
            .remaining()
            .map_err(|e| (e, false))?
            .min(Duration::from_secs(15));
        let deadline = Instant::now() + left;
        let wall = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| (failed(e), false))?
            + left;
        request["deadline_unix_ms"] = json!(wall.as_millis() as u64);
        let stop = std::sync::Mutex::new(None);
        let bytes = worker
            .call(request.to_string().as_bytes(), || {
                if let Some((owner, validation)) = guard {
                    let query = match owner.pending() {
                        Ok(query) => query,
                        Err(error) => {
                            owner.invalidate();
                            *stop.lock().unwrap() = Some(failed(error));
                            return Err(StopReason::Cancelled);
                        }
                    };
                    if let Some(query) = query {
                        // pending() returns an owned request: no pump/channel
                        // mutex remains held while entering this nested RPC.
                        let poll = || {
                            let left = call.remaining().and_then(|left| {
                                let left =
                                    left.min(deadline.saturating_duration_since(Instant::now()));
                                if left.is_zero() {
                                    Err(Error::TimedOut)
                                } else {
                                    Ok(left)
                                }
                            });
                            if left.is_err() {
                                self.stop_guard_scene(worker, owner);
                            }
                            left
                        };
                        let nested = CallContext { poll: &poll };
                        // Cooperative cancel/EOF follows scene -> resident order.
                        // A resident pipe/frame failure may retire itself inside
                        // Worker.call; that pre-existing bounded failure path
                        // keeps cleanup uncertainty instead of promising order.
                        let response =
                            match self.read_rpc(validation.clone(), &nested).and_then(|_| {
                                if execution_scoped
                                    && validation["operation"] != "validate_execution_focus"
                                {
                                    self.validate_execution_focus(
                                        &validation["target"],
                                        &nested,
                                        true,
                                        None,
                                    )
                                    .map_err(|(error, _)| error)?;
                                }
                                Ok(())
                            }) {
                                Ok(()) => json!({"ok":true}),
                                Err(error) => guard_error(error),
                            };
                        if query.respond(response).is_err() {
                            owner.invalidate();
                        }
                    }
                }
                match call.remaining() {
                    Ok(left) => {
                        let left = left.min(deadline.saturating_duration_since(Instant::now()));
                        if left.is_zero() {
                            if let Some((owner, _)) = guard {
                                owner.invalidate();
                            }
                            Err(StopReason::TimedOut)
                        } else {
                            Ok(left)
                        }
                    }
                    Err(error) => {
                        if let Some((owner, _)) = guard {
                            owner.invalidate();
                        }
                        *stop.lock().unwrap() = Some(error);
                        Err(StopReason::Cancelled)
                    }
                }
            })
            .map_err(|error| {
                let sent = error.request_may_have_been_sent;
                (transport_cause(error, stop.lock().unwrap().take()), sent)
            })?;
        let reply: Value =
            serde_json::from_slice(&bytes).map_err(|e| (retire_worker(worker, failed(e)), true))?;
        let reply = envelope_reply(&reply, request_id)
            .map_err(|error| (retire_worker(worker, error), true))?;
        if let Some(error) = native_cleanup_error(&reply) {
            self.cleanup_failure.lock().unwrap().get_or_insert(error);
        }
        if reply_error(&reply).is_none() {
            cursor_attempt.operation = None;
        }
        Ok(reply)
    }

    fn stop_guard_scene(&self, worker: &Worker, owner: &scroll_guard::Owner) {
        owner.invalidate();
        if let Err(error) = worker.stop() {
            // A cleanup error can coexist with a confirmed wait/reap. If the
            // OS could not terminate the owned scene at all, we still use the
            // existing bounded resident stop; neither cleanup is called proven.
            // Never prolong the original deadline or permit new input admission.
            let message = if worker.is_reaped() {
                format!("{error}")
            } else {
                format!("Scene process exit could not be confirmed before bounded resident cleanup: {error}")
            };
            let mut state = self.scene.state.lock().unwrap();
            state.failure.get_or_insert(Error::BackendFailed(message));
            state.closed = true;
        }
    }

    fn retire(&self, error: Error) -> Error {
        retire_worker(&self.worker, error)
    }
    fn read_rpc(&self, request: Value, call: &CallContext<'_>) -> Result<Value, Error> {
        let reply = self.rpc(request, call).map_err(|e| e.0)?;
        if reply.get("error").is_some_and(|e| !e.is_string()) {
            return Err(self.retire(Error::InvalidObservation));
        }
        if let Some(error) = reply_error(&reply) {
            Err(error)
        } else {
            Ok(reply)
        }
    }
    fn validate_execution_focus(
        &self,
        target: &Value,
        call: &CallContext<'_>,
        scene_callback: bool,
        requested_input: Option<&str>,
    ) -> Result<Value, (Error, bool)> {
        // This is a read-only admission check, not another focus attempt.
        let proof = self
            .rpc(
                json!({"operation":"validate_execution_focus","target":target,
                    "_execution_scope_callback":scene_callback, "requested_input":requested_input}),
                call,
            )
            .map_err(|(error, _)| (error, false))?;
        if let Some(error) = reply_error(&proof) {
            return Err((error, false));
        }
        if proof["scope_active"] != true {
            return Err((Error::InvalidObservation, false));
        }
        Ok(proof)
    }

    fn execution_input_rpc(
        &self,
        mut request: Value,
        call: &CallContext<'_>,
        mut send: impl FnMut(Value) -> Result<Value, (Error, bool)>,
    ) -> Result<Value, (Error, bool)> {
        // Reject before reserving a script lease, presenting a pointer,
        // consulting a directed route or preparing foreground ownership.
        if self.passive_reads {
            return Err((passive_denial(), false));
        }
        let operation = request["operation"].as_str().unwrap_or("").to_owned();
        // A focus request asks for the preparation effect itself. For other
        // operations, begin_execution_focus receives no key/text/pointer payload.
        let preparation_is_action = operation == "focus";
        let target = request["target"].clone();
        // Keep another MCP connection from inserting a focus change between
        // this script's click and typing. Reads do not require a reservation.
        let app = &target["app"];
        let key = (
            app["pid"]
                .as_u64()
                .and_then(|pid| u32::try_from(pid).ok())
                .ok_or((Error::InvalidObservation, false))?,
            app["generation"]
                .as_u64()
                .ok_or((Error::InvalidObservation, false))?,
        );
        {
            let mut script = self.script_input.lock().unwrap();
            if let std::collections::hash_map::Entry::Vacant(slot) = script.leases.entry(key) {
                let lease = worker::scene_lease::reserve_script(key.0, key.1)
                    .map_err(|message| (Error::NativeFailure {
                        code: "native_input_busy".into(),
                        message: format!("Could not reserve this app for input. Inspect the app after the other operation settles. {message}"),
                    }, false))?;
                slot.insert(lease);
            }
            script.prepare(&mut request);
        }
        let mut scope = if self.foreground_active.load(Ordering::Acquire) {
            match self.validate_execution_focus(&target, call, false, Some(&operation)) {
                Ok(scope) => Some(scope),
                Err(error) => {
                    // This action stopped before send(), independently of any
                    // earlier partial input in the same execution.
                    worker::trace_execution_refusal(&request);
                    return Err(error);
                }
            }
        } else {
            None
        };
        request["_defer_foreground"] = json!(true);
        request["_execution_foreground"] = json!(scope.is_some());
        let mut reply = send(request.clone())?;
        if reply.get("foreground_plan").is_some() {
            let Some(reason) = input_route::foreground_plan(&reply, &operation) else {
                // A malformed/contradictory action reply cannot certify that no
                // input was sent, even when it resembles a private plan.
                return Err((Error::InvalidObservation, true));
            };
            if scope.is_some() {
                return Err((Error::InvalidObservation, true));
            }
            // The first attempt proved no preparation or payload was sent. Its
            // short-lived scene has already exited before this resident foreground scope.
            let mut prepare = json!({"operation":"begin_execution_focus","target":target,
                "visual":input_route::plan_visual(reason, &operation),"reason":reason});
            if let Some(before) = request.get("_locator_before_ns") {
                prepare["_locator_before_ns"] = before.clone();
            }
            self.foreground_active.store(true, Ordering::Release);
            #[cfg(feature = "acceptance-trace")]
            let started = crate::acceptance_trace::now_us();
            let begun = self.rpc(prepare, call);
            #[cfg(feature = "acceptance-trace")]
            if !preparation_is_action {
                let confirmed = begun.as_ref().is_ok_and(|ack| {
                    ack["scope_active"] == true
                        && ack["dispatch"] == "dispatched"
                        && ack.get("error").is_none()
                });
                crate::acceptance_trace::prepare_focus(
                    started,
                    parse_target(&target).ok().as_ref(),
                    confirmed,
                );
            }
            let mut begun = begun.map_err(|(error, _)| (error, preparation_is_action))?;
            if begun.get("error").is_some() {
                if !preparation_is_action {
                    // Activation may have happened, but send() has not received
                    // the requested payload again. Keep that distinction even
                    // when preparation or its transport reports uncertainty.
                    begun["dispatch"] = json!("not_dispatched");
                    if let Some(message) = begun["message"].as_str() {
                        begun["message"] = json!(format!(
                            "Foreground preparation failed before requested input; no payload was sent. {message}"
                        ));
                    }
                    begun["delivery"] =
                        json!({"route":"foreground", "reason":"execution_scope_preparation"});
                }
                return Ok(begun);
            }
            if begun["scope_active"] != true || begun["dispatch"] != "dispatched" {
                return Err((Error::InvalidObservation, preparation_is_action));
            }
            scope = Some(
                self.validate_execution_focus(&target, call, false, Some(&operation))
                    .map_err(|(error, sent)| (error, sent || preparation_is_action))?,
            );
            request["_execution_foreground"] = json!(true);
            if reason == input_route::CHROME_HOVER_FOCUS {
                request["_require_directed_chrome_hover"] = json!(true);
            }
            reply = send(request)?;
            if reply.get("foreground_plan").is_some() {
                return Err((Error::InvalidObservation, true));
            }
        }
        if scope.is_some() {
            // Foreground ownership lasts for the script. It does not turn a
            // later addressed pointer action into physical cursor input.
            if !reply["delivery"].is_object() {
                reply["delivery"] = json!({"route":"foreground", "reason":"execution_scope"});
            }
        }
        Ok(reply)
    }

    fn action(&self, mut request: Value, call: &CallContext<'_>) -> ActionOutcome {
        let cue_target = matches!(request["operation"].as_str(), Some("press" | "set_value"))
            .then(|| request["target"].clone());
        if cue_target.is_some() {
            request["_semantic_presentation"] = json!(true);
            if let Some(own) = self.cursor.identity() {
                request["_overlay_candidates"] = json!([own]);
            }
        }
        let setter = request["operation"] == "set_value";
        let confirmation: Option<&[&str]> = match request["operation"].as_str() {
            Some("press") => Some(&["element_selected", "element_focused"]),
            Some("set_value") => Some(&["element_value_set"]),
            Some("select_option") => Some(&["option_selected"]),
            Some("focus") => Some(&["window_focused"]),
            Some("focus_app") => Some(&["application_focused"]),
            _ => None,
        };
        let reply = match self.execution_input_rpc(request, call, |request| self.rpc(request, call))
        {
            Ok(reply) => reply,
            Err((error, true)) => return ActionOutcome::unknown(error),
            Err((error, false)) => return ActionOutcome::rejected(error),
        };
        let mut outcome = confirmation
            .map(|expected| confirmed_action_reply(&reply, expected))
            .unwrap_or_else(|| action_reply(&reply));
        if outcome.dispatch == DispatchState::Dispatched
            && outcome.error.is_none()
            && matches!(&outcome.evidence, EffectEvidence::Confirmed(code) if code == "element_focused")
        {
            self.script_input.lock().unwrap().editor_confirmed = true;
        }
        if outcome.error == Some(Error::InvalidObservation) {
            outcome.error = Some(self.retire(Error::InvalidObservation));
        } else if let Some(cue) = cue_target.and_then(|target| {
            SemanticCue::from_receipt(&target, setter, &reply["_semantic_cue"], &outcome)
        }) {
            self.present_semantic_cue(cue, call);
        }
        outcome
    }

    fn present_semantic_cue(&self, cue: SemanticCue, call: &CallContext<'_>) {
        // Only after the exact receiver and the native outcome were validated.
        // Don't start a helper for a refusal, or wait on art at the script deadline.
        let deadline = Instant::now() + Duration::from_millis(400);
        let poll = || {
            self.scene.check()?;
            let left = call
                .remaining()?
                .saturating_sub(Duration::from_millis(250))
                .min(deadline.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                Err(Error::TimedOut)
            } else {
                Ok(left)
            }
        };
        if let Some(endpoint) = self.cursor.begin(&CallContext { poll: &poll }) {
            self.cursor_operation
                .store(endpoint.operation, Ordering::Release);
            if poll().is_ok() {
                if let Ok(mut emitter) = overlay::OverlayEmitter::connect(endpoint) {
                    let _ = emitter.emit(
                        cue.surface,
                        cue.point,
                        overlay::PointerRoute::Semantic,
                        overlay::PointerKind::Target,
                    );
                }
            }
        }
    }

    fn validate_window(&self, target: &Value, call: &CallContext<'_>) -> Result<Value, Error> {
        let reply = self.read_rpc(json!({"operation":"validate","target":target}), call)?;
        worker::validate_reply(&reply, target)
            .map_err(|error| reply_error(&error).unwrap_or(Error::InvalidObservation))?;
        Ok(reply)
    }

    fn scene_rpc(&self, request: Value, call: &CallContext<'_>) -> Result<Value, (Error, bool)> {
        self.scene_rpc_guarded(request, call, None)
    }
    fn scene_rpc_guarded(
        &self,
        request: Value,
        call: &CallContext<'_>,
        validation: Option<Value>,
    ) -> Result<Value, (Error, bool)> {
        if request["operation"] == "capture" {
            return self.scene_rpc_once(request, call, validation);
        }
        self.execution_input_rpc(request, call, |request| {
            self.scene_rpc_once(request, call, validation.clone())
        })
    }

    fn scene_rpc_once(
        &self,
        mut request: Value,
        call: &CallContext<'_>,
        validation: Option<Value>,
    ) -> Result<Value, (Error, bool)> {
        let original = request["target"].clone();
        let execution_scoped = request["_execution_foreground"] == true;
        let validation = validation.or_else(|| execution_scoped.then(||
            json!({"operation":"validate_execution_focus","target":original,"_execution_scope_callback":true})));
        // This first validation rejects stale refs before spawning a scene.
        let original_surface = self
            .validate_window(&original, call)
            .map_err(|error| (error, false))?;
        let guard = validation
            .as_ref()
            .map(|_| scroll_guard::Owner::new())
            .transpose()
            .map_err(|error| (failed(error), false))?;
        let scene = self
            .scene
            .start(|| {
                spawn_native_worker(
                    "--dtw-scene-worker",
                    self.passive_reads || PASSIVE_CALL.get(),
                )
            })
            .map_err(|error| (error, false))?;
        if let Some(guard) = &guard {
            self.scene
                .attach_guard(&scene.worker, guard.clone())
                .map_err(|error| (error, false))?;
            if execution_scoped {
                request["_execution_guard"] = guard.endpoint();
            }
            if validation
                .as_ref()
                .is_some_and(|proof| proof["operation"] != "validate_execution_focus")
            {
                request["_scroll_guard"] = guard.endpoint();
            }
        }
        let capture = request["operation"] == "capture";
        let result = (|| {
            // A scene registers only the selected surface in its own generation.
            // Revalidate the resident binding after acquisition to link both
            // identities without repeating optional app-wide discovery.
            let local = bind_scene_target(
                &original,
                original_surface["inset_sheet"] == true,
                |request| {
                    self.rpc_on(&scene.worker, request, call)
                        .map_err(|(error, _)| error)
                },
            )
            .map_err(|error| (error, false))?;
            let before = self
                .validate_window(&original, call)
                .map_err(|error| (error, false))?;
            request["target"] = local.clone();
            let reply = self.rpc_on_guarded(
                &scene.worker,
                request,
                call,
                guard.as_ref().zip(validation.as_ref()),
            )?;
            Ok((reply, local, before))
        })();
        // SCK can live until process exit, even after its reply. Resident
        // revalidation may need a fresh association proof child and must not
        // wait for the still-live Scene's global lease.
        let scene_worker = scene.worker.clone();
        let _ = scene.finish();
        // The owner retains cleanup failure on the independent diagnostic
        // channel. Never replace an original native/transport error with it.
        result.and_then(|(mut reply, local, before)| {
            if capture && reply.get("error").is_some_and(|error| !error.is_string()) {
                return Err((Error::InvalidObservation, false));
            }
            if capture
                && CaptureGeometryStage::from_reply(&reply).is_some()
                && (!scene_worker.is_reaped() || self.scene.cleanup_error().is_some())
            {
                // Preserve the original geometry failure and independent
                // cleanup diagnostic; an unretired SCK client cannot retry.
                return Err((reply_error(&reply).expect("geometry error"), false));
            }
            if capture && reply.get("error").is_none() {
                if reply["target"] != local {
                    return Err((Error::InvalidObservation, false));
                }
                if !scene_worker.is_reaped() {
                    return Err((
                        self.scene.cleanup_error().unwrap_or_else(|| {
                            Error::BackendFailed(
                                "Scene exit is unconfirmed; capture revalidation was not started"
                                    .into(),
                            )
                        }),
                        false,
                    ));
                }
                let after = self
                    .validate_window(&original, call)
                    .map_err(|error| (error, false))?;
                if let Some(error) = worker::capture_snapshot_error(
                    &before,
                    &after,
                    &reply["bounds"],
                    CaptureGeometryStage::Resident,
                ) {
                    if self.scene.cleanup_error().is_some() {
                        return Err((
                            reply_error(&error).expect("capture validation error"),
                            false,
                        ));
                    }
                    return Ok(error);
                }
                reply["target"] = original;
            }
            Ok(reply)
        })
    }
}

fn retire_worker(worker: &Worker, error: Error) -> Error {
    match worker.stop() {
        Ok(()) => error,
        Err(shutdown) => Error::BackendFailed(format!(
            "{error:?}; native worker shutdown failed: {shutdown}"
        )),
    }
}
fn bind_scene_target(
    original: &Value,
    inset_sheet: bool,
    bind: impl FnOnce(Value) -> Result<Value, Error>,
) -> Result<Value, Error> {
    let original = parse_target(original)?;
    let mut request = json!({"operation":"bind_window", "app":app_json(&original.app),
        "native_id":original.native_id});
    if inset_sheet {
        request["inset_sheet"] = json!(true);
    }
    let inventory = bind(request)?;
    if inventory
        .get("error")
        .is_some_and(|error| !error.is_string())
    {
        return Err(Error::InvalidObservation);
    }
    if let Some(error) = reply_error(&inventory) {
        return Err(error);
    }
    select_scene_target(&inventory, &target_json(&original))
}

fn select_scene_target(inventory: &Value, original: &Value) -> Result<Value, Error> {
    let original = parse_target(original)?;
    let coverage = &inventory["coverage"];
    if coverage["scope"] != "selected_surface" || coverage["association_probe_failures"] != 0 {
        return Err(Error::InvalidObservation);
    }
    // This private binding report describes one selected surface, not app-wide
    // discovery. Reuse count and row validation without publishing its scope.
    let report = parse_surface_inventory(coverage, true)?;
    if report.candidate_count != 1 || report.supported_count != 1 || report.excluded_count != 0 {
        return Err(Error::InvalidObservation);
    }
    let windows = parse_window_rows(inventory, &original.app, report.supported_count)?;
    if windows.len() != 1 {
        return Err(Error::InvalidObservation);
    }
    windows
        .into_iter()
        .find(|window| window.target.native_id == original.native_id)
        .map(|window| target_json(&window.target))
        .ok_or(Error::TargetChanged)
}
impl Backend for NativeBackend {
    type Binding = NativeBinding;
    fn bind_locator(
        binding: &mut NativeBinding,
        before: Option<Instant>,
        absent: Option<AbsentReceipt>,
    ) -> Result<(), Error> {
        if !cfg!(any(test, feature = "next-native"))
            || binding.semantic.is_none()
            || binding.locator.is_some()
        {
            return Err(Error::UnsupportedCapability);
        }
        binding.locator = Some(LocatorAdmission::new(before, absent)?);
        Ok(())
    }
    fn is_available(&self) -> bool {
        !self.worker.is_stopped()
    }
    fn is_reaped(&self) -> bool {
        self.worker.is_reaped()
            && self
                .scene
                .state
                .lock()
                .unwrap()
                .worker
                .as_ref()
                .is_none_or(|worker| worker.is_reaped())
    }
    fn finish_execution(&self) -> Result<(), Error> {
        let until = Instant::now() + Duration::from_millis(500);
        let request_id = unique_generation();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let request = json!({"operation":"end_execution", "request_id":request_id,
            "deadline_unix_ms":now.saturating_add(500)});
        let bytes = match self.worker.call(request.to_string().as_bytes(), || {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                Err(StopReason::TimedOut)
            } else {
                Ok(left)
            }
        }) {
            Ok(bytes) => bytes,
            Err(error) if error.kind == TransportErrorKind::Stopped => {
                self.foreground_active.store(false, Ordering::Release);
                if self.is_reaped() && self.cleanup_error().is_none() {
                    self.script_input.lock().unwrap().settle()?;
                }
                return self
                    .worker
                    .cleanup_error()
                    .map_or(Ok(()), |error| Err(transport_error(error)));
            }
            Err(error) => return Err(transport_error(error)),
        };
        let envelope = serde_json::from_slice(&bytes).map_err(failed)?;
        let reply = envelope_reply(&envelope, request_id)?;
        if let Some(error) = reply_error(&reply) {
            return Err(error);
        }
        if reply["ended"] != true {
            return Err(Error::InvalidObservation);
        }
        self.foreground_active.store(false, Ordering::Release);
        self.script_input.lock().unwrap().settle()
    }
    fn cleanup_error(&self) -> Option<Error> {
        self.cleanup_failure
            .lock()
            .unwrap()
            .clone()
            .or_else(|| self.scene.cleanup_error())
            .or_else(|| self.worker.cleanup_error().map(transport_error))
    }
    fn shutdown(&self) -> Result<(), Error> {
        let scene = self.scene.close();
        let native = self.worker.stop().map_err(transport_error);
        self.cursor
            .hide(self.cursor_operation.swap(0, Ordering::AcqRel));
        if scene.is_ok() && native.is_ok() {
            self.script_input.lock().unwrap().settle()?;
        }
        match (scene, native) {
            (Err(scene), Err(native)) => Err(failed(format!("{scene:?}; {native:?}"))),
            (Err(error), _) | (_, Err(error)) => Err(error),
            _ => self
                .cleanup_failure
                .lock()
                .unwrap()
                .clone()
                .map_or(Ok(()), Err),
        }
    }
    fn stamp(&self) -> ProviderStamp {
        self.stamp.clone()
    }
    fn supports(&self, capability: Capability) -> bool {
        Self::supports_capability(capability)
    }
    fn coverage(&self) -> &'static str {
        COVERAGE
    }
    fn conditions(&self) -> &'static [&'static str] {
        CONDITIONS
    }
    fn launch_application(&self, app_id: &str, call: &CallContext<'_>) -> ApplicationLaunch {
        if self.passive_reads {
            return ApplicationLaunch {
                outcome: ActionOutcome::rejected(passive_denial()),
                instances: vec![],
            };
        }
        // Resolve a canonical bundle path before taking the launch lease. The
        // native call resolves afresh under that lease and never repeats launch.
        let resolved = match self.read_rpc(json!({"operation":"resolve_app","app_id":app_id}), call)
        {
            Ok(value) => value,
            Err(error) => {
                return ApplicationLaunch {
                    outcome: ActionOutcome::rejected(error),
                    instances: vec![],
                }
            }
        };
        let request = json!({"operation":"launch_app","app_id":app_id,"application_key":resolved["bundle_path"]});
        let reply = match self.rpc(request, call) {
            Ok(value) => value,
            Err((error, dispatched)) => {
                return ApplicationLaunch {
                    outcome: if dispatched {
                        ActionOutcome::unknown(error)
                    } else {
                        ActionOutcome::rejected(error)
                    },
                    instances: vec![],
                }
            }
        };
        let mut outcome = lifecycle_reply(&reply, "application_running");
        let instances = if outcome.error.is_none() {
            match array(&reply, "apps")
                .and_then(|apps| apps.iter().map(|a| parse_app(&a["app"])).collect())
            {
                Ok(instances) => instances,
                Err(error) => {
                    outcome = ActionOutcome::unknown(error);
                    vec![]
                }
            }
        } else {
            vec![]
        };
        ApplicationLaunch { outcome, instances }
    }
    fn focus_application(&self, app: &AppInstance, call: &CallContext<'_>) -> ActionOutcome {
        self.action(
            json!({"operation":"focus_app","target":{"app":app_json(app)}}),
            call,
        )
    }
    fn keypress_application(
        &self,
        app: &AppInstance,
        keys: &[String],
        call: &CallContext<'_>,
    ) -> ActionOutcome {
        self.action(
            json!({"operation":"keypress_app","target":{"app":app_json(app)},"keys":keys}),
            call,
        )
    }
    fn quit_application(&self, app: &AppInstance, call: &CallContext<'_>) -> ActionOutcome {
        match self.execution_input_rpc(
            json!({"operation":"quit_app","target":{"app":app_json(app)}}),
            call,
            |request| self.rpc(request, call),
        ) {
            Ok(value) => lifecycle_reply(&value, "application_exited"),
            Err((error, true)) => ActionOutcome::unknown(error),
            Err((error, false)) => ActionOutcome::rejected(error),
        }
    }
    fn application_exited(&self, app: &AppInstance, call: &CallContext<'_>) -> Result<bool, Error> {
        self.read_rpc(
            json!({"operation":"application_exited","app":app_json(app)}),
            call,
        )?["exited"]
            .as_bool()
            .ok_or(Error::InvalidObservation)
    }
    fn close_window(&self, target: &WindowTarget, call: &CallContext<'_>) -> ActionOutcome {
        match self.execution_input_rpc(
            json!({"operation":"close_window","target":target_json(target)}),
            call,
            |request| self.rpc(request, call),
        ) {
            Ok(value) => lifecycle_reply(&value, "window_closed"),
            Err((error, true)) => ActionOutcome::unknown(error),
            Err((error, false)) => ActionOutcome::rejected(error),
        }
    }
    fn windows(&self, app: &AppInstance, call: &CallContext<'_>) -> Result<WindowInventory, Error> {
        let result = self.read_rpc(json!({"operation":"windows","app":app_json(app)}), call)?;
        parse_window_inventory(&result, app)
    }
    fn supported_window_wait_states(&self) -> &'static [WindowWaitState] {
        &WindowWaitState::ALL
    }
    fn probe_window_state(
        &self,
        target: &WindowTarget,
        state: WindowWaitState,
        call: &CallContext<'_>,
    ) -> Result<WindowStateProbe, Error> {
        let reply = self.read_rpc(json!({"operation":"probe_window_state", "target":target_json(target), "state":state.as_str()}), call)?;
        parse_window_state_probe(&reply, &target.app)
    }
    fn observe(
        &self,
        target: &WindowTarget,
        call: &CallContext<'_>,
    ) -> Result<BackendObservation<NativeBinding>, Error> {
        self.observe_page(target, &ObserveQuery::default(), call)
    }
    fn observe_page(
        &self,
        target: &WindowTarget,
        query: &ObserveQuery,
        call: &CallContext<'_>,
    ) -> Result<BackendObservation<NativeBinding>, Error> {
        self.observe_scoped(target, query, ObserveScope::Window, None, call)
    }
    fn supports_observe_scope(&self, scope: ObserveScopeKind) -> bool {
        match scope {
            ObserveScopeKind::NamedWindow | ObserveScopeKind::Descendants => {
                cfg!(any(test, feature = "next-native"))
            }
            ObserveScopeKind::Window
            | ObserveScopeKind::Menu
            | ObserveScopeKind::Subtree
            | ObserveScopeKind::Region => true,
        }
    }
    fn observe_scoped(
        &self,
        target: &WindowTarget,
        query: &ObserveQuery,
        scope: ObserveScope,
        source: Option<&NativeBinding>,
        call: &CallContext<'_>,
    ) -> Result<BackendObservation<NativeBinding>, Error> {
        if !self.supports_observe_scope(scope.kind()) {
            return Err(Error::UnsupportedCapability);
        }
        let native_scope = match scope {
            ObserveScope::Window => json!({"kind":"window"}),
            ObserveScope::NamedWindow => json!({"kind":"named_window"}),
            ObserveScope::PressedWindow => json!({"kind":"named_window", "after_press":true}),
            ObserveScope::Menu => json!({"kind":"menu"}),
            ObserveScope::Subtree(element) | ObserveScope::Descendants(element) => {
                json!({"kind":scope.kind().as_str(),"binding":source.and_then(|b|b.semantic.as_ref()).ok_or(Error::InvalidObservation)?,"element":element.0})
            }
            ObserveScope::Region(region) => {
                let (bounds, width, height) = source
                    .and_then(|b| b.pixels.as_ref())
                    .ok_or(Error::InvalidObservation)?;
                let (x, y) = bound_pixel_point(
                    bounds,
                    *width,
                    *height,
                    PixelPoint {
                        x: region.x,
                        y: region.y,
                    },
                )?;
                let w = bounds[2].as_f64().ok_or(Error::InvalidObservation)? * region.width
                    / *width as f64;
                let h = bounds[3].as_f64().ok_or(Error::InvalidObservation)? * region.height
                    / *height as f64;
                json!({"kind":"region","bounds":bounds,"rect":[x,y,w,h]})
            }
        };
        let reply = self.read_rpc(
            json!({"operation":"observe","target":target_json(target),
                "query":{"role":query.role,"text":query.text,"limit":query.limit,"scope":native_scope}}),
            call,
        )?;
        // Construct the guard before parsing the rest so invalid replies still release it.
        let binding = NativeBinding {
            locator: None,
            worker: self.worker.clone(),
            semantic: Some(string(&reply, "binding")?.into()),
            pixels: None,
        };
        let page = parse_discovery_page(&reply)?;
        Ok(BackendObservation {
            target: page.target,
            elements: page.elements,
            image: None,
            discovery: Some(page.discovery),
            binding,
        })
    }
    fn group_hints(
        &self,
        target: &WindowTarget,
        binding: &NativeBinding,
        elements: [ElementId; 2],
        call: &CallContext<'_>,
    ) -> Result<Option<[String; 2]>, Error> {
        if !cfg!(any(test, feature = "next-native")) {
            return Ok(None);
        }
        let result = self.read_rpc(
            json!({"operation":"group_hints","target":target_json(target),
            "binding":binding.semantic.as_ref().ok_or(Error::InvalidObservation)?,
            "elements":elements.map(|id|id.0)}),
            call,
        )?;
        if parse_target(&result["target"])? != *target {
            return Err(Error::TargetChanged);
        }
        result
            .get("groups")
            .map(|groups| {
                serde_json::from_value(groups.clone()).map_err(|_| Error::InvalidObservation)
            })
            .transpose()
    }
    fn read_text(
        &self,
        target: &WindowTarget,
        binding: &NativeBinding,
        request: TextRequest,
        call: &CallContext<'_>,
    ) -> Result<BackendTextPage, Error> {
        let reply = self.read_rpc(json!({"operation":"read_text","target":target_json(target),
            "binding":binding.semantic.as_ref().ok_or(Error::InvalidObservation)?,"element":request.element.0,
            "offset":request.offset,"limit":request.limit}), call)?;
        if reply["unit"] != "utf16" {
            return Err(Error::InvalidObservation);
        }
        Ok(BackendTextPage {
            target: parse_target(&reply["target"])?,
            page: TextPage {
                text: string(&reply, "text")?.into(),
                offset: u32::try_from(number(&reply, "offset")?).map_err(failed)?,
                total_length: u32::try_from(number(&reply, "total_length")?).map_err(failed)?,
                next_offset: if reply["next_offset"].is_null() {
                    None
                } else {
                    Some(u32::try_from(number(&reply, "next_offset")?).map_err(failed)?)
                },
            },
        })
    }
    fn continue_observation(
        &self,
        target: &WindowTarget,
        binding: &NativeBinding,
        call: &CallContext<'_>,
    ) -> Result<BackendObservationPage, Error> {
        let token = binding.semantic.as_ref().ok_or(Error::InvalidObservation)?;
        let reply = self.read_rpc(
            json!({"operation":"observe_next","target":target_json(target),"binding":token}),
            call,
        )?;
        if reply["binding"].as_str() != Some(token.as_str()) {
            return Err(Error::InvalidObservation);
        }
        parse_discovery_page(&reply)
    }
    fn press(
        &self,
        target: &WindowTarget,
        binding: &NativeBinding,
        element: ElementId,
        call: &CallContext<'_>,
    ) -> ActionOutcome {
        let Some(token) = &binding.semantic else {
            return ActionOutcome::rejected(Error::InvalidObservation);
        };
        self.action(binding.locator_request(json!({"operation":"press","target":target_json(target),"binding":token,"element":element.0})),call)
    }
    fn supports_type_text_target(&self) -> bool {
        true
    }
    fn has_confirmed_editor(&self) -> bool {
        self.script_input.lock().unwrap().editor_confirmed
    }
    fn type_text_at(
        &self,
        target: &WindowTarget,
        binding: &NativeBinding,
        element: ElementId,
        text: &str,
        call: &CallContext<'_>,
    ) -> ActionOutcome {
        let Some(token) = &binding.semantic else {
            return ActionOutcome::rejected(Error::InvalidObservation);
        };
        self.action(
            json!({"operation":"type_text","target":target_json(target),
            "binding":token,"element":element.0,"text":text}),
            call,
        )
    }
    fn visual_sample(
        &self,
        target: &WindowTarget,
        semantic: Option<&NativeBinding>,
        pixels: Option<&NativeBinding>,
        elements: &[ElementId],
        call: &CallContext<'_>,
    ) -> Result<VisualSample, Error> {
        if !cfg!(any(test, feature = "next-native")) {
            return Err(Error::UnsupportedCapability);
        }
        let token = semantic
            .map(|binding| binding.semantic.as_deref().ok_or(Error::InvalidObservation))
            .transpose()?;
        let reply = self.read_rpc(
            json!({"operation":"visual_sample","target":target_json(target),
            "binding":token, "elements":elements.iter().map(|id| id.0).collect::<Vec<_>>()}),
            call,
        )?;
        let sample = parse_visual(&reply)?;
        if reply["stack_token"] != "clear" {
            // SCK requests use the normal, leased one-shot capture worker.
            let proof = self
                .scene_rpc(
                    json!({"operation":"capture", "target":target_json(target),
                "_visual_probe":reply["stack_token"]}),
                    call,
                )
                .map_err(|(e, _)| e)?;
            if let Some(error) = reply_error(&proof) {
                return Err(error);
            }
            if proof["transparent"] != true
                || proof["target"] != target_json(target)
                || visual_rect(&proof["bounds"])? != sample.surface.bounds
            {
                return Err(Error::StaleObservation);
            }
        }
        if let Some(pixels) = pixels {
            let (bounds, _, _) = pixels.pixels.as_ref().ok_or(Error::InvalidObservation)?;
            if visual_rect(bounds)? != sample.surface.bounds {
                return Err(Error::StaleObservation);
            }
        }
        Ok(sample)
    }
    fn capture(
        &self,
        target: &WindowTarget,
        call: &CallContext<'_>,
    ) -> Result<BackendObservation<NativeBinding>, Error> {
        self.capture_window(target, call, CapturePolicy::Fresh)
    }
    fn capture_for_frame(
        &self,
        target: &WindowTarget,
        call: &CallContext<'_>,
    ) -> Result<BackendObservation<NativeBinding>, Error> {
        self.capture_window(target, call, CapturePolicy::FrameCheck)
    }
    fn click(
        &self,
        target: &WindowTarget,
        binding: &NativeBinding,
        point: PixelPoint,
        call: &CallContext<'_>,
    ) -> ActionOutcome {
        self.click_with_options(target, binding, point, ClickOptions::default(), call)
    }
    fn click_with_options(
        &self,
        target: &WindowTarget,
        binding: &NativeBinding,
        point: PixelPoint,
        options: ClickOptions,
        call: &CallContext<'_>,
    ) -> ActionOutcome {
        if !options.modifiers.is_empty() {
            return ActionOutcome::rejected(Error::NativeFailure {
                code: "unsupported_capability".into(),
                message: "Modified clicks can change macOS session modifier state".into(),
            });
        }
        let Some((bounds, width, height)) = &binding.pixels else {
            return ActionOutcome::rejected(Error::InvalidObservation);
        };
        let (screen_x, screen_y) = match bound_pixel_point(bounds, *width, *height, point) {
            Ok(point) => point,
            Err(error) => return ActionOutcome::rejected(error),
        };
        let scene = self.scene_rpc(
            json!({"operation":"click","target":target_json(target),"bounds":bounds,
                "screen_x":screen_x,"screen_y":screen_y,"button":options.button.as_str(),
                "count":options.count}),
            call,
        );
        match scene {
            Ok(reply) => action_reply(&reply),
            Err((error, true)) => ActionOutcome::unknown(error),
            Err((error, false)) => ActionOutcome::rejected(error),
        }
    }
    fn pointer_gesture(
        &self,
        target: &WindowTarget,
        binding: &NativeBinding,
        gesture: &PointerGesture,
        call: &CallContext<'_>,
    ) -> ActionOutcome {
        let Some((bounds, width, height)) = &binding.pixels else {
            return ActionOutcome::rejected(Error::InvalidObservation);
        };
        let path = gesture
            .points()
            .iter()
            .map(|p| {
                bound_pixel_point(bounds, *width, *height, *p).map(|(x, y)| json!({"x":x,"y":y}))
            })
            .collect::<Result<Vec<_>, _>>();
        let path = match path {
            Ok(path) if !path.is_empty() => path,
            Ok(_) => return ActionOutcome::rejected(Error::InvalidPoint),
            Err(e) => return ActionOutcome::rejected(e),
        };
        let op = match gesture {
            PointerGesture::Move(_) => "move",
            PointerGesture::Drag(_) => "drag",
        };
        match self.scene_rpc(
            json!({"operation":op,"target":target_json(target),"bounds":bounds,
            "screen_x":path[0]["x"],"screen_y":path[0]["y"],"path":path}),
            call,
        ) {
            Ok(reply) => action_reply(&reply),
            Err((e, true)) => ActionOutcome::unknown(e),
            Err((e, false)) => ActionOutcome::rejected(e),
        }
    }
    fn supports_scroll_anchor(&self, kind: ObservationKind) -> bool {
        matches!(kind, ObservationKind::Pixels | ObservationKind::Semantic)
    }
    fn scroll_at(
        &self,
        target: &WindowTarget,
        binding: &NativeBinding,
        scroll: ScrollRequest,
        call: &CallContext<'_>,
    ) -> ActionOutcome {
        let original = target_json(target);
        let mut request = json!({"operation":"scroll","target":original,
            "delta_x":scroll.delta_x,"delta_y":scroll.delta_y});
        let validation = match scroll.anchor {
            ScrollAnchor::Pixels(point) => {
                let Some((bounds, width, height)) = &binding.pixels else {
                    return ActionOutcome::rejected(Error::InvalidObservation);
                };
                let (x, y) = match bound_pixel_point(bounds, *width, *height, point) {
                    Ok(point) => point,
                    Err(error) => return ActionOutcome::rejected(error),
                };
                request["bounds"] = bounds.clone();
                request["screen_x"] = json!(x);
                request["screen_y"] = json!(y);
                None
            }
            ScrollAnchor::Element(element) => {
                let Some(token) = &binding.semantic else {
                    return ActionOutcome::rejected(Error::InvalidObservation);
                };
                let mut proof = json!({"operation":"resolve_scroll_anchor","target":original,
                    "binding":token,"element":element.0});
                let resolved = match self.read_rpc(proof.clone(), call) {
                    Ok(value) => value,
                    Err(error) => return ActionOutcome::rejected(error),
                };
                if worker::validate_reply(&resolved, &original).is_err()
                    || !["screen_x", "screen_y"]
                        .iter()
                        .all(|key| resolved[key].as_f64().is_some_and(f64::is_finite))
                    || resolved["element_bounds"].as_array().is_none_or(|values| {
                        values.len() != 4
                            || values
                                .iter()
                                .any(|value| value.as_f64().is_none_or(|value| !value.is_finite()))
                    })
                {
                    return ActionOutcome::rejected(self.retire(Error::InvalidObservation));
                }
                proof["operation"] = json!("validate_scroll_anchor");
                for key in ["bounds", "screen_x", "screen_y", "element_bounds"] {
                    proof[key] = resolved[key].clone();
                    request[key] = resolved[key].clone();
                }
                Some(proof)
            }
        };
        match self.scene_rpc_guarded(request, call, validation) {
            Ok(reply) => action_reply(&reply),
            Err((error, true)) => ActionOutcome::unknown(error),
            Err((error, false)) => ActionOutcome::rejected(error),
        }
    }
    fn input(
        &self,
        target: &WindowTarget,
        input: &WindowInput,
        call: &CallContext<'_>,
    ) -> ActionOutcome {
        let mut request = match input {
            WindowInput::Focus => json!({"operation":"focus"}),
            WindowInput::TypeText { text } => json!({"operation":"type_text","text":text}),
            WindowInput::Keypress { keys } => json!({"operation":"keypress","keys":keys}),
            WindowInput::InvokeMenu { path } => json!({"operation":"invoke_menu","path":path}),
            WindowInput::Scroll { delta_x, delta_y } => {
                json!({"operation":"scroll","delta_x":delta_x,"delta_y":delta_y})
            }
        };
        request["target"] = target_json(target);
        if matches!(input, WindowInput::Scroll { .. }) {
            return match self.scene_rpc(request, call) {
                Ok(reply) => action_reply(&reply),
                Err((error, true)) => ActionOutcome::unknown(error),
                Err((error, false)) => ActionOutcome::rejected(error),
            };
        }
        self.action(request, call)
    }
    fn show_menu(
        &self,
        target: &WindowTarget,
        binding: &NativeBinding,
        element: ElementId,
        call: &CallContext<'_>,
    ) -> ActionOutcome {
        let Some(token) = &binding.semantic else {
            return ActionOutcome::rejected(Error::InvalidObservation);
        };
        self.action(
            json!({"operation":"show_menu","target":target_json(target),"binding":token,
                   "element":element.0}),
            call,
        )
    }
    fn select_option(
        &self,
        target: &WindowTarget,
        binding: &NativeBinding,
        element: ElementId,
        option: &str,
        call: &CallContext<'_>,
    ) -> ActionOutcome {
        let Some(token) = &binding.semantic else {
            return ActionOutcome::rejected(Error::InvalidObservation);
        };
        self.action(
            json!({"operation":"select_option","target":target_json(target),"binding":token,
                   "element":element.0,"option":option}),
            call,
        )
    }
    fn set_value(
        &self,
        target: &WindowTarget,
        binding: &NativeBinding,
        element: ElementId,
        value: &str,
        call: &CallContext<'_>,
    ) -> ActionOutcome {
        let Some(token) = &binding.semantic else {
            return ActionOutcome::rejected(Error::InvalidObservation);
        };
        self.action(
            binding.locator_request(
                json!({"operation":"set_value","target":target_json(target),"binding":token,
                           "element":element.0,"value":value}),
            ),
            call,
        )
    }
}
fn guard_error(error: Error) -> Value {
    match error {
        Error::NativeFailure { code, message } => json!({"error":code,"message":message}),
        Error::TimedOut => {
            json!({"error":"deadline_exceeded","message":"Scroll anchor validation deadline elapsed"})
        }
        Error::Cancelled | Error::Closed => {
            json!({"error":"native_stopping","message":"Scroll anchor validation cancelled"})
        }
        other => json!({"error":"scroll_anchor_unavailable","message":format!("{other:?}")}),
    }
}
fn bound_pixel_point(
    bounds: &Value,
    width: u32,
    height: u32,
    point: PixelPoint,
) -> Result<(f64, f64), Error> {
    let values = bounds
        .as_array()
        .filter(|values| values.len() == 4)
        .ok_or(Error::InvalidObservation)?;
    let coords = values
        .iter()
        .map(|value| value.as_f64().filter(|value| value.is_finite()))
        .collect::<Option<Vec<_>>>()
        .ok_or(Error::InvalidObservation)?;
    if width == 0 || height == 0 || coords[2] <= 0.0 || coords[3] <= 0.0 {
        return Err(Error::InvalidObservation);
    }
    if !point.x.is_finite()
        || !point.y.is_finite()
        || point.x < 0.0
        || point.y < 0.0
        || point.x >= width as f64
        || point.y >= height as f64
    {
        return Err(Error::InvalidPoint);
    }
    let x = coords[0] + point.x / width as f64 * coords[2];
    let y = coords[1] + point.y / height as f64 * coords[3];
    if !x.is_finite() || !y.is_finite() {
        return Err(Error::InvalidPoint);
    }
    Ok((x, y))
}
fn native_cleanup_error(reply: &Value) -> Option<Error> {
    let cleanup = reply.get("cleanup_error")?;
    if cleanup["error"] == "permission_required" {
        return reply_error(cleanup);
    }
    Some(Error::NativeFailure {
        code: cleanup["code"]
            .as_str()
            .or_else(|| cleanup["error"].as_str())
            .unwrap_or("cleanup_failed")
            .into(),
        message: cleanup["message"]
            .as_str()
            .unwrap_or("Native resource cleanup could not be confirmed")
            .into(),
    })
}
fn envelope_reply(reply: &Value, request_id: u64) -> Result<Value, Error> {
    if reply["request_id"].as_u64() != Some(request_id) || !reply["result"].is_object() {
        Err(Error::InvalidObservation)
    } else {
        Ok(reply["result"].clone())
    }
}
fn parse_delivery(value: Option<&Value>) -> Result<Option<InputDelivery>, ()> {
    let Some(value) = value else { return Ok(None) };
    let object = value.as_object().ok_or(())?;
    let route = match object.get("route").and_then(Value::as_str) {
        Some("semantic") => Some(InputRoute::Semantic),
        Some("background") => Some(InputRoute::Background),
        Some("foreground") => Some(InputRoute::Foreground),
        None if value["route"].is_null() => None,
        _ => return Err(()),
    };
    let reason = match object.get("reason") {
        Some(Value::String(reason)) if reason.len() <= 2048 => Some(reason.clone()),
        None | Some(Value::Null) => None,
        _ => return Err(()),
    };
    Ok(Some(InputDelivery { route, reason }))
}

/// Optional native evidence from the retained AX receiver; not a public receipt
/// field. Only exact window-owned semantic actions can present this cue.
#[derive(serde::Deserialize)]
struct SemanticCue {
    #[serde(flatten)]
    surface: overlay::OverlayTarget,
    point: [f64; 2],
}
impl SemanticCue {
    fn from_receipt(
        target: &Value,
        setter: bool,
        proof: &Value,
        outcome: &ActionOutcome,
    ) -> Option<Self> {
        if outcome.error.is_some()
            || outcome.dispatch != DispatchState::Dispatched
            || outcome.delivery.as_ref()?.route != Some(InputRoute::Semantic)
            || (setter
                && !matches!(&outcome.evidence, EffectEvidence::Confirmed(s) if s == "element_value_set"))
        {
            return None;
        }
        let cue: Self = serde_json::from_value(proof.clone()).ok()?;
        (u64::from(cue.surface.pid) == target["app"]["pid"].as_u64()?
            && cue.surface.birth == target["app"]["generation"].as_u64()?
            && u64::from(cue.surface.window) == target["native_id"].as_u64()?
            && overlay::valid_position(&cue.surface, cue.point))
        .then_some(cue)
    }
}

fn lifecycle_reply(reply: &Value, expected: &str) -> ActionOutcome {
    if reply["evidence"] == "confirmed"
        && reply["postcondition"] == expected
        && reply.get("error").is_none()
    {
        let dispatch = match reply["dispatch"].as_str() {
            Some("dispatched") => DispatchState::Dispatched,
            Some("not_dispatched") => DispatchState::NotDispatched,
            _ => return ActionOutcome::unknown(Error::InvalidObservation),
        };
        return ActionOutcome {
            delivery: None,
            dispatch,
            evidence: EffectEvidence::Confirmed(expected.into()),
            error: None,
        };
    }
    action_reply(reply)
}
fn confirmed_action_reply(reply: &Value, expected: &[&str]) -> ActionOutcome {
    if reply["evidence"] == "mismatch"
        && expected.contains(&"element_value_set")
        && reply["error"] == "value_mismatch"
        && reply["dispatch"] == "dispatched"
    {
        let mut dispatch = reply.clone();
        dispatch["evidence"] = json!("unverified");
        let mut outcome = action_reply(&dispatch);
        if outcome.dispatch == DispatchState::Dispatched {
            outcome.evidence = crate::backends::value_mismatch_evidence();
        }
        return outcome;
    }
    if reply["evidence"] != "confirmed" {
        return action_reply(reply);
    }
    let postcondition = reply["postcondition"].as_str().unwrap_or("");
    if !expected.contains(&postcondition) || reply["dispatch"] != "dispatched" {
        return ActionOutcome::unknown(Error::InvalidObservation);
    }
    let mut dispatch = reply.clone();
    dispatch["evidence"] = json!("unverified");
    let mut outcome = action_reply(&dispatch);
    if outcome.dispatch == DispatchState::Dispatched && outcome.error.is_none() {
        outcome.evidence = EffectEvidence::Confirmed(postcondition.into());
    }
    outcome
}

fn action_reply(reply: &Value) -> ActionOutcome {
    let dispatch = match reply["dispatch"].as_str() {
        Some("not_dispatched") => DispatchState::NotDispatched,
        Some("dispatched") => DispatchState::Dispatched,
        Some("unknown") => DispatchState::Unknown,
        _ => return ActionOutcome::unknown(Error::InvalidObservation),
    };
    let error = reply_error(reply);
    if reply["evidence"] != "unverified"
        || reply.get("error").is_some_and(|e| !e.is_string())
        || (dispatch == DispatchState::NotDispatched && error.is_none())
    {
        return ActionOutcome::unknown(Error::InvalidObservation);
    }
    let delivery = match parse_delivery(reply.get("delivery")) {
        Ok(delivery) => delivery,
        Err(()) => return ActionOutcome::unknown(Error::InvalidObservation),
    };
    ActionOutcome {
        delivery,
        dispatch,
        evidence: EffectEvidence::Unverified,
        error,
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_target_refusal_keeps_its_reason_and_stable_protocol_code() {
        let native = json!({"error":"target_changed","message":"Selected window surface is no longer available"});
        let error = reply_error(&native).unwrap();
        assert_eq!(
            error,
            Error::NativeFailure {
                code: "target_changed".into(),
                message: native["message"].as_str().unwrap().into()
            }
        );
        assert_eq!(
            crate::app_protocol::wire::core_error(&error).code,
            "target_changed"
        );
        assert_eq!(
            reply_error(&json!({"error":"target_changed"})),
            Some(Error::TargetChanged)
        );
    }

    #[test]
    fn semantic_cue_needs_the_original_window_and_accepted_action() {
        let target = json!({"native_id":5,"app":{"pid":7,"generation":11}});
        let proof = json!({"window":5,"pid":7,"birth":11,"bounds":[-100,0,90,40],"point":[-60,20]});
        let reply = json!({"dispatch":"dispatched","evidence":"unverified","delivery":{"route":"semantic"}});
        let press = action_reply(&reply);
        assert!(SemanticCue::from_receipt(&target, false, &proof, &press).is_some());
        assert!(SemanticCue::from_receipt(&target, true, &proof, &press).is_none());
        let confirmed = ActionOutcome {
            evidence: EffectEvidence::Confirmed("element_value_set".into()),
            ..press.clone()
        };
        assert!(SemanticCue::from_receipt(&target, true, &proof, &confirmed).is_some());
        for (key, value) in [
            ("window", json!(6)),
            ("pid", json!(6)),
            ("birth", json!(10)),
            ("point", json!([0, 20])),
        ] {
            let mut invalid = proof.clone();
            invalid[key] = value;
            assert!(SemanticCue::from_receipt(&target, false, &invalid, &press).is_none());
        }
        for (key, value) in [
            ("dispatch", json!("unknown")),
            ("error", json!("target_changed")),
            ("delivery", json!({"route":"foreground"})),
        ] {
            let mut invalid = reply.clone();
            invalid[key] = value;
            assert!(
                SemanticCue::from_receipt(&target, false, &proof, &action_reply(&invalid))
                    .is_none()
            );
        }
    }

    #[test]
    fn lifecycle_confirmation_requires_the_exact_native_fact() {
        for dispatch in ["dispatched", "not_dispatched"] {
            let valid =
                json!({"dispatch":dispatch,"evidence":"confirmed","postcondition":"window_closed"});
            assert_eq!(
                lifecycle_reply(&valid, "window_closed").evidence,
                EffectEvidence::Confirmed("window_closed".into())
            );
            // Ordinary input cannot smuggle a confirmed lifecycle fact.
            assert_eq!(action_reply(&valid).dispatch, DispatchState::Unknown);
        }
        for invalid in [
            json!({"dispatch":"unknown","evidence":"confirmed","postcondition":"window_closed"}),
            json!({"dispatch":"dispatched","evidence":"confirmed","postcondition":"application_exited"}),
            json!({"dispatch":"dispatched","evidence":"confirmed","postcondition":"window_closed","error":null}),
            json!({"dispatch":"not_dispatched","evidence":"unverified"}),
        ] {
            assert_eq!(
                lifecycle_reply(&invalid, "window_closed").dispatch,
                DispatchState::Unknown
            );
        }
        let pending = lifecycle_reply(
            &json!({"dispatch":"dispatched","evidence":"unverified"}),
            "application_exited",
        );
        assert_eq!(pending.dispatch, DispatchState::Dispatched);
        assert_eq!(pending.evidence, EffectEvidence::Unverified);
    }

    fn capture_target() -> WindowTarget {
        WindowTarget {
            app: AppInstance {
                identity: AppIdentity("capture.app".into()),
                pid: 21,
                generation: 30,
            },
            native_id: 42,
            generation: 55,
        }
    }
    fn capture_validation(target: &WindowTarget, bounds: Value) -> Value {
        json!({"target":target_json(target),"surface_owner":{"pid":21,"generation":30},"bounds":bounds})
    }

    #[test]
    fn fresh_capture_rechecks_same_target_and_live_budget_then_only_returns_new_image() {
        for stage in [CaptureGeometryStage::Scene, CaptureGeometryStage::Resident] {
            let target = capture_target();
            let budget = AtomicU64::new(2000);
            let poll = || Ok(Duration::from_millis(budget.load(Ordering::SeqCst)));
            let call = CallContext { poll: &poll };
            let mut attempts = 0;
            let before = capture_validation(&target, json!([1, 2, 300, 400]));
            let after = capture_validation(&target, json!([2, 3, 300, 400]));
            let result = capture_reply(&target,&call,CapturePolicy::Fresh,|request,context| {
                attempts += 1;
                assert_eq!(request,json!({"operation":"capture","target":target_json(&target)}));
                assert!(std::ptr::eq(context,&call),"capture replaced the caller's live deadline");
                if attempts == 1 {
                    assert_eq!(context.remaining(),Ok(Duration::from_millis(2000)));
                    budget.store(900,Ordering::SeqCst);
                    let mut moved = worker::capture_snapshot_error(&before,&after,&before["bounds"],stage).unwrap();
                    moved["png"] = json!("obsolete-first-frame");
                    Ok(moved)
                } else {
                    assert_eq!(context.remaining(),Ok(Duration::from_millis(900)));
                    assert!(worker::capture_snapshot_error(&after,&after,&after["bounds"],stage).is_none());
                    Ok(json!({"target":target_json(&target),"bounds":after["bounds"],"png":"fresh-second-frame"}))
                }
            }).unwrap();
            assert_eq!(attempts, 2);
            assert_eq!(result["png"], "fresh-second-frame");
            assert_eq!(result["bounds"], after["bounds"]);
        }
    }

    #[test]
    fn frame_check_rejects_even_a_transient_capture_geometry_change() {
        let target = capture_target();
        let poll = || Ok(Duration::from_secs(1));
        let call = CallContext { poll: &poll };
        for stage in [CaptureGeometryStage::Scene, CaptureGeometryStage::Resident] {
            let mut attempts = 0;
            let result = capture_reply(&target, &call, CapturePolicy::FrameCheck, |_, _| {
                attempts += 1;
                Ok(if attempts == 1 {
                    stage.reply()
                } else {
                    json!({"png":"returned-to-original-bounds"})
                })
            });
            assert_eq!(attempts, 1);
            assert_eq!(result, Err(reply_error(&stage.reply()).unwrap()));
        }
    }

    #[test]
    fn fresh_capture_owner_change_is_not_a_geometry_retry_even_when_bounds_also_change() {
        let target = capture_target();
        let poll = || Ok(Duration::from_secs(1));
        let call = CallContext { poll: &poll };
        let before = capture_validation(&target, json!([1, 2, 300, 400]));
        for field in ["pid", "generation"] {
            let mut after = capture_validation(&target, json!([2, 3, 300, 400]));
            after["surface_owner"][field] = json!(999);
            let mut attempts = 0;
            let result = capture_reply(&target, &call, CapturePolicy::Fresh, |_, _| {
                attempts += 1;
                Ok(worker::capture_snapshot_error(
                    &before,
                    &after,
                    &before["bounds"],
                    CaptureGeometryStage::Scene,
                )
                .unwrap())
            });
            assert_eq!(
                result,
                Err(Error::NativeFailure {
                    code: "target_changed".into(),
                    message: "Window identity or surface owner changed during capture validation"
                        .into(),
                })
            );
            assert_eq!(attempts, 1);
        }
    }

    #[test]
    fn fresh_capture_never_retries_stale_timeout_permission_or_unclassified_reply() {
        let target = capture_target();
        let poll = || Ok(Duration::from_secs(1));
        let call = CallContext { poll: &poll };
        for reply in [
            json!({"error":"stale_observation","message":"Old observation"}),
            json!({"error":"deadline_exceeded","message":"Original deadline"}),
            json!({"error":"permission_denied","message":"Screen recording permission missing"}),
            json!({"error":"capture_geometry_changed","message":"Untyped geometry text"}),
            json!({"error":"capture_geometry_changed","message":"Unknown stage","details":{"capture_stage":"other"}}),
            json!({"error":"capture_geometry_changed","message":"Unknown effect","details":{"capture_stage":"scene"},"dispatch":"unknown"}),
        ] {
            let expected = reply_error(&reply).unwrap();
            let mut attempts = 0;
            let result = capture_reply(&target, &call, CapturePolicy::Fresh, |_, _| {
                attempts += 1;
                Ok(reply.clone())
            });
            assert_eq!(result, Err(expected));
            assert_eq!(attempts, 1);
        }
        for (error, sent) in [
            (Error::StaleObservation, false),
            (Error::TimedOut, true),
            (Error::Cancelled, true),
            (Error::TargetChanged, false),
            (
                reply_error(&CaptureGeometryStage::Scene.reply()).unwrap(),
                true,
            ),
        ] {
            let mut attempts = 0;
            let result = capture_reply(&target, &call, CapturePolicy::Fresh, |_, _| {
                attempts += 1;
                Err((error.clone(), sent))
            });
            assert_eq!(result, Err(error));
            assert_eq!(
                attempts, 1,
                "transport uncertainty must not become another read"
            );
        }
    }

    #[test]
    fn fresh_capture_second_failure_retains_its_stage_and_never_publishes_old_frame() {
        let target = capture_target();
        let poll = || Ok(Duration::from_secs(1));
        let call = CallContext { poll: &poll };
        for second in [
            CaptureGeometryStage::Resident.reply(),
            json!({"error":"target_changed","message":"Owner replaced before second frame"}),
        ] {
            let mut attempts = 0;
            let result = capture_reply(&target, &call, CapturePolicy::Fresh, |_, _| {
                attempts += 1;
                if attempts == 1 {
                    let mut first = CaptureGeometryStage::Scene.reply();
                    first["png"] = json!("obsolete-first-frame");
                    Ok(first)
                } else {
                    Ok(second.clone())
                }
            });
            assert_eq!(result, Err(reply_error(&second).unwrap()));
            assert_eq!(attempts, 2);
        }
    }

    #[test]
    fn fresh_capture_checks_cancellation_and_original_deadline_before_second_read() {
        let target = capture_target();
        for interruption in [Error::Cancelled, Error::TimedOut] {
            let interrupted = AtomicBool::new(false);
            let poll = || {
                if interrupted.load(Ordering::SeqCst) {
                    Err(interruption.clone())
                } else {
                    Ok(Duration::from_secs(1))
                }
            };
            let call = CallContext { poll: &poll };
            let mut attempts = 0;
            let result = capture_reply(&target, &call, CapturePolicy::Fresh, |_, _| {
                attempts += 1;
                interrupted.store(true, Ordering::SeqCst);
                Ok(CaptureGeometryStage::Scene.reply())
            });
            assert_eq!(result, Err(interruption));
            assert_eq!(attempts, 1);
        }
    }

    #[test]
    fn window_wait_provider_parses_only_explicit_scoped_proofs() {
        let app = AppInstance {
            identity: AppIdentity("wait.app".into()),
            pid: 42,
            generation: 7,
        };
        let target = WindowTarget {
            app: app.clone(),
            native_id: 2,
            generation: 3,
        };
        let valid = json!({"status":"matched", "kind":"sheet", "relation":"child_modal",
            "windows":[{"target":target_json(&target),"title":"","onscreen":true}]});
        assert!(matches!(
            parse_window_state_probe(&valid, &app),
            Ok(WindowStateProbe::Window(_))
        ));
        assert_eq!(
            parse_window_state_probe(&json!({"status":"closed"}), &app),
            Ok(WindowStateProbe::Closed)
        );
        assert!(
            parse_window_state_probe(&json!({"status":"pending","reason":"unknown"}), &app)
                .is_err()
        );
        for invalid in [
            json!({"status":"matched","kind":"sheet","relation":"child_modal","windows":[]}),
            json!({"status":"missing"}),
            json!({"status":"matched","kind":"guessed_dialog","relation":"child_modal","windows":valid["windows"]}),
        ] {
            assert!(parse_window_state_probe(&invalid, &app).is_err());
        }
        let mut wrong = valid;
        wrong["windows"][0]["target"]["app"]["pid"] = json!(43);
        assert_eq!(parse_window_state_probe(&wrong, &app), Err(Error::WrongApp));
        assert_eq!(
            NativeBackend::description()["supported_window_wait_states"],
            json!(["dialog", "unblocked", "closed"])
        );
    }

    #[test]
    fn scroll_pixel_binding_uses_image_scale_and_negative_screen_origin() {
        let bounds = json!([-1200.0, -100.0, 800.0, 600.0]);
        assert_eq!(
            bound_pixel_point(&bounds, 1600, 1200, PixelPoint { x: 200.0, y: 100.0 }),
            Ok((-1100.0, -50.0))
        );
        assert_eq!(
            bound_pixel_point(&bounds, 1600, 1200, PixelPoint { x: 1600.0, y: 0.0 }),
            Err(Error::InvalidPoint)
        );
        assert_eq!(
            bound_pixel_point(&bounds, 0, 1200, PixelPoint { x: 0.0, y: 0.0 }),
            Err(Error::InvalidObservation)
        );
        assert_eq!(
            bound_pixel_point(
                &bounds,
                1600,
                1200,
                PixelPoint {
                    x: f64::NAN,
                    y: 0.0
                }
            ),
            Err(Error::InvalidPoint)
        );
    }

    #[test]
    fn scroll_guard_cancel_releases_scene_before_resident_shutdown() {
        // Nested polling must stop the Scene before the resident, even when
        // paired input cleanup reports failure after the Scene is reaped.
        for cleanup_fails in [false, true] {
            let path = std::env::temp_dir().join(format!(
                "dtw-scroll-order-{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir(&path).unwrap();
            let prelude = format!(
                r#"
import sys,json,signal,time,pathlib,fcntl,socket
root=pathlib.Path({})
lock=open(root/'coordination','w')
def note(value):
 with open(root/'events','a') as log: log.write(value+'\n')
"#,
                json!(path.to_str().unwrap())
            );
            let scene_code = format!(
                r#"{prelude}
fcntl.flock(lock,fcntl.LOCK_SH)
def stop(signum,frame):
 fcntl.flock(lock,fcntl.LOCK_UN)
 note('scene-released')
 sys.exit({})
signal.signal(signal.SIGTERM,stop)
for line in sys.stdin:
 request=json.loads(line); guard=request['_scroll_guard']
 stream=socket.socket(socket.AF_UNIX,socket.SOCK_STREAM);stream.connect(guard['path'])
 stream.sendall((json.dumps({{'command':'check','token':guard['token']}})+'\n').encode())
 stream.recv(8192)
 while True:time.sleep(.01)
"#,
                if cleanup_fails { 74 } else { 0 }
            );
            let resident_code = format!(
                r#"{prelude}
def stop(signum,frame):
 note('resident-stopping')
 fcntl.flock(lock,fcntl.LOCK_EX)
 note('resident-ended')
 sys.exit({})
signal.signal(signal.SIGTERM,stop)
for line in sys.stdin:
 note('resident-reading')
 while True:time.sleep(.01)
"#,
                if cleanup_fails { 74 } else { 0 }
            );
            let backend = NativeBackend {
                passive_reads: false,
                worker: Arc::new(scene_fixture(&resident_code).unwrap()),
                scene: SceneOwner::default(),
                stamp: ProviderStamp {
                    id: "guard-order".into(),
                    generation: 1,
                },
                cleanup_failure: Mutex::new(None),
                script_input: Mutex::default(),
                foreground_active: AtomicBool::new(true),
                permissions: Mutex::new(None),
                cursor: Arc::new(CursorSession::default()),
                cursor_operation: AtomicU64::new(0),
            };
            let scene = backend.scene.start(|| scene_fixture(&scene_code)).unwrap();
            let owner = scroll_guard::Owner::new().unwrap();
            backend
                .scene
                .attach_guard(&scene.worker, owner.clone())
                .unwrap();
            let until = Instant::now() + Duration::from_secs(3);
            let poll = || {
                if std::fs::read_to_string(path.join("events"))
                    .unwrap_or_default()
                    .contains("resident-reading")
                {
                    Err(Error::Cancelled) // Includes session cancellation / input EOF.
                } else {
                    let left = until.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        Err(Error::TimedOut)
                    } else {
                        Ok(left)
                    }
                }
            };
            let outcome = backend.rpc_on_guarded(
                &scene.worker,
                json!({"operation":"guard_fixture","_scroll_guard":owner.endpoint()}),
                &CallContext { poll: &poll },
                Some((&owner, &json!({"operation":"validate_scroll_anchor"}))),
            );
            assert!(
                matches!(outcome, Err((Error::Cancelled, true))),
                "{outcome:?}"
            );
            assert!(scene.worker.is_reaped());
            assert!(backend.worker.is_reaped());
            assert_eq!(scene.worker.cleanup_error().is_some(), cleanup_fails);
            assert_eq!(backend.worker.cleanup_error().is_some(), cleanup_fails);
            let events = std::fs::read_to_string(path.join("events")).unwrap();
            assert_eq!(
                events.lines().collect::<Vec<_>>(),
                [
                    "resident-reading",
                    "scene-released",
                    "resident-stopping",
                    "resident-ended"
                ]
            );
            assert_eq!(scene.finish().is_err(), cleanup_fails);
            if cleanup_fails {
                assert!(backend.scene.check().is_err());
            }
            drop(backend);
            std::fs::remove_dir_all(path).unwrap();
        }
    }

    #[test]
    fn stopped_execution_owner_clears_local_monitor_state() {
        let backend = NativeBackend {
            passive_reads: false,
            worker: Arc::new(scene_fixture("import sys\nfor line in sys.stdin: pass\n").unwrap()),
            scene: SceneOwner::default(),
            stamp: ProviderStamp {
                id: "focus-finalizer".into(),
                generation: 1,
            },
            cleanup_failure: Mutex::new(None),
            cursor: Arc::new(CursorSession::default()),
            cursor_operation: AtomicU64::new(0),
            script_input: Mutex::default(),
            foreground_active: AtomicBool::new(true),
            permissions: Mutex::new(None),
        };
        backend.worker.stop().unwrap();
        assert_eq!(backend.finish_execution(), Ok(()));
        backend.foreground_active.store(false, Ordering::Release);
        assert_eq!(backend.finish_execution(), Ok(()));
    }

    #[test]
    fn ending_execution_preserves_original_error_and_read_access() {
        let backend = NativeBackend {
            passive_reads: false,
            worker: Arc::new(scene_fixture(r#"import sys,json
for line in sys.stdin:
 r=json.loads(line)
 if r['operation']=='end_execution':
  assert 'ownership_cap_unix_ms' not in r
  result={'ended':True}
 elif r['operation']=='validate_execution_focus':
  result={'scope_active':True}
 elif r['operation']=='keypress':
  result={'dispatch':'unknown','evidence':'unverified','error':'ax_unavailable','message':'AXWindows busy','delivery':{'route':'foreground'}}
 else:
  result={'fresh_read':True}
 print(json.dumps({'request_id':r['request_id'],'result':result}),flush=True)
"#).unwrap()),
            scene: SceneOwner::default(),
            stamp: ProviderStamp { id: "focus-retirement".into(), generation: 1 },
            cleanup_failure: Mutex::new(None),
            cursor: Arc::new(CursorSession::default()),
            cursor_operation: AtomicU64::new(0),
            script_input: Mutex::default(),
            foreground_active: AtomicBool::new(true),
            permissions: Mutex::new(None),
        };
        let poll = || Ok(Duration::from_secs(2));
        let call = CallContext { poll: &poll };
        let original = backend.action(json!({"operation":"keypress","target":{"app":{"pid":std::process::id(),"generation":unique_generation()}}}), &call);
        assert_eq!(original.dispatch, DispatchState::Unknown);
        assert_eq!(
            original.error,
            Some(Error::NativeFailure {
                code: "ax_unavailable".into(),
                message: "AXWindows busy".into()
            })
        );
        assert_eq!(backend.finish_execution(), Ok(()));
        assert!(!backend.foreground_active.load(Ordering::Acquire));
        assert_eq!(backend.cleanup_error(), None);
        assert!(backend.is_available());
        assert_eq!(
            backend
                .read_rpc(json!({"operation":"read"}), &call)
                .unwrap()["fresh_read"],
            true
        );
        assert_eq!(original.dispatch, DispatchState::Unknown);
        backend.shutdown().unwrap();
    }

    #[test]
    fn dispatched_postcondition_failure_preserves_receipt_and_keeps_worker_usable() {
        let backend = NativeBackend {
            passive_reads: false,
            worker: Arc::new(scene_fixture(r#"import json,sys
presses=0
for line in sys.stdin:
 r=json.loads(line)
 if r['operation']=='press':
  presses+=1
  assert presses==1, 'Never replay an acknowledged focus action'
  result={'dispatch':'dispatched','evidence':'unverified','error':'text_focus_unconfirmed','message':'Exact text receiver was not proven','delivery':{'route':'semantic','reason':'native_semantic_action'}}
 elif r['operation']=='stats':
  result={'presses':presses}
 elif r['operation']=='end_execution':
  result={'ended':True}
 else: raise AssertionError('Unexpected operation: '+r['operation'])
 print(json.dumps({'request_id':r['request_id'],'result':result}),flush=True)
"#).unwrap()),
            scene: SceneOwner::default(),
            stamp: ProviderStamp { id: "positive-focus-receipt".into(), generation: 1 },
            cleanup_failure: Mutex::new(None),
            cursor: Arc::new(CursorSession::default()),
            cursor_operation: AtomicU64::new(0),
            script_input: Mutex::default(),
            foreground_active: AtomicBool::new(false),
            permissions: Mutex::new(None),
        };
        let poll = || Ok(Duration::from_secs(2));
        let call = CallContext { poll: &poll };
        let outcome = backend.action(json!({"operation":"press","target":{"app":{"pid":std::process::id(),"generation":unique_generation()}}}), &call);
        assert_eq!(outcome.dispatch, DispatchState::Dispatched);
        assert_eq!(outcome.evidence, EffectEvidence::Unverified);
        assert_eq!(
            outcome.error,
            Some(Error::NativeFailure {
                code: "text_focus_unconfirmed".into(),
                message: "Exact text receiver was not proven".into(),
            })
        );
        let delivery = outcome.delivery.unwrap();
        assert_eq!(delivery.route, Some(InputRoute::Semantic));
        assert_eq!(delivery.reason.as_deref(), Some("native_semantic_action"));
        assert!(backend.is_available());
        assert!(!backend.worker.is_reaped());
        assert_eq!(backend.cleanup_error(), None);
        assert_eq!(
            backend
                .read_rpc(json!({"operation":"stats"}), &call)
                .unwrap()["presses"],
            1
        );
        assert_eq!(backend.finish_execution(), Ok(()));
        assert!(backend.is_available());
        backend.shutdown().unwrap();
    }

    #[test]
    fn permission_failure_preserves_guidance_without_claiming_dispatch() {
        let native = json!({"dispatch":"not_dispatched","evidence":"unverified",
            "error":"permission_required","message":"Grant the host named by macOS",
            "details":{"capability":"screen_recording","restart_may_be_required":true,
                "host":{"name":"Example Harness","bundle_id":"test.host"}}});
        let outcome = action_reply(&native);
        assert_eq!(outcome.dispatch, DispatchState::NotDispatched);
        assert_eq!(outcome.evidence, EffectEvidence::Unverified);
        let wire = crate::app_protocol::wire::core_error(outcome.error.as_ref().unwrap());
        assert_eq!(wire.code, "permission_required");
        let details = wire.details.unwrap();
        assert_eq!(details["capability"], "screen_recording");
        assert_eq!(details["host"]["name"], "Example Harness");
        assert_eq!(details["host"]["source"], "process_ancestry_hint");
        assert_eq!(details["restart_may_be_required"], true);
        assert_eq!(details["retryable"], true);
    }

    #[test]
    fn missing_access_is_explicit_without_discarding_window_server_inventory() {
        let mut value = associated_inventory_fixture();
        value["coverage"]["accessibility_available"] = json!(false);
        let report = parse_inventory_report(&value["coverage"], true).unwrap();
        assert!(report
            .diagnostics
            .counters
            .contains(&("accessibility_available".into(), 0)));
        value["coverage"]["accessibility_available"] = json!("unknown");
        assert!(parse_inventory_report(&value["coverage"], true).is_err());
    }

    #[test]
    fn action_keeps_native_route_without_claiming_effect() {
        for route in ["semantic", "background", "foreground"] {
            let reply = json!({"dispatch":"dispatched","evidence":"unverified",
                "delivery":{"route":route,"reason":"test_reason"}});
            let result = action_reply(&reply);
            assert_eq!(result.dispatch, DispatchState::Dispatched);
            assert_eq!(result.evidence, EffectEvidence::Unverified);
            let delivery = result.delivery.unwrap();
            assert_eq!(delivery.route.unwrap().as_str(), route);
            assert_eq!(delivery.reason.as_deref(), Some("test_reason"));
        }
    }

    #[test]
    fn malformed_route_metadata_never_fabricates_delivery() {
        for delivery in [
            json!({"route":"guessed"}),
            json!({"route":true}),
            json!({"route":"foreground","reason":false}),
        ] {
            let result = action_reply(
                &json!({"dispatch":"dispatched","evidence":"unverified","delivery":delivery}),
            );
            assert_eq!(result, ActionOutcome::unknown(Error::InvalidObservation));
        }
    }

    #[test]
    fn cleanup_failure_survives_an_independent_primary_action_error() {
        let backend = NativeBackend {
            passive_reads: false,
            worker: Arc::new(scene_fixture("import sys,json\nfor line in sys.stdin:\n r=json.loads(line);print(json.dumps({'request_id':r['request_id'],'result':{'dispatch':'unknown','evidence':'unverified','error':'input_failed','message':'original action error','cleanup_error':{'error':'input_release_failed','message':'release failed'}}}),flush=True)").unwrap()),
            scene: SceneOwner::default(),
            cleanup_failure: Mutex::new(None),
            cursor: Arc::new(CursorSession::default()),
            cursor_operation: AtomicU64::new(0),
            script_input: Mutex::default(),
            foreground_active: AtomicBool::new(false),
            permissions: Mutex::new(None),
            stamp: ProviderStamp { id:"cleanup-test".into(),generation:1 },
        };
        let poll = || Ok(Duration::from_secs(2));
        let outcome = backend.action(
            json!({"operation":"keypress","target":{"app":{"pid":std::process::id(),"generation":unique_generation()}}}),
            &CallContext { poll: &poll },
        );
        assert_eq!(
            outcome.error,
            Some(Error::NativeFailure {
                code: "input_failed".into(),
                message: "original action error".into()
            })
        );
        assert_eq!(
            backend.cleanup_error(),
            Some(Error::NativeFailure {
                code: "input_release_failed".into(),
                message: "release failed".into()
            })
        );
        assert_eq!(
            native_cleanup_error(
                &json!({"cleanup_error":{"code":"cleanup_failed","message":"CUA release failed"}})
            ),
            Some(Error::NativeFailure {
                code: "cleanup_failed".into(),
                message: "CUA release failed".into()
            })
        );
    }

    fn scene_fixture(code: &str) -> Result<Worker, Error> {
        Worker::spawn(std::path::Path::new("python3"), &["-u", "-c", code]).map_err(transport_error)
    }

    fn echo_scene() -> Result<Worker, Error> {
        scene_fixture(
            "import sys\nfor line in sys.stdin:\n sys.stdout.write(line); sys.stdout.flush()",
        )
    }

    fn assert_gone(worker: &Worker) {
        assert_eq!(unsafe { libc::kill(worker.id() as i32, 0) }, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
    }

    #[test]
    fn scene_owner_reaps_before_a_new_scene_can_start() {
        let owner = SceneOwner::default();
        let scene = owner.start(echo_scene).unwrap();
        let worker = scene.worker.clone();
        assert!(matches!(owner.start(echo_scene), Err(Error::Busy)));
        scene.finish().unwrap();
        assert_gone(&worker);
        let next = owner.start(echo_scene).unwrap();
        let next_worker = next.worker.clone();
        drop(next); // Unwinding/early return uses the same cleanup path.
        assert_gone(&next_worker);
        assert!(owner.state.lock().unwrap().worker.is_none());
    }

    #[test]
    fn closing_scene_owner_reaps_and_prevents_late_spawn() {
        let owner = SceneOwner::default();
        let scene = owner.start(echo_scene).unwrap();
        let worker = scene.worker.clone();
        owner.close().unwrap();
        assert_gone(&worker);
        assert!(matches!(
            owner.start(|| panic!("closed owner spawned")),
            Err(Error::Closed)
        ));
        drop(scene);
    }

    #[test]
    fn close_racing_spawn_cannot_lose_the_published_child() {
        use std::sync::mpsc;
        let owner = Arc::new(SceneOwner::default());
        let (started, starting) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let (closing, closed) = mpsc::channel();
        let starter_owner = owner.clone();
        let starter = std::thread::spawn(move || {
            let scene = starter_owner
                .start(|| {
                    started.send(()).unwrap();
                    wait.recv().unwrap();
                    echo_scene()
                })
                .unwrap();
            let worker = scene.worker.clone();
            // Keep the child registered until the concurrent close consumes it.
            closed.recv().unwrap();
            assert_gone(&worker);
            drop(scene);
        });
        starting.recv().unwrap();
        let closer_owner = owner.clone();
        let closer = std::thread::spawn(move || {
            closer_owner.close().unwrap();
            closing.send(()).unwrap();
        });
        release.send(()).unwrap();
        starter.join().unwrap();
        closer.join().unwrap();
        assert!(matches!(owner.check(), Err(Error::Closed)));
    }

    #[test]
    fn failed_scene_cleanup_keeps_owner_and_closes_admission() {
        let owner = SceneOwner::default();
        let scene = owner
            .start(|| scene_fixture("import sys\nsys.stdin.readline()\nsys.exit(74)"))
            .unwrap();
        let worker = scene.worker.clone();
        assert!(worker.call(b"{}", || Ok(Duration::from_secs(2))).is_err());
        let original = scene.finish().unwrap_err();
        assert_gone(&worker);
        assert!(owner
            .state
            .lock()
            .unwrap()
            .worker
            .as_ref()
            .is_some_and(|held| Arc::ptr_eq(held, &worker)));
        assert_eq!(owner.check(), Err(original.clone()));
        assert_eq!(owner.cleanup_error(), Some(original.clone()));
        assert_eq!(owner.close(), Err(original.clone()));
        assert!(owner
            .start(|| panic!("cleanup failure admitted a new child"))
            .is_err());
        let backend = NativeBackend {
            passive_reads: false,
            worker: Arc::new(echo_scene().unwrap()),
            scene: owner,
            cleanup_failure: Mutex::new(None),
            cursor: Arc::new(CursorSession::default()),
            cursor_operation: AtomicU64::new(0),
            script_input: Mutex::default(),
            foreground_active: AtomicBool::new(false),
            permissions: Mutex::new(None),
            stamp: ProviderStamp {
                id: "cleanup-test".into(),
                generation: 1,
            },
        };
        assert_eq!(backend.cleanup_error(), Some(original.clone()));
        assert_eq!(backend.shutdown(), Err(original.clone()));
        assert_eq!(backend.cleanup_error(), Some(original));
    }

    #[test]
    fn resident_worker_cleanup_error_is_visible_without_a_scene() {
        let backend = NativeBackend {
            passive_reads: false,
            worker: Arc::new(
                scene_fixture("import sys\nsys.stdin.readline()\nsys.exit(74)").unwrap(),
            ),
            scene: SceneOwner::default(),
            cleanup_failure: Mutex::new(None),
            cursor: Arc::new(CursorSession::default()),
            cursor_operation: AtomicU64::new(0),
            script_input: Mutex::default(),
            foreground_active: AtomicBool::new(false),
            permissions: Mutex::new(None),
            stamp: ProviderStamp {
                id: "resident-cleanup-test".into(),
                generation: 1,
            },
        };
        assert_eq!(backend.cleanup_error(), None);
        assert!(backend
            .worker
            .call(b"{}", || Ok(Duration::from_secs(2)))
            .is_err());
        let original = transport_error(backend.worker.cleanup_error().unwrap());
        assert_eq!(backend.scene.cleanup_error(), None);
        assert_eq!(backend.cleanup_error(), Some(original.clone()));
        assert_eq!(backend.shutdown(), Err(original.clone()));
        assert_eq!(backend.cleanup_error(), Some(original));
    }

    fn selected_scene_inventory(targets: &[Value], associated: bool) -> Value {
        let n = targets.len();
        let same_pid = if associated { 0 } else { n };
        json!({"windows":targets.iter().map(|target| json!({"target":target,"title":"Fixture","onscreen":true})).collect::<Vec<_>>(),
            "coverage":{"scope":"selected_surface","associated_count":if associated { n } else { 0 },
                "association_complete":false,"association_probe_failures":0,"association_error_codes":[],
                "diagnostics":{"cg_app_raw":same_pid,"supported_count":same_pid,
                    "excluded_unavailable_surface":0,"excluded_zero_area":0,"invalid_metadata":0,"duplicate_id":0}}})
    }

    #[test]
    fn scene_binding_requests_only_the_selected_surface() {
        let original = json!({"app":{"identity":"example.app","pid":21,"generation":30},
            "native_id":42,"generation":55});
        let mut local = original.clone();
        local["generation"] = json!(99); // Scene generation is deliberately independent.
        for (associated, inset_sheet) in [(false, false), (true, false), (false, true)] {
            let result = bind_scene_target(&original, inset_sheet, |request| {
                let mut expected =
                    json!({"operation":"bind_window", "app":original["app"], "native_id":42});
                if inset_sheet {
                    expected["inset_sheet"] = json!(true);
                }
                assert_eq!(request, expected);
                Ok(selected_scene_inventory(&[local.clone()], associated))
            });
            assert_eq!(result, Ok(local.clone()));
        }
    }

    #[test]
    fn scene_binding_preserves_native_and_transport_errors_without_another_request() {
        let original = json!({"app":{"identity":"example.app","pid":21,"generation":30},
            "native_id":42,"generation":55});
        for error in [Error::TimedOut, Error::Cancelled, Error::TargetChanged] {
            assert_eq!(
                bind_scene_target(&original, false, |_| Err(error.clone())),
                Err(error)
            );
        }
        assert_eq!(
            bind_scene_target(&original, false, |_| Ok(
                json!({"error":"target_changed", "message":"Selected surface closed"})
            )),
            Err(Error::NativeFailure {
                code: "target_changed".into(),
                message: "Selected surface closed".into()
            })
        );
        assert_eq!(
            bind_scene_target(&original, false, |_| Ok(
                json!({"error":{"code":"target_changed"}})
            )),
            Err(Error::InvalidObservation)
        );
        assert!(bind_scene_target(&json!({}), false, |_| panic!(
            "Malformed target cannot start scene discovery"
        ))
        .is_err());
    }

    #[test]
    fn scene_target_selection_requires_the_same_app_and_one_exact_native_id() {
        let original = json!({"app":{"identity":"example.app","pid":21,"generation":30},
            "native_id":42,"generation":55});
        let mut local = original.clone();
        local["generation"] = json!(99);
        let inventory = |targets: &[Value]| selected_scene_inventory(targets, false);
        assert_eq!(
            select_scene_target(&inventory(&[local.clone()]), &original),
            Ok(local.clone())
        );
        assert_eq!(
            select_scene_target(&inventory(&[]), &original),
            Err(Error::InvalidObservation)
        );
        assert_eq!(
            select_scene_target(&inventory(&[local.clone(), local.clone()]), &original),
            Err(Error::InvalidObservation)
        );
        for (field, value) in [
            ("identity", json!("other.app")),
            ("pid", json!(22)),
            ("generation", json!(31)),
        ] {
            let mut wrong_app = local.clone();
            wrong_app["app"][field] = value;
            assert_eq!(
                select_scene_target(&inventory(&[wrong_app]), &original),
                Err(Error::WrongApp)
            );
        }
        let mut wrong_window = local.clone();
        wrong_window["native_id"] = json!(43);
        assert_eq!(
            select_scene_target(&inventory(&[wrong_window.clone()]), &original),
            Err(Error::TargetChanged)
        );
        assert_eq!(
            select_scene_target(&inventory(&[local.clone(), wrong_window]), &original),
            Err(Error::InvalidObservation)
        );
        for field in ["native_id", "generation"] {
            let mut invalid = local.clone();
            invalid[field] = json!(0);
            assert_eq!(
                select_scene_target(&inventory(&[invalid]), &original),
                Err(Error::InvalidObservation)
            );
        }
        let selected = inventory(&[local]);
        assert!(parse_window_inventory(&selected, &parse_app(&original["app"]).unwrap()).is_err());
        for scope in [
            "same_pid_application_surfaces",
            "application_and_proven_associated_surfaces",
        ] {
            let mut broad = selected.clone();
            broad["coverage"]["scope"] = json!(scope);
            assert_eq!(
                select_scene_target(&broad, &original),
                Err(Error::InvalidObservation)
            );
        }
        let mut partial = selected;
        partial["coverage"]["association_probe_failures"] = json!(1);
        partial["coverage"]["association_error_codes"] = json!([-25204]);
        assert_eq!(
            select_scene_target(&partial, &original),
            Err(Error::InvalidObservation)
        );
    }

    #[test]
    fn inventory_requires_structured_evidence_and_never_interprets_message_text() {
        let mut coverage = json!({"scope":"same_pid_layer_zero_standard_ax_windows","complete":false,
            "window_server_count":6,"supported_count":0,"ax_id_errors":[],"diagnostics":{
                "cg_app_raw":6,"window_server_count":6,"cg_non_layer_zero":0,"cg_invalid_metadata":0,
                "ax_window_count":0,"excluded_scope":0,"ax_pid_unproven":0,"ax_role_unproven":0,
                "ax_subrole_unproven":0,"exact_id_unproven":0,"exact_id_zero":0,"cg_owner_unmatched":0,
                "duplicate_id":0,"supported_count":0,"excluded_non_window_role":0,"excluded_non_standard_subrole":0,
                "excluded_open_save_panel":0,"excluded_non_layer_zero":0}});
        let failure = |value: &Value| {
            reply_error(&json!({"error":"window_inventory_unproven",
            "message":"not used for decisions","details":{"inventory":value}}))
        };
        assert!(matches!(
            failure(&coverage),
            Some(Error::InventoryUnproven(_))
        ));
        assert!(parse_inventory_report(&coverage, true).is_err());
        coverage["window_server_count"] = json!(0);
        coverage["diagnostics"]["window_server_count"] = json!(0);
        coverage["diagnostics"]["cg_app_raw"] = json!(0);
        assert!(parse_inventory_report(&coverage, true).is_ok());
        assert!(matches!(failure(&coverage), Some(Error::BackendFailed(_))));
        coverage["diagnostics"]["ax_window_count"] = json!(1);
        coverage["diagnostics"]["excluded_scope"] = json!(1);
        coverage["diagnostics"]["excluded_non_standard_subrole"] = json!(1);
        assert_eq!(
            parse_inventory_report(&coverage, true)
                .unwrap()
                .excluded_count,
            1
        );
        for field in ["ax_pid_unproven", "ax_role_unproven", "cg_invalid_metadata"] {
            let mut invalid = coverage.clone();
            invalid["diagnostics"][field] = json!(1);
            assert!(parse_inventory_report(&invalid, true).is_err());
        }
        coverage["diagnostics"]["ax_window_count"] = json!("1");
        assert!(parse_inventory_report(&coverage, true).is_err());
        assert!(matches!(
            reply_error(
                &json!({"error":"window_inventory_unproven","message":"window_server_count=6"})
            ),
            Some(Error::BackendFailed(_))
        ));
    }

    #[test]
    fn native_conditions_preserve_codes_separately_from_prose_and_dispatch() {
        for code in [
            "permission_denied",
            "unsupported_modal",
            "future_native_condition",
        ] {
            let error = Error::NativeFailure {
                code: code.into(),
                message: "not a classification input".into(),
            };
            assert_eq!(
                reply_error(&json!({"error":code,"message":"not a classification input"})),
                Some(error.clone())
            );
            assert_eq!(
                action_reply(
                    &json!({"dispatch":"unknown","evidence":"unverified","error":code,"message":"not a classification input"})
                ),
                ActionOutcome::unknown(error)
            );
        }
    }

    #[test]
    fn semantic_fields_are_read_independently_and_invalid_action_claims_are_rejected() {
        let mut value = json!({"id":1,"label":"display string unrelated to role or value",
            "role":"text_field","name":"Search","value":"hello","enabled":true,"actions":[],"can_press":false});
        let element = parse_element(&value).unwrap();
        assert_eq!(element.role, "text_field");
        assert_eq!(element.name.as_deref(), Some("Search"));
        assert_eq!(element.value.as_deref(), Some("hello"));
        assert!(element.actions.is_empty());
        value["enabled"] = Value::Null;
        assert_eq!(parse_element(&value).unwrap().enabled, None);
        value["can_press"] = json!(true);
        assert_eq!(parse_element(&value), Err(Error::InvalidObservation));
        value["actions"] = json!(["press"]);
        assert_eq!(parse_element(&value), Err(Error::InvalidObservation));
        value["enabled"] = json!(true);
        assert_eq!(parse_element(&value).unwrap().actions, vec!["press"]);
        value["actions"] = json!(["set_value"]);
        assert_eq!(parse_element(&value), Err(Error::InvalidObservation));
        value["actions"] = json!(["press"]);
        value.as_object_mut().unwrap().remove("role");
        assert_eq!(parse_element(&value), Err(Error::InvalidObservation));
    }

    #[test]
    fn missing_ax_enabled_allows_only_proven_native_text_focus() {
        let mut value = json!({"id":1,"label":"text","role":"text_area","name":null,
            "value":"body","enabled":null,"actions":["press"],"can_press":true});
        assert!(parse_element(&value).is_err());
        value["native_text_focus"] = json!(true);
        assert!(parse_element(&value).is_ok());
        value["enabled"] = json!(false);
        assert!(parse_element(&value).is_err());
        value["enabled"] = Value::Null;
        value["role"] = json!("button");
        assert!(parse_element(&value).is_err());
        value["role"] = json!("text_area");
        value["actions"] = json!(["press", "setValue"]);
        assert!(parse_element(&value).is_err());
    }

    #[test]
    fn native_discovery_pages_preserve_partial_progress_without_claiming_absence() {
        let mut value = json!({
            "target":{"app":{"identity":"test","pid":2,"generation":3},"native_id":4,"generation":5},
            "elements":[],
            "discovery":{"has_more":true,"complete":false,"reason":null,"visited":256}
        });
        let page = parse_discovery_page(&value).unwrap();
        assert!(page.elements.is_empty());
        assert!(page.discovery.has_more);
        assert!(!page.discovery.complete);
        assert_eq!(page.discovery.visited, 256);

        value["discovery"]["has_more"] = json!(false);
        assert!(parse_discovery_page(&value).is_err());
        value["discovery"]["reason"] = json!("scan_limit");
        assert_eq!(
            parse_discovery_page(&value)
                .unwrap()
                .discovery
                .reason
                .as_deref(),
            Some("scan_limit")
        );
        value["discovery"]["complete"] = json!(true);
        assert!(parse_discovery_page(&value).is_err());
        value["discovery"]["reason"] = Value::Null;
        assert!(parse_discovery_page(&value).unwrap().discovery.complete);
        value["discovery"]["visited"] = json!(8193);
        assert!(parse_discovery_page(&value).is_err());
    }

    #[test]
    fn native_discovery_rejects_oversized_rows_before_retaining_them() {
        let row = json!({"id":1,"label":"x".repeat(12 * 1024),"role":"button", "name":null,
            "value":null,"enabled":true,"actions":["press"],"can_press":true});
        let value = json!({
            "target":{"app":{"identity":"test","pid":2,"generation":3},"native_id":4,"generation":5},
            "elements":[row],
            "discovery":{"has_more":true,"complete":false,"reason":null,"visited":1}
        });
        assert!(parse_discovery_page(&value).is_err());
    }

    #[test]
    fn native_discovery_geometry_gap_preserves_rows_and_partial_page_evidence() {
        let mut value = json!({
            "target":{"app":{"identity":"test","pid":2,"generation":3},"native_id":4,"generation":5},
            "elements":[{"id":8,"label":"Known field","role":"text_field",
                "name":"Known field","value":"retained text","enabled":true,
                "actions":["setValue"],"can_press":false}],
            "discovery":{"has_more":true,"complete":false,
                "reason":"geometry_unavailable","visited":320}
        });
        for has_more in [true, false] {
            value["discovery"]["has_more"] = json!(has_more);
            let page = parse_discovery_page(&value).unwrap();
            assert_eq!(page.elements.len(), 1);
            assert_eq!(page.elements[0].id, ElementId(8));
            assert_eq!(page.elements[0].value.as_deref(), Some("retained text"));
            assert_eq!(page.discovery.has_more, has_more);
            assert!(!page.discovery.complete);
            assert_eq!(
                page.discovery.reason.as_deref(),
                Some("geometry_unavailable")
            );
            assert_eq!(page.discovery.visited, 320);
        }
        value["discovery"]["complete"] = json!(true);
        assert!(parse_discovery_page(&value).is_err());
        value["discovery"]["complete"] = json!(false);
        value["discovery"]["reason"] = json!("unrecognized_native_reason");
        assert!(parse_discovery_page(&value).is_err());
    }

    #[test]
    fn shutdown_failure_is_not_hidden_by_context_cancellation() {
        let error = TransportError {
            kind: TransportErrorKind::Shutdown("kill failed".into()),
            request_may_have_been_sent: true,
        };
        assert_eq!(
            transport_cause(error, Some(Error::Cancelled)),
            Error::BackendFailed("native transport: Shutdown(\"kill failed\")".into())
        );
        let control = TransportError {
            kind: TransportErrorKind::Control(StopReason::Cancelled),
            request_may_have_been_sent: true,
        };
        assert_eq!(
            transport_cause(control, Some(Error::TimedOut)),
            Error::TimedOut
        );
    }
    #[test]
    fn late_or_unassociated_responses_are_rejected() {
        assert_eq!(
            envelope_reply(
                &json!({"request_id":8,"result":{"dispatch":"dispatched"}}),
                9
            ),
            Err(Error::InvalidObservation)
        );
        assert_eq!(
            envelope_reply(&json!({"result":{}}), 9),
            Err(Error::InvalidObservation)
        );
        assert_eq!(
            envelope_reply(&json!({"request_id":9,"result":null}), 9),
            Err(Error::InvalidObservation)
        );
        assert_eq!(
            envelope_reply(&json!({"request_id":9,"result":{}}), 9),
            Ok(json!({}))
        );
    }
    #[test]
    fn surface_inventory_is_ax_free_and_rejects_missing_or_conflicting_evidence() {
        let mut value = json!({"scope":"same_pid_application_surfaces","diagnostics":{
            "cg_app_raw":4,"supported_count":2,"excluded_unavailable_surface":1,
            "excluded_zero_area":1,"invalid_metadata":0,"duplicate_id":0}});
        let report = parse_inventory_report(&value, true).unwrap();
        assert_eq!(report.scope, InventoryScope::SameProcessApplicationSurfaces);
        assert_eq!(
            (
                report.candidate_count,
                report.supported_count,
                report.excluded_count
            ),
            (4, 2, 2)
        );
        assert_eq!(report.diagnostics.provider, "macos.window-server");
        assert!(parse_inventory_report(&value, false).is_err());
        value["diagnostics"]["supported_count"] = json!(1);
        value["diagnostics"]["invalid_metadata"] = json!(1);
        assert!(parse_inventory_report(&value, true).is_err());
        assert!(parse_inventory_report(&value, false).is_ok());
        value["diagnostics"]["extra"] = json!(0);
        assert!(parse_inventory_report(&value, false).is_err());
    }

    fn associated_inventory_fixture() -> Value {
        // NativeStore.listWindows keeps the six same-PID diagnostics unchanged;
        // only individually proven associated rows are added outside that sum.
        json!({"windows":[
            {"target":{"app":{"identity":"example.app","pid":21,"generation":30},
                "native_id":42,"generation":55},"title":"Document","onscreen":true},
            {"target":{"app":{"identity":"example.app","pid":21,"generation":30},
                "native_id":43,"generation":56},"title":"Save","onscreen":true}],
            "coverage":{"scope":"application_and_proven_associated_surfaces",
                "associated_count":1,"association_complete":false,
                "association_probe_failures":0,"association_error_codes":[],"diagnostics":{
                    "cg_app_raw":3,"supported_count":1,"excluded_unavailable_surface":1,
                    "excluded_zero_area":1,"invalid_metadata":0,"duplicate_id":0}}})
    }

    #[test]
    fn associated_inventory_matches_native_shape_without_claiming_all_helpers() {
        let mut value = associated_inventory_fixture();
        let app = parse_app(&value["windows"][0]["target"]["app"]).unwrap();
        let inventory = parse_window_inventory(&value, &app).unwrap();
        assert_eq!(
            inventory.report.scope,
            InventoryScope::ApplicationAndProvenAssociatedSurfaces {
                associated_count: 1
            }
        );
        assert_eq!(
            (
                inventory.report.candidate_count,
                inventory.report.supported_count,
                inventory.report.excluded_count
            ),
            (4, 2, 2)
        );
        assert_eq!(inventory.windows.len(), 2);
        assert_eq!(
            inventory
                .report
                .diagnostics
                .counters
                .iter()
                .find(|(name, _)| name == "supported_count")
                .unwrap()
                .1,
            1
        );
        assert_eq!(
            select_scene_target(&value, &value["windows"][1]["target"]),
            Err(Error::InvalidObservation) // Full discovery cannot bind a selected scene.
        );

        // Ordinary applications use the same new shape with no associated rows.
        value["coverage"]["associated_count"] = json!(0);
        value["windows"].as_array_mut().unwrap().pop();
        assert_eq!(
            parse_window_inventory(&value, &app)
                .unwrap()
                .report
                .supported_count,
            1
        );
        value["coverage"]["association_probe_failures"] = json!(1);
        value["coverage"]["association_error_codes"] = json!([-25204]);
        let report = parse_window_inventory(&value, &app).unwrap().report;
        assert_eq!(report.diagnostics.error_codes, vec![-25204]);
        assert!(report
            .diagnostics
            .counters
            .contains(&("association_probe_failures".into(), 1)));
    }

    #[test]
    fn associated_inventory_rejects_malformed_counts_and_unbound_rows() {
        let original = associated_inventory_fixture();
        let app = parse_app(&original["windows"][0]["target"]["app"]).unwrap();
        for invalid_count in [Value::Null, json!(-1), json!(1.5), json!("1"), json!(129)] {
            let mut value = original.clone();
            value["coverage"]["associated_count"] = invalid_count;
            assert!(parse_window_inventory(&value, &app).is_err());
        }
        for mutate in [
            |v: &mut Value| {
                v["coverage"]["association_complete"] = json!(true);
            },
            |v: &mut Value| {
                v["coverage"]
                    .as_object_mut()
                    .unwrap()
                    .remove("association_complete");
            },
            |v: &mut Value| {
                v["coverage"]["extra"] = json!(0);
            },
            |v: &mut Value| {
                v["coverage"]
                    .as_object_mut()
                    .unwrap()
                    .remove("association_probe_failures");
            },
            |v: &mut Value| {
                v["coverage"]["association_probe_failures"] = json!(1);
            },
            |v: &mut Value| {
                v["coverage"]["association_error_codes"] = json!([0]);
            },
            |v: &mut Value| {
                v["coverage"]["association_probe_failures"] = json!(1_000_001);
            },
            |v: &mut Value| {
                v["coverage"]["diagnostics"]["cg_app_raw"] = json!(4);
            },
            |v: &mut Value| {
                v["coverage"]["associated_count"] = json!(0);
            },
            |v: &mut Value| {
                v["coverage"]["associated_count"] = json!(2);
            },
            |v: &mut Value| {
                v["windows"].as_array_mut().unwrap().pop();
            },
            |v: &mut Value| {
                v["windows"][1]["target"]["native_id"] = json!(42);
            },
            |v: &mut Value| {
                v["windows"][1]["target"]["native_id"] = json!(0);
            },
            |v: &mut Value| {
                v["windows"][1]["target"]["generation"] = json!(0);
            },
            |v: &mut Value| {
                v["windows"][1]["target"]["app"]["pid"] = json!(22);
            },
        ] {
            let mut value = original.clone();
            mutate(&mut value);
            assert!(parse_window_inventory(&value, &app).is_err(), "{value}");
        }
        let mut limit = original["coverage"].clone();
        limit["associated_count"] = json!(128);
        assert!(parse_inventory_report(&limit, true).is_err()); // 129 supported rows
    }

    #[test]
    fn native_text_range_error_keeps_the_reference_preserving_core_identity() {
        for (code, expected) in [
            (
                "invalid_text_range",
                Error::NativeFailure {
                    code: "invalid_text_range".into(),
                    message: "Native rejection".into(),
                },
            ),
            ("unsupported_capability", Error::UnsupportedCapability),
            ("stale_observation", Error::StaleObservation),
        ] {
            assert_eq!(
                reply_error(&json!({"error":code,"message":"Native rejection"})),
                Some(expected)
            );
        }
    }

    #[test]
    fn set_value_claim_is_independent_of_press_and_requires_enabled_evidence() {
        let mut element = json!({"id":1,"label":"Text","role":"text_field","name":"Text",
            "value":"old","enabled":true,"actions":["setValue"],"can_press":false});
        assert_eq!(parse_element(&element).unwrap().actions, vec!["setValue"]);
        element["enabled"] = Value::Null;
        assert!(parse_element(&element).is_err());
        element["enabled"] = json!(true);
        element["actions"] = json!(["setValue", "setValue"]);
        assert!(parse_element(&element).is_err());
        element["actions"] = json!(["press", "setValue"]);
        element["can_press"] = json!(true);
        assert!(parse_element(&element).is_ok());
    }

    #[test]
    fn uncertain_or_malformed_native_replies_never_prove_no_dispatch() {
        for reply in [
            json!({}),
            json!({"dispatch":"not_dispatched"}),
            json!({"dispatch":"not_dispatched","evidence":"unverified","error":12}),
            json!({"dispatch":"dispatched","evidence":"unverified","error":12}),
            json!({"dispatch":"dispatched","evidence":"confirmed","error":"timeout"}),
            json!({"dispatch":"dispatched","evidence":"unverified","error":"timeout","delivery":{"route":"guessed"}}),
        ] {
            assert_eq!(
                action_reply(&reply),
                ActionOutcome::unknown(Error::InvalidObservation)
            );
        }
        let rejected = json!({"dispatch":"not_dispatched","evidence":"unverified","error":"stale_observation"});
        assert_eq!(
            action_reply(&rejected),
            ActionOutcome::rejected(Error::StaleObservation)
        );
        assert_eq!(
            action_reply(
                &json!({"dispatch":"unknown","evidence":"unverified","error":"deadline_exceeded"})
            ),
            ActionOutcome::unknown(Error::TimedOut)
        );
    }
}
fn unique_generation() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .expect("provider identity exhausted")
}
fn failed(error: impl std::fmt::Display) -> Error {
    Error::BackendFailed(error.to_string())
}
fn transport_cause(error: TransportError, context: Option<Error>) -> Error {
    if matches!(error.kind, TransportErrorKind::Control(_)) {
        context.unwrap_or_else(|| transport_error(error))
    } else {
        transport_error(error)
    }
}
fn transport_error(error: TransportError) -> Error {
    match error.kind {
        TransportErrorKind::Control(StopReason::TimedOut) => Error::TimedOut,
        TransportErrorKind::Control(StopReason::Cancelled) => Error::Cancelled,
        kind => failed(format!("native transport: {kind:?}")),
    }
}
fn string<'a>(v: &'a Value, key: &str) -> Result<&'a str, Error> {
    v[key].as_str().ok_or(Error::InvalidObservation)
}
fn number(v: &Value, key: &str) -> Result<u64, Error> {
    v[key].as_u64().ok_or(Error::InvalidObservation)
}
fn array<'a>(v: &'a Value, key: &str) -> Result<&'a Vec<Value>, Error> {
    v[key].as_array().ok_or(Error::InvalidObservation)
}
fn optional_text(value: &Value, key: &str) -> Result<Option<String>, Error> {
    match value.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if text.chars().count() <= 256 => Ok(Some(text.clone())),
        _ => Err(Error::InvalidObservation),
    }
}
fn visual_rect(value: &Value) -> Result<[f64; 4], Error> {
    let values = value
        .as_array()
        .filter(|a| a.len() == 4)
        .ok_or(Error::InvalidObservation)?;
    let mut rect = [0.; 4];
    for (slot, value) in rect.iter_mut().zip(values) {
        *slot = value
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or(Error::InvalidObservation)?;
    }
    Ok(rect)
}

fn parse_visual(value: &Value) -> Result<VisualSample, Error> {
    let regions = array(value, "regions")?;
    use sha2::{Digest, Sha256};
    let token = value["stack_token"]
        .as_str()
        .ok_or(Error::InvalidObservation)?;
    if regions.len() > 80 || token.len() > 160 || !(token == "clear" || token.starts_with("clear/"))
    {
        return Err(Error::InvalidObservation);
    }
    let dimension = |key| u32::try_from(number(value, key)?).map_err(|_| Error::InvalidObservation);
    Ok(VisualSample {
        surface: VisualSurface {
            target: parse_target(&value["target"])?,
            bounds: visual_rect(&value["bounds"])?,
            display_id: number(value, "display")?,
            display_bounds: visual_rect(&value["display_bounds"])?,
            display_pixels: [dimension("pixel_width")?, dimension("pixel_height")?],
            stack_token: Sha256::digest(token.as_bytes()).into(),
        },
        regions: regions
            .iter()
            .map(|row| {
                Ok((
                    ElementId(number(row, "element")?),
                    visual_rect(&row["bounds"])?,
                ))
            })
            .collect::<Result<_, Error>>()?,
    })
}
fn parse_discovery_page(value: &Value) -> Result<BackendObservationPage, Error> {
    let rows = array(value, "elements")?;
    if rows.len() > 100 || serde_json::to_vec(rows).map_err(failed)?.len() > 12 * 1024 {
        return Err(Error::InvalidObservation);
    }
    let page = &value["discovery"];
    let has_more = page["has_more"]
        .as_bool()
        .ok_or(Error::InvalidObservation)?;
    let complete = page["complete"]
        .as_bool()
        .ok_or(Error::InvalidObservation)?;
    let visited = u32::try_from(number(page, "visited")?).map_err(failed)?;
    let reason = optional_text(page, "reason")?;
    if visited > 8_192
        || rows.len() > visited as usize
        || (complete && (has_more || reason.is_some()))
        || (!complete && !has_more && reason.is_none())
        || reason.as_ref().is_some_and(|reason| {
            !matches!(
                reason.as_str(),
                "scan_limit"
                    | "depth_limit"
                    | "frontier_limit"
                    | "node_unavailable"
                    | "children_unavailable"
                    | "ownership_unproven"
                    | "tree_changed"
                    | "text_limit"
                    | "unsupported_semantic_tree"
                    | "content_unproven"
                    | "geometry_unavailable"
            )
        })
    {
        return Err(Error::InvalidObservation);
    }
    Ok(BackendObservationPage {
        target: parse_target(&value["target"])?,
        elements: rows.iter().map(parse_element).collect::<Result<_, _>>()?,
        discovery: DiscoveryPage {
            has_more,
            complete,
            reason,
            visited,
        },
    })
}
fn parse_element(value: &Value) -> Result<Element, Error> {
    let can_press = value["can_press"]
        .as_bool()
        .ok_or(Error::InvalidObservation)?;
    let actions = array(value, "actions")?;
    if actions.len() > 4
        || actions.iter().any(|action| {
            !matches!(
                action.as_str(),
                Some("press" | "setValue" | "showMenu" | "selectOption")
            )
        })
        || (actions.iter().any(|action| action == "selectOption")
            && value["role"] != "pop_up_button")
        || actions
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len()
            != actions.len()
        || can_press != actions.iter().any(|action| action == "press")
    {
        return Err(Error::InvalidObservation);
    }
    let enabled = match value.get("enabled") {
        Some(Value::Null) => None,
        Some(Value::Bool(value)) => Some(*value),
        _ => return Err(Error::InvalidObservation),
    };
    let native_text_focus = value.get("native_text_focus") == Some(&Value::Bool(true));
    let focus_without_enabled = native_text_focus
        && enabled.is_none()
        && can_press
        && actions.len() == 1
        && matches!(
            value["role"].as_str(),
            Some("text_field" | "text_area" | "combo_box")
        );
    if !actions.is_empty() && enabled != Some(true) && !focus_without_enabled {
        return Err(Error::InvalidObservation);
    }
    Ok(Element {
        id: ElementId(number(value, "id")?),
        rebind_identity: match value.get("rebind_identity") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) if !id.is_empty() && id.len() <= 256 => Some(id.clone()),
            _ => return Err(Error::InvalidObservation),
        },
        identity: match value.get("identity") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) if !id.is_empty() && id.len() <= 256 => Some(id.clone()),
            _ => return Err(Error::InvalidObservation),
        },
        label: string(value, "label")?.into(),
        role: string(value, "role")?.into(),
        name: optional_text(value, "name")?,
        name_incomplete: value["name_incomplete"] == true,
        value: optional_text(value, "value")?,
        value_truncated: value["value_truncated"] == true,
        enabled,
        actions: actions
            .iter()
            .map(|action| action.as_str().unwrap().into())
            .collect(),
        focused: value["focused"] == true,
        can_press,
    })
}
fn app_json(app: &AppInstance) -> Value {
    json!({"identity":app.identity.0,"pid":app.pid,"generation":app.generation})
}
fn target_json(target: &WindowTarget) -> Value {
    json!({"app":app_json(&target.app),"native_id":target.native_id,"generation":target.generation})
}
fn parse_app(v: &Value) -> Result<AppInstance, Error> {
    Ok(AppInstance {
        identity: AppIdentity(string(v, "identity")?.into()),
        pid: u32::try_from(number(v, "pid")?).map_err(failed)?,
        generation: number(v, "generation")?,
    })
}
fn parse_target(v: &Value) -> Result<WindowTarget, Error> {
    Ok(WindowTarget {
        app: parse_app(&v["app"])?,
        native_id: number(v, "native_id")?,
        generation: number(v, "generation")?,
    })
}
fn reply_error(v: &Value) -> Option<Error> {
    v["error"].as_str().map(|code| match code {
        "permission_required" => Error::PermissionRequired {
            capability: v["details"]["capability"]
                .as_str()
                .unwrap_or("unknown")
                .into(),
            message: v["message"]
                .as_str()
                .unwrap_or("macOS access is required")
                .into(),
            host_name: v["details"]["host"]["name"].as_str().map(str::to_owned),
            host_bundle_id: v["details"]["host"]["bundle_id"]
                .as_str()
                .map(str::to_owned),
            restart_may_be_required: v["details"]["restart_may_be_required"]
                .as_bool()
                .unwrap_or(false),
        },
        "window_inventory_unproven" => {
            match parse_inventory_report(&v["details"]["inventory"], false) {
                Ok(report) => Error::InventoryUnproven(report),
                Err(error) => error,
            }
        }
        "target_changed" if v["message"].as_str().is_some_and(|m| !m.is_empty()) => {
            Error::NativeFailure {
                code: code.into(),
                message: v["message"].as_str().unwrap().into(),
            }
        }
        "target_changed" | "app_closed" | "window_closed" => Error::TargetChanged,
        "stale_observation" => Error::StaleObservation,
        "timed_out" | "deadline_exceeded" => Error::TimedOut,
        "unsupported_capability" | "unsupported_platform" => Error::UnsupportedCapability,
        "invalid_point" => Error::InvalidPoint,
        _ => Error::NativeFailure {
            code: code.into(),
            message: v["message"].as_str().unwrap_or("native error").into(),
        },
    })
}

fn parse_inventory_report(value: &Value, proven: bool) -> Result<InventoryReport, Error> {
    if matches!(
        value["scope"].as_str(),
        Some("same_pid_application_surfaces" | "application_and_proven_associated_surfaces")
    ) {
        return parse_surface_inventory(value, proven);
    }
    const COUNTERS: [&str; 18] = [
        "cg_app_raw",
        "window_server_count",
        "cg_non_layer_zero",
        "cg_invalid_metadata",
        "ax_window_count",
        "excluded_scope",
        "ax_pid_unproven",
        "ax_role_unproven",
        "ax_subrole_unproven",
        "exact_id_unproven",
        "exact_id_zero",
        "cg_owner_unmatched",
        "duplicate_id",
        "supported_count",
        "excluded_non_window_role",
        "excluded_non_standard_subrole",
        "excluded_open_save_panel",
        "excluded_non_layer_zero",
    ];
    let invalid = || failed("Malformed native inventory evidence");
    if value["scope"] != "same_pid_layer_zero_standard_ax_windows" || value["complete"] != false {
        return Err(invalid());
    }
    let counts = value["diagnostics"].as_object().ok_or_else(invalid)?;
    if counts.len() != COUNTERS.len() {
        return Err(invalid());
    }
    let counters = COUNTERS
        .iter()
        .map(|name| {
            let count = counts
                .get(*name)
                .and_then(Value::as_u64)
                .filter(|n| *n <= 1_000_000)
                .ok_or_else(invalid)?;
            Ok(((*name).into(), count))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let count = |name: &str| counts[name].as_u64().unwrap();
    let codes = value["ax_id_errors"]
        .as_array()
        .filter(|a| a.len() <= 8)
        .ok_or_else(invalid)?;
    let error_codes = codes
        .iter()
        .map(|code| {
            code.as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .filter(|n| *n != 0)
                .ok_or_else(invalid)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let report = InventoryReport {
        scope: InventoryScope::SameProcessStandardWindows,
        candidate_count: count("ax_window_count") as u32,
        supported_count: count("supported_count") as u32,
        excluded_count: count("excluded_scope") as u32,
        diagnostics: InventoryDiagnostics {
            provider: "macos.ax-cg".into(),
            counters,
            error_codes,
        },
    };
    let unresolved = COUNTERS[6..13].iter().any(|name| count(name) > 0)
        || count("cg_invalid_metadata") > 0
        || (report.candidate_count == 0 && count("window_server_count") > 0);
    if !report.valid()
        || proven == unresolved
        || COUNTERS[6..14].iter().map(|name| count(name)).sum::<u64>() + count("excluded_scope")
            != count("ax_window_count")
        || COUNTERS[14..].iter().map(|name| count(name)).sum::<u64>() != count("excluded_scope")
        || count("window_server_count") + count("cg_non_layer_zero") + count("cg_invalid_metadata")
            != count("cg_app_raw")
        || report.diagnostics.error_codes.len() as u64 != count("exact_id_unproven").min(8)
        || value["supported_count"].as_u64() != Some(count("supported_count"))
        || value["window_server_count"].as_u64() != Some(count("window_server_count"))
        || (proven
            && (report.supported_count + report.excluded_count != report.candidate_count
                || !report.diagnostics.error_codes.is_empty()))
    {
        return Err(invalid());
    }
    Ok(report)
}

fn parse_surface_inventory(value: &Value, proven: bool) -> Result<InventoryReport, Error> {
    const NAMES: [&str; 6] = [
        "cg_app_raw",
        "supported_count",
        "excluded_unavailable_surface",
        "excluded_zero_area",
        "invalid_metadata",
        "duplicate_id",
    ];
    let invalid = || failed("Malformed native surface inventory evidence");
    let fields = value.as_object().ok_or_else(invalid)?;
    let (associated, association_failures, error_codes) = if matches!(
        value["scope"].as_str(),
        Some("application_and_proven_associated_surfaces" | "selected_surface")
    ) {
        if fields.len() != 6 + usize::from(fields.contains_key("accessibility_available"))
            || value["association_complete"] != false
        {
            return Err(invalid());
        }
        let count = value["associated_count"]
            .as_u64()
            .filter(|count| *count <= 128)
            .ok_or_else(invalid)? as u32;
        let failures = value["association_probe_failures"]
            .as_u64()
            .filter(|count| *count <= 1_000_000)
            .ok_or_else(invalid)?;
        let codes = value["association_error_codes"]
            .as_array()
            .filter(|codes| codes.len() as u64 == failures.min(8))
            .ok_or_else(invalid)?
            .iter()
            .map(|code| {
                code.as_i64()
                    .and_then(|n| i32::try_from(n).ok())
                    .filter(|n| *n != 0)
                    .ok_or_else(invalid)
            })
            .collect::<Result<Vec<_>, _>>()?;
        (Some(count), failures, codes)
    } else {
        if fields.len() != 2 {
            return Err(invalid());
        }
        (None, 0, vec![])
    };
    let counts = value["diagnostics"]
        .as_object()
        .filter(|v| v.len() == NAMES.len())
        .ok_or_else(invalid)?;
    let mut counters = NAMES
        .iter()
        .map(|name| {
            let n = counts
                .get(*name)
                .and_then(Value::as_u64)
                .filter(|n| *n <= 1_000_000)
                .ok_or_else(invalid)?;
            Ok(((*name).into(), n))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    if let Some(access) = fields.get("accessibility_available") {
        counters.push((
            "accessibility_available".into(),
            u64::from(access.as_bool().ok_or_else(invalid)?),
        ));
    }
    if associated.is_some() {
        counters.push(("association_probe_failures".into(), association_failures));
    }
    let count = |name: &str| counts[name].as_u64().unwrap();
    let unresolved = count("invalid_metadata") + count("duplicate_id");
    let excluded = count("excluded_unavailable_surface") + count("excluded_zero_area");
    if proven != (unresolved == 0)
        || count("supported_count") + excluded + unresolved != count("cg_app_raw")
    {
        return Err(invalid());
    }
    let report = InventoryReport {
        scope: match associated {
            Some(associated_count) => {
                InventoryScope::ApplicationAndProvenAssociatedSurfaces { associated_count }
            }
            None => InventoryScope::SameProcessApplicationSurfaces,
        },
        candidate_count: count("cg_app_raw") as u32 + associated.unwrap_or(0),
        supported_count: count("supported_count") as u32 + associated.unwrap_or(0),
        excluded_count: excluded as u32,
        diagnostics: InventoryDiagnostics {
            provider: "macos.window-server".into(),
            counters,
            error_codes,
        },
    };
    if !report.valid() || (associated.is_some() && report.supported_count > 128) {
        return Err(invalid());
    }
    Ok(report)
}

fn parse_window_inventory(value: &Value, app: &AppInstance) -> Result<WindowInventory, Error> {
    let report = parse_inventory_report(&value["coverage"], true)?;
    let windows = parse_window_rows(value, app, report.supported_count)?;
    Ok(WindowInventory { windows, report })
}

fn parse_window_state_probe(value: &Value, app: &AppInstance) -> Result<WindowStateProbe, Error> {
    match string(value, "status")? {
        "pending" => {
            let reason = string(value, "reason")?;
            if ![
                "ax_busy",
                "blocked_by_modal",
                "semantic_window_unavailable",
                "focus_changed",
                "window_present",
                "window_not_visible",
                "dialog_not_present",
                "dialog_not_ready",
                "ambiguous_dialog",
            ]
            .contains(&reason)
            {
                return Err(Error::InvalidObservation);
            }
            Ok(WindowStateProbe::Pending {
                reason: reason.into(),
            })
        }
        "closed" => Ok(WindowStateProbe::Closed),
        "matched" => {
            let mut windows = parse_window_rows(value, app, 1)?;
            let kind = match string(value, "kind")? {
                "window" => WindowKind::Window,
                "dialog" => WindowKind::Dialog,
                "sheet" => WindowKind::Sheet,
                _ => return Err(Error::InvalidObservation),
            };
            let relation = match string(value, "relation")? {
                "same_window" => WindowRelation::SameWindow,
                "child_modal" => WindowRelation::ChildModal,
                "application_modal" => WindowRelation::ApplicationModal,
                _ => return Err(Error::InvalidObservation),
            };
            Ok(WindowStateProbe::Window(MatchedWindow {
                window: windows.remove(0),
                kind,
                relation,
            }))
        }
        _ => Err(Error::InvalidObservation),
    }
}

fn parse_window_rows(
    value: &Value,
    app: &AppInstance,
    supported_count: u32,
) -> Result<Vec<WindowInfo>, Error> {
    let rows = array(value, "windows")?;
    if rows.len() > 256 || rows.len() != supported_count as usize {
        return Err(failed("Native inventory row/count mismatch"));
    }
    let mut seen = std::collections::HashSet::new();
    rows.iter()
        .map(|row| {
            let target = parse_target(&row["target"])?;
            if &target.app != app {
                return Err(Error::WrongApp);
            }
            if target.native_id == 0
                || target.native_id > u64::from(u32::MAX)
                || target.generation == 0
                || !seen.insert(target.native_id)
            {
                return Err(Error::InvalidObservation);
            }
            Ok(WindowInfo {
                scene: row
                    .get("scene")
                    .map(|layout| {
                        let a = layout["bounds"]
                            .as_array()
                            .filter(|a| a.len() == 4)
                            .ok_or(Error::InvalidObservation)?;
                        let mut rect = [0.0; 4];
                        for (i, v) in a.iter().enumerate() {
                            rect[i] = v.as_f64().ok_or(Error::InvalidObservation)?;
                        }
                        let rank = layout["rank"]
                            .as_u64()
                            .and_then(|r| u32::try_from(r).ok())
                            .ok_or(Error::InvalidObservation)?;
                        let mut scene =
                            WindowLayout::new(rect, rank).ok_or(Error::InvalidObservation)?;
                        scene.keyboard_focused = layout
                            .get("keyboard_focused")
                            .map(|v| v.as_bool().ok_or(Error::InvalidObservation))
                            .transpose()?;
                        scene.keyboard_modal = layout
                            .get("keyboard_modal")
                            .map(|v| v.as_bool().ok_or(Error::InvalidObservation))
                            .transpose()?;
                        scene.semantic_candidate = layout
                            .get("semantic_candidate")
                            .map(|v| v.as_bool().ok_or(Error::InvalidObservation))
                            .transpose()?;
                        Ok(scene)
                    })
                    .transpose()?,
                target,
                title: string(row, "title")?.into(),
                visible: row["onscreen"].as_bool().ok_or(Error::InvalidObservation)?,
            })
        })
        .collect()
}
#[test]
fn setter_mismatch_and_selection_read_error_preserve_known_dispatch() {
    let reply = json!({"dispatch":"dispatched","evidence":"mismatch","error":"value_mismatch"});
    let setter = confirmed_action_reply(&reply, &["element_value_set"]);
    assert_eq!(setter.dispatch, DispatchState::Dispatched);
    assert_eq!(setter.evidence, crate::backends::value_mismatch_evidence());
    assert_eq!(
        confirmed_action_reply(&reply, &["element_selected"]).dispatch,
        DispatchState::Unknown
    );
    let reply =
        json!({"dispatch":"dispatched","evidence":"unverified","error":"selection_unconfirmed"});
    let click = confirmed_action_reply(&reply, &["element_selected"]);
    assert_eq!(click.dispatch, DispatchState::Dispatched);
    assert_eq!(click.evidence, EffectEvidence::Unverified);
}

#[test]
fn confirmed_actions_keep_delivery_and_reject_unrelated_postconditions() {
    for expected in [
        "element_selected",
        "element_value_set",
        "window_focused",
        "application_focused",
    ] {
        let confirmed = json!({"dispatch":"dispatched","evidence":"confirmed","postcondition":expected,
            "delivery":{"route":"foreground","reason":"execution_scope"}});
        let outcome = confirmed_action_reply(&confirmed, &[expected]);
        assert_eq!(outcome.evidence, EffectEvidence::Confirmed(expected.into()));
        assert_eq!(
            outcome.delivery.unwrap().route,
            Some(InputRoute::Foreground)
        );
        assert_eq!(action_reply(&confirmed).dispatch, DispatchState::Unknown);
        let mut failed_postcondition = confirmed.clone();
        failed_postcondition["error"] = json!("postcondition_unconfirmed");
        let failed = confirmed_action_reply(&failed_postcondition, &[expected]);
        assert_eq!(failed.dispatch, DispatchState::Dispatched);
        assert_eq!(failed.evidence, EffectEvidence::Unverified);
        assert!(
            matches!(failed.error, Some(Error::NativeFailure { ref code, .. }) if code == "postcondition_unconfirmed")
        );
        for invalid in [
            json!({"dispatch":"not_dispatched","evidence":"confirmed","postcondition":expected}),
            json!({"dispatch":"dispatched","evidence":"confirmed","postcondition":"window_closed"}),
        ] {
            assert_eq!(
                confirmed_action_reply(&invalid, &[expected]).dispatch,
                DispatchState::Unknown
            );
        }
    }
}
