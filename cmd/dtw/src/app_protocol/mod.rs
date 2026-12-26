//! App protocol coordination. Core checks the app binding for every native call.
use crate::{
    computer::*,
    runtime::{ActionReceipt, Runtime},
};
use base64::Engine;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};
mod app_execution;
pub mod app_id;
mod capture;
mod description;
mod element_text;
mod impact;
use impact::Impact;
mod list_text;
pub mod mcp;
mod mcp_io;
mod methods;
mod model_output;
mod operations;
mod projection;
mod references;
mod scene;
mod scoped_selection;
mod script_engine;
mod scripts;
mod selection;
pub mod server;
mod session;
#[cfg(test)]
mod tests;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
pub mod transport;
mod verification;
mod window_selection;
mod window_wait;
pub mod wire;

use references::reference;
use wire::{Command, Request, Submit, WireError};

#[derive(Clone, Copy)]
struct RetentionPolicy {
    records: usize,
    receipt_bytes: usize,
    payload_bytes: usize,
}
impl RetentionPolicy {
    const DEFAULT: Self = Self {
        records: 512,
        receipt_bytes: 16 * 1024 * 1024,
        payload_bytes: 64 * 1024 * 1024,
    };
}
const OBSERVATION_TTL: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub struct Reply {
    pub data: Value,
    pub image: Option<Arc<String>>,
    pub is_error: bool,
}
impl Reply {
    fn plain(data: Value) -> Self {
        Self {
            data,
            image: None,
            is_error: false,
        }
    }
    pub fn error(error: WireError) -> Self {
        Self {
            data: json!({"version":1,"error":error_json(&error)}),
            image: None,
            is_error: true,
        }
    }
    pub fn mcp(&self) -> Value {
        let mut content = vec![json!({"type":"text","text":self.data.to_string()})];
        if let Some(image) = &self.image {
            content.push(json!({"type":"image","data":image.as_str(),"mimeType":"image/png"}));
        }
        json!({"content":content,"structuredContent":self.data,"isError":self.is_error})
    }
}
fn error_json(error: &WireError) -> Value {
    let mut value = json!({"code":error.code,"message":error.message});
    if let Some(details) = &error.details {
        value["details"] = details.clone();
    }
    value
}
fn core_error(error: &Error) -> Value {
    error_json(&wire::core_error(error))
}
fn problem(code: &str, message: &str) -> Reply {
    Reply::error(WireError {
        details: None,
        code: code.into(),
        message: message.into(),
    })
}
fn operation(command: &Command) -> &'static str {
    match command {
        Command::App { .. } => "app",
        Command::Script { .. } => "script",
        Command::SelectWindow { .. } => "window",
        Command::Launch => "launch",
        Command::Quit { .. } => "quit",
        Command::CloseWindow => "closeWindow",
        Command::Windows => "windows",
        Command::WaitForWindow { .. } => "waitForWindow",
        Command::Observe
        | Command::ObserveQuery(_)
        | Command::ObserveScoped { .. }
        | Command::ContinueObservation { .. } => "observe",
        Command::ReadText { .. } => "readText",
        Command::Capture | Command::FrameCheck => "capture",
        Command::Find { .. } => "find",
        Command::Wait { .. } => "wait",
        Command::Press { .. } | Command::PressSelected { .. } => "press",
        Command::ShowMenu { .. } => "showMenu",
        Command::SelectOption { .. } => "selectOption",
        Command::Click { .. }
        | Command::ClickWithOptions { .. }
        | Command::ClickNormalized { .. } => "click",
        Command::SetValue { .. } | Command::SetValueSelected { .. } => "setValue",
        Command::TypeTextAt { .. } => "typeText",
        Command::Scroll { .. } => "scroll",
        Command::Input(input) => input.capability().as_str(),
    }
}
fn is_action(command: &Command) -> bool {
    matches!(
        command,
        Command::Launch
            | Command::Quit { .. }
            | Command::CloseWindow
            | Command::Press { .. }
            | Command::PressSelected { .. }
            | Command::ShowMenu { .. }
            | Command::SelectOption { .. }
            | Command::Click { .. }
            | Command::ClickWithOptions { .. }
            | Command::ClickNormalized { .. }
            | Command::SetValue { .. }
            | Command::SetValueSelected { .. }
            | Command::TypeTextAt { .. }
            | Command::Scroll { .. }
            | Command::Input(_)
    )
}

struct Snapshot {
    core: ObservationRef,
    elements: HashMap<String, ElementId>,
    public: String,
    window_ref: String,
    kind: ObservationKind,
    image_size: Option<(u32, u32)>,
    cursor: Option<String>,
    retired: bool,
    // Bounds the public lookup cache only. Core owns the earlier, authoritative TTL.
    expires_at: Instant,
}
enum Publication {
    None,
    Windows(HashMap<String, WindowTarget>),
    Observation(Snapshot),
}
struct Completed {
    value: Option<Value>,
    image: Option<Arc<String>>,
    receipt: Option<ActionReceipt>,
    error: Option<WireError>,
    payload_bytes: usize,
    payload_expired: bool,
}
struct Work {
    completed: Completed,
    publication: Publication,
    state_update: Option<Value>,
}
impl Work {
    fn read_error(error: Error) -> Self {
        Self {
            completed: Completed {
                value: None,
                image: None,
                receipt: None,
                error: Some(wire::core_error(&error)),
                payload_bytes: 0,
                payload_expired: false,
            },
            publication: Publication::None,
            state_update: None,
        }
    }
    fn action(receipt: ActionReceipt) -> Self {
        let error = receipt.outcome.error.as_ref().map(wire::core_error);
        Self {
            completed: Completed {
                value: None,
                image: None,
                receipt: Some(receipt),
                error,
                payload_bytes: 0,
                payload_expired: false,
            },
            publication: Publication::None,
            state_update: None,
        }
    }
    fn rejected(command: &Command, error: Error) -> Self {
        if is_action(command) {
            Self::action(ActionReceipt {
                outcome: ActionOutcome::rejected(error),
                provider_outcome: None,
                interruption: None,
            })
        } else {
            Self::read_error(error)
        }
    }
}
struct Job {
    submitted: Submit,
    completed: Option<Completed>,
    // The retained receipt keeps its legacy "script" key for both entrypoints.
    // This is a shared execution ledger, not an engine or session owner.
    script: Option<app_execution::AppRun>,
    shutdown_error: Option<WireError>,
}
struct State {
    terminal: Option<Error>,
    shutdown_error: Option<WireError>,
    active: Option<String>,
    reconciling: bool,
    jobs: Vec<Job>,
    windows: HashMap<String, WindowTarget>,
    scene: scene::SceneState,
    observations: Vec<Snapshot>,
    // Committed logical app data outlives this native execution owner.
    // Lock order is Coordinator state, then this cell; never the reverse.
    script_state: Arc<Mutex<Value>>,
}
pub(super) type ReceiptReader = Arc<dyn Fn(&str, &Value) -> Result<Reply, WireError> + Send + Sync>;
type InstanceReader = Arc<dyn Fn(Duration) -> Result<Vec<AppInstance>, Error> + Send + Sync>;
#[derive(Clone)]
pub(super) struct ScriptSession {
    id: String,
    app: String,
    read_receipt: ReceiptReader,
    read_instances: InstanceReader,
    #[cfg(test)]
    atomic_test_surface: bool,
}
pub struct Coordinator<B: Backend> {
    session: Mutex<Option<ScriptSession>>,
    runtime: Runtime<B>,
    impact: Impact,
    coverage: &'static str,
    conditions: &'static [&'static str],
    app_name: String,
    app_ref: String,
    supported: Vec<Capability>,
    observe_scopes: Vec<ObserveScopeKind>,
    state: Mutex<State>,
    finished: Condvar,
    retention: RetentionPolicy,
}
impl<B: Backend + 'static> Coordinator<B> {
    pub fn new(backend: B, app: AppInstance, app_name: String) -> Arc<Self> {
        Self::with_script_state(backend, app, app_name, Arc::new(Mutex::new(json!({}))))
    }
    fn with_script_state(
        backend: B,
        app: AppInstance,
        app_name: String,
        script_state: Arc<Mutex<Value>>,
    ) -> Arc<Self> {
        Self::with_app_instances(backend, vec![app], app_name, script_state)
            .expect("single application instance is valid")
    }

    pub fn with_app_instances(
        backend: B,
        apps: Vec<AppInstance>,
        app_name: String,
        script_state: Arc<Mutex<Value>>,
    ) -> Result<Arc<Self>, Error> {
        Self::with_target(
            backend,
            apps,
            app_name,
            script_state,
            None,
            Impact::Standard,
        )
    }

    pub fn with_application_target(
        backend: B,
        target: ApplicationTarget,
        script_state: Arc<Mutex<Value>>,
    ) -> Result<Arc<Self>, Error> {
        Self::with_policy(backend, target, script_state, Impact::Standard)
    }

    fn with_policy(
        backend: B,
        target: ApplicationTarget,
        script_state: Arc<Mutex<Value>>,
        impact: Impact,
    ) -> Result<Arc<Self>, Error> {
        Self::with_target(
            backend,
            target.instances,
            target.name,
            script_state,
            Some(target.app_id),
            impact,
        )
    }

    fn with_target(
        backend: B,
        apps: Vec<AppInstance>,
        app_name: String,
        script_state: Arc<Mutex<Value>>,
        app_id: Option<String>,
        impact: Impact,
    ) -> Result<Arc<Self>, Error> {
        let app_ref = reference("app")?;
        let supported = Capability::ALL
            .into_iter()
            .filter(|c| backend.supports(*c))
            .collect();
        let coverage = backend.coverage();
        let conditions = backend.conditions();
        let observe_scopes = ObserveScopeKind::ALL
            .into_iter()
            .filter(|scope| {
                backend.supports(Capability::Observe) && backend.supports_observe_scope(*scope)
            })
            .collect();
        let owner = Arc::new(Self {
            session: Mutex::new(None),
            impact,
            runtime: match app_id {
                Some(id) => Runtime::for_application(backend, id, apps, OBSERVATION_TTL)?,
                None => Runtime::with_apps(backend, apps, OBSERVATION_TTL)?,
            },
            coverage,
            conditions,
            observe_scopes,
            app_name,
            app_ref,
            supported,
            state: Mutex::new(State {
                terminal: None,
                shutdown_error: None,
                active: None,
                reconciling: false,
                jobs: Vec::new(),
                windows: HashMap::new(),
                scene: scene::SceneState::default(),
                observations: Vec::new(),
                script_state,
            }),
            finished: Condvar::new(),
            retention: RetentionPolicy::DEFAULT,
        });
        Ok(owner)
    }

    pub fn instances(&self) -> Vec<AppInstance> {
        self.runtime.instances()
    }

    pub fn reconcile_instances(&self, apps: Vec<AppInstance>) -> Result<(), Error> {
        {
            let mut state = self.state.lock().unwrap();
            if let Some(error) = &state.terminal {
                return Err(error.clone());
            }
            if state.active.is_some() || state.reconciling {
                return Err(Error::Busy);
            }
            state.reconciling = true;
        }
        let previous = self.runtime.instances();
        let result = catch_unwind(AssertUnwindSafe(|| self.runtime.reconcile_instances(apps)));
        let (result, panicked) = match result {
            Ok(result) => (result, false),
            Err(_) => (
                Err(Error::BackendFailed(
                    "Instance reconciliation panicked".into(),
                )),
                true,
            ),
        };
        let cleanup = self.runtime.cleanup_error().or_else(|| {
            panicked.then(|| Error::NativeFailure {
                code: "shutdown_failed".into(),
                message: "Instance binding cleanup panicked; native resource settlement is unknown"
                    .into(),
            })
        });
        if cleanup.is_some() || panicked {
            self.record_shutdown_error(cleanup.clone(), None);
            self.close();
        }
        let members = self.runtime.instances();
        // Enumeration order is presentation, not application membership. Compare
        // normalized members after reconciliation, including duplicate removal.
        let changed =
            previous.len() != members.len() || previous.iter().any(|app| !members.contains(app));
        let mut state = self.state.lock().unwrap();
        if result.is_ok() && state.terminal.is_none() {
            if changed {
                state.scene = scene::SceneState::default();
            }
            state
                .windows
                .retain(|_, target| members.contains(&target.app));
            let windows = &state.windows.keys().cloned().collect::<Vec<_>>();
            state
                .observations
                .retain(|snapshot| windows.contains(&snapshot.window_ref));
        }
        state.reconciling = false;
        self.finished.notify_all();
        if let Some(error) = cleanup {
            return Err(error);
        }
        result?;
        state.terminal.clone().map_or(Ok(()), Err)
    }
    pub fn handle(self: &Arc<Self>, request: Request) -> Reply {
        match request {
            Request::Describe => self.describe(),
            Request::Submit(submit) => self.submit(submit),
            Request::Result { request_id } => self.result(&request_id),
            Request::Cancel { request_id } => self.cancel(&request_id),
            Request::Close => self.close(),
        }
    }
    fn record_shutdown_error(
        &self,
        error: Option<Error>,
        active: Option<&str>,
    ) -> Option<WireError> {
        let error = error.map(|error| wire::core_error(&error))?;
        let mut state = self.state.lock().unwrap();
        let error = state.shutdown_error.get_or_insert(error).clone();
        if let Some(job) = state
            .jobs
            .iter_mut()
            .find(|job| Some(job.submitted.request_id.as_str()) == active)
        {
            job.shutdown_error.get_or_insert_with(|| error.clone());
            if let Some(run) = &mut job.script {
                run.shutdown_error.get_or_insert_with(|| error.clone());
            }
        }
        Some(error)
    }
    fn observe_cleanup_failure(&self, id: &str) {
        if let Some(error) = self.runtime.cleanup_error() {
            // Preserve cleanup independently from the already-produced native
            // result. A JS catch must not reopen execution or commit state.
            self.record_shutdown_error(Some(error), Some(id));
            let open = self.state.lock().unwrap().terminal.is_none();
            if open {
                self.close();
            }
        }
    }
    fn cleanup_terminal(&self) -> Option<WireError> {
        let (reason, active) = {
            let state = self.state.lock().unwrap();
            (state.terminal.clone(), state.active.clone())
        };
        let result = match reason {
            Some(Error::Cancelled) => self.runtime.cancel(),
            _ => self.runtime.close(),
        };
        self.record_shutdown_error(result.err(), active.as_deref())
    }
    fn checked_state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
    fn describe(&self) -> Reply {
        let state = self.checked_state();
        let app = json!({"app_ref":self.app_ref,"name":self.app_name});
        Reply::plain(json!({
            "version":1,"app":app,
            "supported_capabilities":self.supported.iter().map(|c|c.as_str()).collect::<Vec<_>>(),
            "supported_observe_scopes":self.observe_scopes.iter().map(|scope|scope.as_str()).collect::<Vec<_>>(),
            "supported_window_wait_states":self.runtime.supported_window_wait_states().iter().map(|state|state.as_str()).collect::<Vec<_>>(),
            "context":{"state":context_state(&state),"terminal_reason":state.terminal.as_ref().map(core_error),
                "shutdown_error":state.shutdown_error.as_ref().map(error_json)},
            "script":scripts::description(),
            "limits":{"retained_executions":self.retention.records,"max_payload_bytes":self.retention.payload_bytes,
                "observation_ttl_ms":OBSERVATION_TTL.as_millis(),
                "result_retention":"bounded completed history; payloads may be evicted before receipts"},
            "coverage":self.coverage,"conditions":self.conditions,
            "semantics":{"cancel":"terminal for the context; obtain the original receipt with result",
                "retry":"same retained request_id and command returns the existing record; expired IDs are new work, so never resubmit uncertain actions",
                "references":"opaque and context-local; stable windows, one semantic query and pixel binding per window; actions consume both kinds on the target window",
                "effects":"dispatched does not mean confirmed; observe independently"}
        }))
    }
    fn submit(self: &Arc<Self>, submitted: Submit) -> Reply {
        let mut state = self.checked_state();
        if let Some(job) = state
            .jobs
            .iter()
            .find(|j| j.submitted.request_id == submitted.request_id)
        {
            return if job.submitted == submitted {
                self.job_reply(job)
            } else {
                problem(
                    "request_conflict",
                    "This accepted request_id already has a different command",
                )
            };
        }
        if let Some(error) = &state.terminal {
            return Reply::error(wire::core_error(error));
        }
        if state.active.is_some() || state.reconciling {
            return Reply::error(wire::core_error(&Error::Busy));
        }
        if submitted.target.app_ref != self.app_ref {
            return Reply::error(wire::core_error(&Error::WrongApp));
        }
        // History is a sliding window, independent of app state and native refs.
        // An active job is never evicted; the admission checks above exclude it.
        while state.jobs.len() >= self.retention.records.max(1) {
            let Some(index) = state.jobs.iter().position(|job| job.completed.is_some()) else {
                break;
            };
            state.jobs.remove(index);
        }
        let id = submitted.request_id.clone();
        state.active = Some(id.clone());
        state.jobs.push(Job {
            submitted: submitted.clone(),
            completed: None,
            shutdown_error: None,
            script: match &submitted.command {
                Command::App { timeout_ms, .. } | Command::Script { timeout_ms, .. } => Some(
                    app_execution::AppRun::new(Instant::now() + Duration::from_millis(*timeout_ms)),
                ),
                _ => None,
            },
        });
        let accepted = self.job_reply(state.jobs.last().unwrap());
        let owner = self.clone();
        // The reservation exists before any thread can dispatch. No execution queue.
        let launch = std::thread::Builder::new()
            .name("dtw-app-call".into())
            .spawn(move || {
                #[cfg(feature = "acceptance-trace")]
                crate::acceptance_trace::start(&submitted.request_id);
                let result = catch_unwind(AssertUnwindSafe(|| owner.execute(&submitted)));
                #[cfg(feature = "acceptance-trace")]
                crate::acceptance_trace::finish(
                    result.is_ok(),
                    !result
                        .as_ref()
                        .is_ok_and(|work| work.completed.error.is_none()),
                );
                let work = match result {
                    Ok(work) => work,
                    Err(_) => {
                        if matches!(
                            &submitted.command,
                            Command::App { .. } | Command::Script { .. }
                        ) {
                            owner.stop_execution(&submitted.request_id, Error::Closed);
                            owner.abandon_execution_step(&submitted.request_id);
                        } else {
                            let _ = owner.close();
                        }
                        let error =
                            Error::BackendFailed("Execution panicked; context closed".into());
                        if is_action(&submitted.command) {
                            Work::action(ActionReceipt {
                                outcome: ActionOutcome::unknown(error),
                                provider_outcome: None,
                                interruption: Some(Error::Closed),
                            })
                        } else {
                            Work::read_error(error)
                        }
                    }
                };
                owner.complete(&submitted.request_id, work);
            });
        if let Err(error) = launch {
            let work = Work::rejected(
                &state.jobs.last().unwrap().submitted.command,
                Error::BackendFailed(format!("Cannot start execution: {error}")),
            );
            state.jobs.last_mut().unwrap().completed = Some(work.completed);
            state.active = None;
            self.finished.notify_all();
            return self.job_reply(state.jobs.last().unwrap());
        }
        accepted
    }
    fn result(&self, id: &str) -> Reply {
        let state = self.state.lock().unwrap();
        state
            .jobs
            .iter()
            .find(|j| j.submitted.request_id == id)
            .map(|job| self.job_reply(job))
            .unwrap_or_else(|| {
                problem(
                    "unknown_request",
                    "This request is not in retained history; it may have expired or never existed here. Missing history does not prove no effect; no work was replayed",
                )
            })
    }
    // Once the session has copied a settled result, it owns the only historical
    // receipt. Removing the Job leaves committed app state and native refs intact.
    fn release_completed_job(&self, id: &str) {
        let mut state = self.state.lock().unwrap();
        if state.active.as_deref() != Some(id) {
            state
                .jobs
                .retain(|job| job.submitted.request_id != id || job.completed.is_none());
        }
    }
    fn job_reply(&self, job: &Job) -> Reply {
        let done = job.completed.as_ref();
        let error = done.and_then(|d| d.error.as_ref());
        let mut data = json!({"version":1,"request_id":job.submitted.request_id,"app_ref":self.app_ref,
                "operation":operation(&job.submitted.command),
                "status":if done.is_some() {"completed"} else {"running"},
                "value":done.and_then(|d|d.value.as_ref()),
                "error":error.map(error_json),
                "receipt":done.and_then(|d|d.receipt.as_ref()).map(wire::receipt),
                "payload_expired":done.is_some_and(|d|d.payload_expired)});
        if let Some(script) = &job.script {
            data["script"] = script.json();
        }
        if let Some(error) = &job.shutdown_error {
            data["shutdown_error"] = error_json(error);
        }
        Reply {
            data,
            image: done.and_then(|d| d.image.clone()),
            is_error: error.is_some() || job.shutdown_error.is_some(),
        }
    }
    fn execute(&self, submitted: &Submit) -> Work {
        match &submitted.command {
            Command::App { .. } => self.execute_app(submitted),
            Command::Script { .. } => self.execute_script(submitted),
            _ => self.execute_atomic(submitted, Instant::now() + Duration::from_secs(15)),
        }
    }
    // Called under the outer job reservation, including every script Host Call.
    fn execute_atomic(&self, submitted: &Submit, deadline: Instant) -> Work {
        if is_action(&submitted.command) {
            let stage = if matches!(submitted.command, Command::Launch) {
                "launch"
            } else {
                "target"
            };
            if let Some(error) = self.input_denial(&submitted.request_id, stage) {
                return Work::rejected(&submitted.command, error);
            }
        }
        let work = self.execute_atomic_inner(submitted, deadline);
        // Core is the authority on admission and consumption. Keep only a light
        // tombstone for stale-ref diagnostics after it has released a binding.
        // In particular, an invalid point must not consume a still-live image.
        let members = self.runtime.instances();
        let mut state = self.state.lock().unwrap();
        state
            .windows
            .retain(|_, target| members.contains(&target.app));
        if matches!(submitted.command, Command::CloseWindow)
            && work.completed.receipt.as_ref().is_some_and(|receipt| {
                receipt.outcome.evidence == EffectEvidence::Confirmed("window_closed".into())
            })
        {
            if let Some(reference) = &submitted.target.window_ref {
                state.windows.remove(reference);
            }
        }
        state
            .observations
            .retain(|snapshot| snapshot.expires_at > Instant::now());
        for snapshot in &mut state.observations {
            if !snapshot.retired && !self.runtime.retains_observation(snapshot.core) {
                snapshot.elements = HashMap::new();
                snapshot.cursor = None;
                snapshot.retired = true;
            }
        }
        drop(state);
        self.observe_cleanup_failure(&submitted.request_id);
        work
    }
    fn execute_atomic_inner(&self, submitted: &Submit, deadline: Instant) -> Work {
        match &submitted.command {
            Command::Find {
                selector,
                timeout_ms,
            }
            | Command::Wait {
                selector,
                timeout_ms,
                ..
            }
            | Command::PressSelected {
                selector,
                timeout_ms,
            }
            | Command::SetValueSelected {
                selector,
                timeout_ms,
                ..
            } => {
                return self.select_element(submitted, selector, *timeout_ms, deadline);
            }
            _ => {}
        }
        if let Command::ContinueObservation { cursor } = &submitted.command {
            return self.continue_observation(cursor, deadline);
        }
        if let Command::SelectWindow {
            title,
            window_ref,
            timeout_ms,
        } = &submitted.command
        {
            return self.select_window(
                submitted,
                title.as_deref(),
                window_ref.as_deref(),
                *timeout_ms,
                deadline,
            );
        }
        if submitted.command == Command::Launch {
            return Work::action(self.runtime.launch_until(deadline));
        }
        if let Command::Quit { window_ref } = &submitted.command {
            let target = if let Some(reference) = window_ref {
                let Some(target) = self.state.lock().unwrap().windows.get(reference).cloned()
                else {
                    return Work::rejected(&submitted.command, Error::TargetChanged);
                };
                Some(target)
            } else {
                None
            };
            return Work::action(self.runtime.quit_until(target.as_ref(), deadline));
        }
        if submitted.command == Command::Windows {
            return match self.runtime.windows_until(deadline) {
                Err(error) => {
                    // A successful read-only retry cannot restore this match.
                    self.state.lock().unwrap().scene.invalidate_frame();
                    Work::read_error(error)
                }
                Ok(inventory) => {
                    let mut value = app_inventory_report(&inventory);
                    let proven: Vec<_> = inventory
                        .instances
                        .iter()
                        .filter(|instance| instance.report.is_ok())
                        .map(|instance| instance.app.clone())
                        .collect();
                    let windows = inventory.windows;
                    if windows.len() > 256 {
                        return Work::read_error(Error::BackendFailed(
                            "Window inventory exceeds protocol limit".into(),
                        ));
                    }
                    let mut state = self.state.lock().unwrap();
                    // A failed member's inventory is not proof of disappearance.
                    // Keep those private mappings, but return only freshly proven windows.
                    let mut bound: HashMap<_, _> = state
                        .windows
                        .iter()
                        .filter(|(_, target)| !proven.contains(&target.app))
                        .map(|(key, target)| (key.clone(), target.clone()))
                        .collect();
                    let mut rows = Vec::with_capacity(windows.len());
                    for window in windows {
                        let key = match state
                            .windows
                            .iter()
                            .find(|(_, target)| **target == window.target)
                        {
                            Some((key, _)) => key.clone(),
                            None => match reference("win") {
                                Ok(key) => key,
                                Err(error) => return Work::read_error(error),
                            },
                        };
                        let mut row =
                            json!({"window_ref":key,"title":window.title,"visible":window.visible});
                        if let Some(scene) = window.scene {
                            row["scene"] = json!({"bounds":scene.bounds(),"rank":scene.rank});
                            if let Some(focused) = scene.keyboard_focused {
                                row["scene"]["keyboard_focused"] = json!(focused);
                            }
                            if let Some(modal) = scene.keyboard_modal {
                                row["scene"]["keyboard_modal"] = json!(modal);
                            }
                            if let Some(candidate) = scene.semantic_candidate {
                                row["scene"]["semantic_candidate"] = json!(candidate);
                            }
                        }
                        rows.push(row);
                        bound.insert(key, window.target);
                    }
                    state.scene.check_frame_inventory(&rows, &value["coverage"]);
                    Work {
                        completed: Completed {
                            value: Some({
                                value["windows"] = json!(rows);
                                value
                            }),
                            image: None,
                            receipt: None,
                            error: None,
                            payload_bytes: 0,
                            payload_expired: false,
                        },
                        publication: Publication::Windows(bound),
                        state_update: None,
                    }
                }
            };
        }
        let target = {
            let state = self.state.lock().unwrap();
            if let Some(error) = &state.terminal {
                return Work::rejected(&submitted.command, error.clone());
            }
            submitted
                .target
                .window_ref
                .as_ref()
                .and_then(|id| state.windows.get(id))
                .cloned()
        };
        let Some(target) = target else {
            return Work::rejected(&submitted.command, Error::TargetChanged);
        };
        match &submitted.command {
            Command::CloseWindow => {
                Work::action(self.runtime.close_window_until(&target, deadline))
            }
            Command::WaitForWindow { state, timeout_ms } => {
                self.wait_for_window(submitted, &target, *state, *timeout_ms, deadline)
            }
            Command::ObserveScoped { query, scope } => {
                let bound = (|| match scope {
                    wire::DiscoveryScope::Menu => Ok((ObserveScope::Menu, None)),
                    wire::DiscoveryScope::NamedWindow => Ok((ObserveScope::NamedWindow, None)),
                    wire::DiscoveryScope::Descendants {
                        observation_ref,
                        element_ref,
                    } => {
                        let (reference, element) =
                            self.bound_element(observation_ref, element_ref)?;
                        Ok((ObserveScope::Descendants(element), Some(reference)))
                    }
                    wire::DiscoveryScope::Subtree {
                        observation_ref,
                        element_ref,
                    } => {
                        let (reference, element) =
                            self.bound_element(observation_ref, element_ref)?;
                        Ok((ObserveScope::Subtree(element), Some(reference)))
                    }
                    wire::DiscoveryScope::Region {
                        observation_ref,
                        region,
                    } => {
                        let state = self.state.lock().unwrap();
                        let snapshot = state
                            .observations
                            .iter()
                            .find(|o| o.public == *observation_ref)
                            .ok_or(Error::InvalidObservation)?;
                        if snapshot.retired {
                            return Err(Error::StaleObservation);
                        }
                        Ok((ObserveScope::Region(*region), Some(snapshot.core)))
                    }
                })();
                let read = bound.and_then(|(scope, reference)| {
                    self.runtime
                        .observe_scoped_until(&target, query, scope, reference, deadline)
                });
                match read {
                    Ok(observation) => self.observation(
                        submitted.target.window_ref.as_deref().unwrap(),
                        observation,
                        None,
                    ),
                    Err(error) => Work::read_error(error),
                }
            }
            Command::ReadText {
                observation_ref,
                element_ref,
                offset,
                limit,
            } => {
                let read = self.bound_element(observation_ref, element_ref).and_then(
                    |(reference, element)| {
                        self.runtime.read_text_until(
                            &target,
                            reference,
                            TextRequest {
                                element,
                                offset: *offset,
                                limit: *limit,
                            },
                            deadline,
                        )
                    },
                );
                match read {
                    Ok(page) => Work {
                        completed: Completed {
                            value: Some(
                                json!({"text":page.text,"offset":page.offset,"next_offset":page.next_offset,"total_length":page.total_length,"unit":"utf16"}),
                            ),
                            image: None,
                            receipt: None,
                            error: None,
                            payload_bytes: 0,
                            payload_expired: false,
                        },
                        publication: Publication::None,
                        state_update: None,
                    },
                    Err(error) => Work::read_error(error),
                }
            }
            Command::Observe
            | Command::ObserveQuery(_)
            | Command::Capture
            | Command::FrameCheck => {
                let window_ref = submitted
                    .target
                    .window_ref
                    .as_deref()
                    .expect("resolved window");
                let kind = if matches!(submitted.command, Command::Capture | Command::FrameCheck) {
                    ObservationKind::Pixels
                } else {
                    ObservationKind::Semantic
                };
                #[cfg(target_os = "windows")]
                if matches!(submitted.command, Command::Capture) {
                    return self.capture_with_preparation(
                        Some(submitted),
                        &target,
                        window_ref,
                        None,
                        deadline,
                    );
                }
                // New reads retire only their own slot, including a failed replacement.
                self.state
                    .lock()
                    .unwrap()
                    .observations
                    .retain(|snapshot| snapshot.window_ref != window_ref || snapshot.kind != kind);
                let read = match &submitted.command {
                    Command::Observe => self.runtime.observe_query_until(
                        &target,
                        &ObserveQuery::default(),
                        deadline,
                    ),
                    Command::ObserveQuery(query) => {
                        self.runtime.observe_query_until(&target, query, deadline)
                    }
                    Command::FrameCheck => self.runtime.capture_for_frame_until(&target, deadline),
                    _ => self.runtime.capture_until(&target, deadline),
                };
                match read {
                    Err(error) => Work::read_error(error),
                    Ok(observation) => self.observation(window_ref, observation, None),
                }
            }
            Command::Press {
                observation_ref,
                element_ref,
            }
            | Command::SetValue {
                observation_ref,
                element_ref,
                ..
            }
            | Command::TypeTextAt {
                observation_ref,
                element_ref,
                ..
            }
            | Command::ShowMenu {
                observation_ref,
                element_ref,
            }
            | Command::SelectOption {
                observation_ref,
                element_ref,
                ..
            } => {
                let bound = {
                    let state = self.state.lock().unwrap();
                    if let Some(error) = &state.terminal {
                        return Work::rejected(&submitted.command, error.clone());
                    }
                    let snapshot = state
                        .observations
                        .iter()
                        .find(|o| o.public == *observation_ref);
                    match snapshot {
                        Some(o) if o.retired => {
                            return Work::rejected(&submitted.command, Error::StaleObservation)
                        }
                        Some(o) => o
                            .elements
                            .get(element_ref)
                            .map(|element| (o.core, *element)),
                        None => None,
                    }
                };
                match bound {
                    Some((observation, element)) => Work::action(match &submitted.command {
                        Command::SetValue { value, .. } => self.runtime.set_value_until(
                            &target,
                            observation,
                            element,
                            value,
                            deadline,
                        ),
                        Command::ShowMenu { .. } => {
                            self.runtime
                                .show_menu_until(&target, observation, element, deadline)
                        }
                        Command::SelectOption { option, .. } => self.runtime.select_option_until(
                            &target,
                            observation,
                            element,
                            option,
                            deadline,
                        ),
                        Command::TypeTextAt { text, .. } => self.runtime.type_text_at_until(
                            &target,
                            observation,
                            element,
                            text,
                            deadline,
                        ),
                        _ => self
                            .runtime
                            .press_until(&target, observation, element, deadline),
                    }),
                    None => Work::rejected(&submitted.command, Error::InvalidObservation),
                }
            }
            Command::Click {
                observation_ref,
                x,
                y,
            }
            | Command::ClickWithOptions {
                observation_ref,
                x,
                y,
                ..
            }
            | Command::ClickNormalized {
                observation_ref,
                x,
                y,
                ..
            } => {
                let bound = {
                    let state = self.state.lock().unwrap();
                    if let Some(error) = &state.terminal {
                        return Work::rejected(&submitted.command, error.clone());
                    }
                    state
                        .observations
                        .iter()
                        .find(|o| o.public == *observation_ref)
                        .map(|o| (o.core, o.image_size))
                };
                match bound {
                    Some((observation, image_size)) => {
                        let options = match submitted.command {
                            Command::ClickWithOptions { options, .. }
                            | Command::ClickNormalized { options, .. } => options,
                            _ => ClickOptions::default(),
                        };
                        let point = if matches!(submitted.command, Command::ClickNormalized { .. })
                        {
                            let Some((width, height)) = image_size else {
                                return Work::rejected(
                                    &submitted.command,
                                    Error::InvalidObservation,
                                );
                            };
                            if !(0.0..1000.0).contains(x) || !(0.0..1000.0).contains(y) {
                                return Work::rejected(&submitted.command, Error::InvalidPoint);
                            }
                            PixelPoint {
                                x: x / 1000.0 * f64::from(width),
                                y: y / 1000.0 * f64::from(height),
                            }
                        } else {
                            PixelPoint { x: *x, y: *y }
                        };
                        Work::action(self.runtime.click_with_options_until(
                            &target,
                            observation,
                            point,
                            options,
                            deadline,
                        ))
                    }
                    None => Work::rejected(&submitted.command, Error::InvalidObservation),
                }
            }
            Command::Scroll {
                observation_ref,
                anchor,
                delta_x,
                delta_y,
            } => {
                let bound = (|| {
                    let state = self.state.lock().unwrap();
                    if let Some(error) = &state.terminal {
                        return Err(error.clone());
                    }
                    let snapshot = state
                        .observations
                        .iter()
                        .find(|o| o.public == *observation_ref)
                        .ok_or(Error::InvalidObservation)?;
                    if snapshot.retired {
                        return Err(Error::StaleObservation);
                    }
                    let anchor = match anchor {
                        wire::ScrollLocation::Pixels(point) => ScrollAnchor::Pixels(*point),
                        wire::ScrollLocation::Element(element) => ScrollAnchor::Element(
                            *snapshot
                                .elements
                                .get(element)
                                .ok_or(Error::ElementNotFound)?,
                        ),
                    };
                    Ok((
                        snapshot.core,
                        ScrollRequest {
                            anchor,
                            delta_x: *delta_x,
                            delta_y: *delta_y,
                        },
                    ))
                })();
                match bound {
                    Ok((observation, scroll)) => Work::action(self.runtime.scroll_at_until(
                        &target,
                        observation,
                        scroll,
                        deadline,
                    )),
                    Err(error) => Work::rejected(&submitted.command, error),
                }
            }
            Command::Input(input) => {
                Work::action(self.runtime.input_until(&target, input, deadline))
            }
            Command::SelectWindow { .. }
            | Command::Launch
            | Command::Quit { .. }
            | Command::Windows
            | Command::Script { .. }
            | Command::App { .. }
            | Command::ContinueObservation { .. }
            | Command::Find { .. }
            | Command::Wait { .. }
            | Command::PressSelected { .. }
            | Command::SetValueSelected { .. } => {
                unreachable!()
            }
        }
    }
    fn bound_element(
        &self,
        observation: &str,
        element: &str,
    ) -> Result<(ObservationRef, ElementId), Error> {
        let state = self.state.lock().unwrap();
        let snapshot = state
            .observations
            .iter()
            .find(|o| o.public == observation)
            .ok_or(Error::InvalidObservation)?;
        if snapshot.retired {
            return Err(Error::StaleObservation);
        }
        Ok((
            snapshot.core,
            *snapshot
                .elements
                .get(element)
                .ok_or(Error::ElementNotFound)?,
        ))
    }
    fn continue_observation(&self, cursor: &str, deadline: Instant) -> Work {
        let (previous, target) = {
            let mut state = self.state.lock().unwrap();
            if let Some(error) = &state.terminal {
                return Work::read_error(error.clone());
            }
            let Some(index) = state
                .observations
                .iter()
                .position(|snapshot| snapshot.cursor.as_deref() == Some(cursor))
            else {
                return Work::read_error(Error::NativeFailure {
                    code: "stale_cursor".into(),
                    message:
                        "Cursor is unknown, consumed, or no longer current; start a new observation"
                            .into(),
                });
            };
            // A cursor advances once. Failure retires this query; never retry a partially advanced native frontier.
            let previous = state.observations.remove(index);
            let Some(target) = state.windows.get(&previous.window_ref).cloned() else {
                return Work::read_error(Error::TargetChanged);
            };
            (previous, target)
        };
        match self
            .runtime
            .continue_observation_until(&target, previous.core, deadline)
        {
            Ok(observation) => {
                self.observation(&previous.window_ref.clone(), observation, Some(previous))
            }
            Err(error) => Work::read_error(error),
        }
    }
    fn observation(
        &self,
        window_ref: &str,
        observation: Observation,
        previous: Option<Snapshot>,
    ) -> Work {
        self.observation_with_size(window_ref, observation, previous, None)
    }

    fn observation_with_size(
        &self,
        window_ref: &str,
        observation: Observation,
        previous: Option<Snapshot>,
        size: Option<(u32, u32)>,
    ) -> Work {
        let mut snapshot = match previous {
            Some(snapshot) => snapshot,
            None => Snapshot {
                core: observation.reference,
                elements: HashMap::new(),
                public: match reference("obs") {
                    Ok(key) => key,
                    Err(error) => return Work::read_error(error),
                },
                window_ref: window_ref.into(),
                kind: observation.kind,
                image_size: size.or_else(|| {
                    observation
                        .image
                        .as_ref()
                        .map(|image| (image.width, image.height))
                }),
                cursor: None,
                retired: false,
                expires_at: Instant::now() + OBSERVATION_TTL,
            },
        };
        let mut rows = Vec::with_capacity(observation.elements.len());
        for element in observation.elements {
            let id = match reference("el") {
                Ok(key) => key,
                Err(error) => return Work::read_error(error),
            };
            let mut row = json!({"element_ref":id,"identity":element.identity,"rebind_identity":element.rebind_identity,"label":element.label,"can_press":element.can_press,"role":element.role,"name":element.name,"value":element.value,"enabled":element.enabled,"actions":element.actions});
            if element.focused {
                row["focused"] = json!(true);
            }
            if element.name_incomplete {
                row["name_incomplete"] = json!(true);
            }
            if element.value_truncated {
                row["value_truncated"] = json!(true);
            }
            snapshot.elements.insert(id, element.id);
            rows.push(row);
        }
        let mut value = json!({"window_ref":window_ref,"observation_ref":snapshot.public,
            "kind":match observation.kind {ObservationKind::Semantic=>"semantic",ObservationKind::Pixels=>"pixels"}});
        if let Some(page) = observation.discovery {
            snapshot.cursor = if page.has_more {
                match reference("cur") {
                    Ok(key) => Some(key),
                    Err(error) => return Work::read_error(error),
                }
            } else {
                None
            };
            value["next"] = json!(snapshot.cursor);
            value["coverage"] =
                json!({"complete":page.complete,"reason":page.reason,"visited":page.visited});
        }
        let image = if let Some(frame) = observation.image {
            value["image"] = json!({"width":frame.width,"height":frame.height,"coordinate_space":"image_pixels"});
            if frame.masked {
                value["image"]["masked"] = json!(true);
            }
            if let Some(foreground) = frame.foreground {
                value["image"]["foreground"] = crate::image_wire::foreground_json(foreground);
            }
            #[cfg(feature = "acceptance-trace")]
            let _stage = crate::acceptance_trace::stage("encode");
            Some(Arc::new(
                base64::engine::general_purpose::STANDARD.encode(frame.png),
            ))
        } else {
            value["elements"] = json!(rows);
            None
        };
        Work {
            completed: Completed {
                value: Some(value),
                image,
                receipt: None,
                error: None,
                payload_bytes: 0,
                payload_expired: false,
            },
            publication: Publication::Observation(snapshot),
            state_update: None,
        }
    }
    fn complete(&self, id: &str, mut work: Work) {
        self.observe_cleanup_failure(id);
        // Recheck immediately at the state commit boundary. A script that
        // finishes on the deadline must not commit state or retain an idle worker.
        let mut state = loop {
            let state = self.state.lock().unwrap();
            let script = state
                .jobs
                .iter()
                .find(|j| j.submitted.request_id == id)
                .and_then(|j| j.script.as_ref());
            if let Some(script) = script {
                if state.terminal.is_none() && Instant::now() >= script.deadline {
                    drop(state);
                    let reason = Error::TimedOut;
                    self.stop_execution(id, reason.clone());
                    work.completed.error = Some(wire::core_error(&reason));
                    work.state_update = None;
                    continue;
                }
            }
            break state;
        };
        // Cancellation can win during execution cleanup after native dispatch.
        // Both entrypoints must retain that terminal cause, independently of
        // whether JavaScript has a state update to commit.
        if work.completed.error.is_none()
            && state
                .jobs
                .iter()
                .any(|job| job.submitted.request_id == id && job.script.is_some())
        {
            work.completed.error = state.terminal.as_ref().map(wire::core_error);
        }
        if let Some(next) = work.state_update.take() {
            if state.terminal.is_none() && work.completed.error.is_none() {
                *state.script_state.lock().unwrap() = next;
                state
                    .jobs
                    .iter_mut()
                    .find(|j| j.submitted.request_id == id)
                    .unwrap()
                    .script
                    .as_mut()
                    .unwrap()
                    .state_committed = true;
            }
        }
        apply_publication(&mut state, work.publication);
        work.completed.payload_bytes = work
            .completed
            .value
            .as_ref()
            .map_or(0, |v| v.to_string().len())
            + work.completed.image.as_ref().map_or(0, |i| i.len());
        state
            .jobs
            .iter_mut()
            .find(|j| j.submitted.request_id == id)
            .unwrap()
            .completed = Some(work.completed);
        let mut bytes: usize = state
            .jobs
            .iter()
            .filter_map(|j| j.completed.as_ref())
            .map(|c| c.payload_bytes)
            .sum();
        for job in &mut state.jobs {
            if bytes <= self.retention.payload_bytes {
                break;
            }
            if let Some(done) = &mut job.completed {
                if done.payload_bytes > 0 {
                    bytes -= done.payload_bytes;
                    done.value = None;
                    done.image = None;
                    done.payload_bytes = 0;
                    done.payload_expired = true;
                }
            }
        }
        state.active = None;
        self.finished.notify_all();
    }
    fn cancel(&self, id: &str) -> Reply {
        {
            let mut state = self.checked_state();
            if state.active.as_deref() != Some(id)
                || (state.terminal.is_some() && !matches!(state.terminal, Some(Error::Cancelled)))
            {
                return Reply::plain(json!({"version":1,"request_id":id,"cancel_requested":false,
                    "context_state":context_state(&state),"terminal_reason":state.terminal.as_ref().map(core_error),
                    "shutdown_error":state.shutdown_error.as_ref().map(error_json)}));
            }
            // Compare the active ID and close admission atomically. A stale cancel
            // can never stop a new job admitted between this check and Core.cancel.
            if state.terminal.is_none() {
                state.terminal = Some(Error::Cancelled);
            }
            app_execution::cancel_active(&state);
            state.windows.clear();
            state.observations.clear();
        }
        let error = self.cleanup_terminal();
        Reply {
            data: json!({"version":1,"request_id":id,"cancel_requested":true,
            "context_state":"cancelled","terminal_reason":core_error(&Error::Cancelled),
            "shutdown_error":error.as_ref().map(error_json)}),
            image: None,
            is_error: error.is_some(),
        }
    }
    pub fn close(&self) -> Reply {
        {
            let mut state = self.checked_state();
            if state.terminal.is_none() {
                state.terminal = Some(Error::Closed);
            }
            if !matches!(state.terminal, Some(Error::TimedOut)) {
                app_execution::cancel_active(&state);
            }
            state.windows.clear();
            state.observations.clear();
        }
        self.cleanup_terminal();
        let state = self.state.lock().unwrap();
        Reply {
            data: json!({"version":1,"context_state":context_state(&state),
            "terminal_reason":state.terminal.as_ref().map(core_error),
            "shutdown_error":state.shutdown_error.as_ref().map(error_json)}),
            image: None,
            is_error: state.shutdown_error.is_some(),
        }
    }
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let until = Instant::now() + timeout;
        let mut state = self.state.lock().unwrap();
        while state.active.is_some() || state.reconciling {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            state = self.finished.wait_timeout(state, left).unwrap().0;
        }
        true
    }
}
fn apply_publication(state: &mut State, publication: Publication) {
    if state.terminal.is_some() {
        return;
    }
    match publication {
        Publication::Windows(windows) => {
            state.windows = windows;
            state
                .observations
                .retain(|snapshot| state.windows.contains_key(&snapshot.window_ref));
        }
        Publication::Observation(observation) => {
            state.observations.retain(|old| {
                old.expires_at > Instant::now()
                    && (old.window_ref != observation.window_ref || old.kind != observation.kind)
            });
            state.observations.push(observation);
        }
        Publication::None => {}
    }
}

fn app_inventory_report(inventory: &AppWindowInventory) -> Value {
    if inventory.instances.len() == 1 {
        if let Ok(report) = &inventory.instances[0].report {
            return wire::inventory_report(report, true);
        }
    }
    let reports: Vec<_> = inventory
        .instances
        .iter()
        .filter_map(|instance| instance.report.as_ref().ok())
        .collect();
    let errors: Vec<_> = inventory
        .instances
        .iter()
        .filter_map(|instance| instance.report.as_ref().err())
        .collect();
    aggregate_inventory_report(&reports, &errors, inventory.windows.len())
}

fn unavailable_app_inventory(errors: &[Error]) -> Value {
    aggregate_inventory_report(&[], &errors.iter().collect::<Vec<_>>(), 0)
}

fn aggregate_inventory_report(
    reports: &[&InventoryReport],
    failures: &[&Error],
    window_count: usize,
) -> Value {
    let mut errors: Vec<_> = failures.iter().map(|error| core_error(error)).collect();
    for error in &mut errors {
        if let Some(message) = error["message"].as_str() {
            if message.len() > 1024 {
                let mut end = 1024;
                while !message.is_char_boundary(end) {
                    end -= 1;
                }
                error["message"] = json!(&message[..end]);
                error["message_truncated"] = json!(true);
            }
        }
    }
    // At most 32 validated members, each with 32 counters and 8 error codes.
    // Same-provider counters retain their names; heterogeneous providers are
    // namespaced so unrelated counters are never combined under one meaning.
    let same_provider = reports.first().is_some_and(|first| {
        reports
            .iter()
            .all(|report| report.diagnostics.provider == first.diagnostics.provider)
    });
    let provider = if same_provider {
        reports[0].diagnostics.provider.as_str()
    } else {
        "dtw.instance_inventory"
    };
    let mut counters = std::collections::BTreeMap::<String, u64>::new();
    let mut error_codes = Vec::new();
    for report in reports {
        for (name, count) in &report.diagnostics.counters {
            let key = if same_provider {
                name.clone()
            } else {
                format!("{}:{name}", report.diagnostics.provider)
            };
            *counters.entry(key).or_default() += count;
        }
        for code in &report.diagnostics.error_codes {
            if !error_codes.contains(code) {
                error_codes.push(*code);
            }
        }
    }
    let complete = errors.is_empty();
    let candidates: u32 = reports.iter().map(|report| report.candidate_count).sum();
    let excluded: u32 = reports.iter().map(|report| report.excluded_count).sum();
    let mut value = json!({"coverage":{
        "scope":"application_instances", "complete_within_scope":complete,
        "status":if reports.is_empty() {"unproven"} else if !complete {"partial"} else if window_count == 0 {"empty_within_scope"} else {"available"},
        "instance_count":reports.len() + errors.len(), "available_instances":reports.len(),
        "unavailable_instances":errors.len(),
        "candidate_count":complete.then_some(candidates),
        "supported_count":window_count, "excluded_count":complete.then_some(excluded),
        "excludes":["provider_excluded_windows","unavailable_instance_windows"]
    }, "diagnostics":{"provider":provider,"counters":counters,"error_codes":error_codes,"errors":errors}});
    let associations: Vec<_> = reports
        .iter()
        .filter_map(|report| report.scope.associated_count())
        .collect();
    if !associations.is_empty() {
        value["coverage"]["associated_count"] = json!(associations.iter().sum::<u32>());
        value["coverage"]["association_complete"] = json!(false);
        value["coverage"]["excludes"]
            .as_array_mut()
            .unwrap()
            .push(json!("unproven_associations"));
    }
    value
}

fn context_state(state: &State) -> &'static str {
    match state.terminal {
        Some(Error::Cancelled) => "cancelled",
        Some(_) => "closed",
        None => "open",
    }
}

/// Run the app-scoped transport. Unsupported platforms never start another backend.
pub fn run(args: &[String]) -> Result<(), WireError> {
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    {
        transport::run(args)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = args;
        Err(WireError {
            details: None,
            code: "unsupported_platform".into(),
            message: "This platform has no DTW native provider".into(),
        })
    }
}
