use super::*;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    mpsc,
};
use wire::Target;
#[path = "../backends/text_page.rs"]
mod text_page;

struct WorkerGate {
    entered: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
}
impl WorkerGate {
    fn wait(self) {
        self.entered.send(()).unwrap();
        // A failing test drops the sender and releases the mock worker too.
        let _ = self.release.recv();
    }
}
struct TestGate {
    entered: mpsc::Receiver<()>,
    release: mpsc::Sender<()>,
}
impl TestGate {
    fn pair() -> (WorkerGate, Self) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        (
            WorkerGate {
                entered: entered_tx,
                release: release_rx,
            },
            Self {
                entered: entered_rx,
                release: release_tx,
            },
        )
    }
    fn entered(&self) {
        self.entered
            .recv_timeout(Duration::from_secs(5))
            .expect("mock did not reach the operation barrier");
    }
    fn release(self) {
        let _ = self.release.send(());
    }
}

type ControlledSemanticPage = Result<(Vec<Element>, DiscoveryPage), Error>;

struct Model {
    semantic_elements: Option<Vec<Element>>,
    semantic_pages: std::collections::VecDeque<ControlledSemanticPage>,
    window_semantics: HashMap<u64, Vec<Element>>,
    filtered_observation: bool,
    menu_scope: bool,
    subtree_scope: bool,
    text_error: Option<Error>,
    read_gate: Option<WorkerGate>,
    action_gate: Option<WorkerGate>,
    outcome: ActionOutcome,
    panic_action: bool,
    poll_action: bool,
    shutdown_error: Option<Error>,
    finish_error: Option<Error>,
    finish_gate: Option<WorkerGate>,

    cleanup_error: Option<Error>,
    cleanup_after_capture: Option<Error>,
    windows_after_capture: Option<Result<WindowInventory, Error>>,
    capture_errors: std::collections::VecDeque<Error>,
    capture_rgba: [u8; 4],
    foreground_capture_masked: Option<bool>,
    layer_capture_masked: bool,
    capture_png: Option<Vec<u8>>,
    visual_samples: std::collections::VecDeque<Result<VisualSample, Error>>,
    pixel_clicks: Vec<PixelPoint>,
    capture_error_after_action: Option<Error>,
    capture_error_at: Option<(usize, Error)>,
    cleanup_after_action: Option<Error>,
    shutdown_gate: Option<(WorkerGate, Error)>,
    windows_error: Option<Error>,
    window_errors: std::collections::VecDeque<Error>,
    window_error_after_action: Option<Error>,
    application_input: bool,
    confirmed_editor: bool,
    single_window_selector_writes: bool,
    inventory: Option<WindowInventory>,
    instance_inventories: HashMap<(u32, u64), WindowInventory>,
    semantics_after_action: Option<Vec<Element>>,
}
struct Shared {
    model: Mutex<Model>,
    windows: AtomicUsize,
    observes: AtomicUsize,
    observe_queries: Mutex<Vec<ObserveQuery>>,
    observe_scopes: Mutex<Vec<ObserveScopeKind>>,
    captures: AtomicUsize,
    frame_checks: AtomicUsize,
    actions: AtomicUsize,
    anchored_scrolls: Mutex<Vec<(WindowTarget, ScrollRequest)>>,
    input_targets: Mutex<Vec<WindowTarget>>,
    press_targets: Mutex<Vec<WindowTarget>>,
    pressed_elements: Mutex<Vec<ElementId>>,
    set_values: Mutex<Vec<(ElementId, String)>>,
    shutdowns: AtomicUsize,
    finishes: AtomicUsize,
}
#[derive(Clone)]
struct MockBackend(Arc<Shared>);
impl MockBackend {
    fn new() -> Self {
        Self(Arc::new(Shared {
            model: Mutex::new(Model {
                semantic_elements: None,
                semantic_pages: std::collections::VecDeque::new(),
                window_semantics: HashMap::new(),
                filtered_observation: false,
                menu_scope: false,
                subtree_scope: false,
                text_error: None,
                read_gate: None,
                action_gate: None,
                outcome: ActionOutcome {
                    delivery: None,
                    dispatch: DispatchState::Dispatched,
                    evidence: EffectEvidence::Unverified,
                    error: None,
                },
                panic_action: false,
                poll_action: false,
                shutdown_error: None,
                finish_error: None,
                finish_gate: None,
                cleanup_error: None,
                cleanup_after_capture: None,
                windows_after_capture: None,
                capture_errors: std::collections::VecDeque::new(),
                capture_rgba: [255; 4],
                foreground_capture_masked: None,
                layer_capture_masked: false,
                capture_png: None,
                visual_samples: Default::default(),
                pixel_clicks: vec![],
                capture_error_after_action: None,
                capture_error_at: None,
                cleanup_after_action: None,
                shutdown_gate: None,
                windows_error: None,
                window_errors: std::collections::VecDeque::new(),
                window_error_after_action: None,
                application_input: false,
                confirmed_editor: false,
                single_window_selector_writes: false,
                inventory: None,
                instance_inventories: HashMap::new(),
                semantics_after_action: None,
            }),
            windows: AtomicUsize::new(0),
            observes: AtomicUsize::new(0),
            observe_queries: Mutex::new(Vec::new()),
            observe_scopes: Mutex::new(Vec::new()),
            captures: AtomicUsize::new(0),
            frame_checks: AtomicUsize::new(0),
            actions: AtomicUsize::new(0),
            anchored_scrolls: Mutex::new(Vec::new()),
            input_targets: Mutex::new(Vec::new()),
            press_targets: Mutex::new(Vec::new()),
            pressed_elements: Mutex::new(Vec::new()),
            set_values: Mutex::new(Vec::new()),
            shutdowns: AtomicUsize::new(0),
            finishes: AtomicUsize::new(0),
        }))
    }
    fn finish_gate(&self) -> TestGate {
        let (worker, test) = TestGate::pair();
        self.0.model.lock().unwrap().finish_gate = Some(worker);
        test
    }
    fn read_gate(&self) -> TestGate {
        let (worker, test) = TestGate::pair();
        self.0.model.lock().unwrap().read_gate = Some(worker);
        test
    }
    fn action_gate(&self) -> TestGate {
        let (worker, test) = TestGate::pair();
        self.0.model.lock().unwrap().action_gate = Some(worker);
        test
    }
    fn act(&self, call: &CallContext<'_>) -> ActionOutcome {
        self.0.actions.fetch_add(1, Ordering::SeqCst);
        let (gate, outcome, panic, poll) = {
            let mut model = self.0.model.lock().unwrap();
            (
                model.action_gate.take(),
                model.outcome.clone(),
                model.panic_action,
                model.poll_action,
            )
        };
        if let Some(gate) = gate {
            if poll {
                gate.entered.send(()).unwrap();
                loop {
                    let left = match call.remaining() {
                        Ok(left) => left,
                        Err(error) => return ActionOutcome::unknown(error),
                    };
                    match gate
                        .release
                        .recv_timeout(left.min(Duration::from_millis(10)))
                    {
                        Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                }
            } else {
                gate.wait();
            }
        }
        assert!(!panic, "controlled provider panic");
        let mut model = self.0.model.lock().unwrap();
        if let Some(elements) = model.semantics_after_action.take() {
            model.semantic_elements = Some(elements);
        }
        if let Some(error) = model.capture_error_after_action.take() {
            model.capture_errors.push_back(error);
        }
        if let Some(error) = model.window_error_after_action.take() {
            model.window_errors.push_back(error);
        }
        if let Some(error) = model.cleanup_after_action.take() {
            model.cleanup_error.get_or_insert(error);
        }
        outcome
    }
    fn read(&self, target: &WindowTarget, pixels: bool) -> BackendObservation<()> {
        let gate = self.0.model.lock().unwrap().read_gate.take();
        if let Some(gate) = gate {
            gate.wait();
        }
        BackendObservation {
            discovery: None,
            target: target.clone(),
            binding: (),
            elements: if pixels {
                vec![]
            } else {
                {
                    let model = self.0.model.lock().unwrap();
                    model
                        .window_semantics
                        .get(&target.native_id)
                        .cloned()
                        .or_else(|| model.semantic_elements.clone())
                }
                .unwrap_or_else(|| {
                    vec![Element {
                        id: ElementId(9007199254740993),
                        rebind_identity: Some("retained:9007199254740993".into()),
                        identity: Some("mock:9007199254740993".into()),
                        label: "Increment".into(),
                        focused: false,
                        can_press: true,
                        role: "button".into(),
                        name: Some("Increment".into()),
                        name_incomplete: false,
                        value: None,
                        value_truncated: false,
                        enabled: Some(true),
                        actions: vec!["press".into()],
                    }]
                })
            },
            // Opaque controlled bytes exercise retention/encoding, not PNG or GUI acceptance.
            image: pixels.then(|| {
                let model = self.0.model.lock().unwrap();
                ImageFrame {
                    masked: model.layer_capture_masked,
                    foreground: None,
                    width: 20,
                    height: 10,
                    png: model.capture_png.clone().unwrap_or_else(|| vec![7; 4096]),
                }
            }),
        }
    }
}
impl Backend for MockBackend {
    type Binding = ();
    fn stamp(&self) -> ProviderStamp {
        ProviderStamp {
            id: "controlled".into(),
            generation: 1,
        }
    }
    fn supports(&self, _: Capability) -> bool {
        true
    }
    fn cleanup_error(&self) -> Option<Error> {
        self.0.model.lock().unwrap().cleanup_error.clone()
    }
    fn finish_execution(&self) -> Result<(), Error> {
        self.0.finishes.fetch_add(1, Ordering::SeqCst);
        let gate = self.0.model.lock().unwrap().finish_gate.take();
        if let Some(gate) = gate {
            gate.wait();
        }
        let model = self.0.model.lock().unwrap();
        match model.finish_error.clone() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
    fn shutdown(&self) -> Result<(), Error> {
        self.0.shutdowns.fetch_add(1, Ordering::SeqCst);
        let gate = self.0.model.lock().unwrap().shutdown_gate.take();
        if let Some((gate, error)) = gate {
            gate.wait();
            return Err(error);
        }
        self.0
            .model
            .lock()
            .unwrap()
            .shutdown_error
            .clone()
            .map_or(Ok(()), Err)
    }
    fn single_window_selector_writes(&self) -> bool {
        self.0.model.lock().unwrap().single_window_selector_writes
    }
    fn has_confirmed_editor(&self) -> bool {
        self.0.model.lock().unwrap().confirmed_editor
    }
    fn keypress_application(
        &self,
        _: &AppInstance,
        _: &[String],
        call: &CallContext<'_>,
    ) -> ActionOutcome {
        if !self.0.model.lock().unwrap().application_input {
            return ActionOutcome::rejected(Error::UnsupportedCapability);
        }
        self.act(call)
    }
    fn windows(&self, app: &AppInstance, _: &CallContext<'_>) -> Result<WindowInventory, Error> {
        self.0.windows.fetch_add(1, Ordering::SeqCst);
        if let Some(error) = self.0.model.lock().unwrap().window_errors.pop_front() {
            return Err(error);
        }
        if let Some(error) = self.0.model.lock().unwrap().windows_error.clone() {
            return Err(error);
        }
        if let Some(inventory) = self
            .0
            .model
            .lock()
            .unwrap()
            .instance_inventories
            .get(&(app.pid, app.generation))
            .cloned()
        {
            return Ok(inventory);
        }
        if let Some(inventory) = self.0.model.lock().unwrap().inventory.clone() {
            return Ok(inventory);
        }
        Ok(test_inventory(
            [101, 202]
                .into_iter()
                .map(|native_id| WindowInfo {
                    scene: None,
                    target: WindowTarget {
                        app: app.clone(),
                        native_id,
                        generation: 3,
                    },
                    title: format!("Window {native_id}"),
                    visible: true,
                })
                .collect(),
        ))
    }
    fn observe(
        &self,
        target: &WindowTarget,
        _: &CallContext<'_>,
    ) -> Result<BackendObservation<()>, Error> {
        self.0.observes.fetch_add(1, Ordering::SeqCst);
        Ok(self.read(target, false))
    }
    fn supports_observe_scope(&self, scope: ObserveScopeKind) -> bool {
        scope == ObserveScopeKind::Window
            || (scope == ObserveScopeKind::Menu && self.0.model.lock().unwrap().menu_scope)
            || (scope == ObserveScopeKind::Subtree && self.0.model.lock().unwrap().subtree_scope)
    }
    fn observe_scoped(
        &self,
        target: &WindowTarget,
        query: &ObserveQuery,
        scope: ObserveScope,
        binding: Option<&()>,
        call: &CallContext<'_>,
    ) -> Result<BackendObservation<()>, Error> {
        if scope == ObserveScope::Window {
            return self.observe_page(target, query, call);
        }
        let supported = match scope.kind() {
            ObserveScopeKind::Menu => self.0.model.lock().unwrap().menu_scope,
            ObserveScopeKind::Subtree => self.0.model.lock().unwrap().subtree_scope,
            _ => false,
        };
        if !supported {
            return Err(Error::UnsupportedCapability);
        }
        assert_eq!(binding.is_some(), scope.kind() == ObserveScopeKind::Subtree);
        self.0.observe_scopes.lock().unwrap().push(scope.kind());
        self.observe_page(target, query, call)
    }
    fn observe_page(
        &self,
        target: &WindowTarget,
        query: &ObserveQuery,
        call: &CallContext<'_>,
    ) -> Result<BackendObservation<()>, Error> {
        if !self.0.model.lock().unwrap().filtered_observation
            && (query.role.is_some() || query.text.is_some())
        {
            return Err(Error::UnsupportedCapability);
        }
        self.0.observe_queries.lock().unwrap().push(query.clone());
        let controlled = self.0.model.lock().unwrap().semantic_pages.pop_front();
        if let Some(page) = controlled {
            call.remaining()?;
            self.0.observes.fetch_add(1, Ordering::SeqCst);
            let (elements, discovery) = page?;
            return Ok(BackendObservation {
                target: target.clone(),
                elements,
                image: None,
                binding: (),
                discovery: Some(discovery),
            });
        }
        let mut observed = self.observe(target, call)?;
        observed.elements.retain(|element| {
            query.role.as_ref().is_none_or(|role| element.role == *role)
                && query
                    .text
                    .as_ref()
                    .is_none_or(|text| element.label.to_lowercase().contains(&text.to_lowercase()))
        });
        // This controlled provider has no pagination: never claim completeness
        // when its full filtered result cannot fit the requested page.
        if observed.elements.len() > query.limit as usize {
            return Err(Error::UnsupportedCapability);
        }
        observed.discovery = Some(DiscoveryPage {
            has_more: false,
            complete: true,
            reason: None,
            visited: observed.elements.len() as u32,
        });
        Ok(observed)
    }
    fn continue_observation(
        &self,
        target: &WindowTarget,
        _: &(),
        call: &CallContext<'_>,
    ) -> Result<BackendObservationPage, Error> {
        call.remaining()?;
        self.0.observes.fetch_add(1, Ordering::SeqCst);
        let (elements, discovery) = self
            .0
            .model
            .lock()
            .unwrap()
            .semantic_pages
            .pop_front()
            .ok_or(Error::UnsupportedCapability)??;
        Ok(BackendObservationPage {
            target: target.clone(),
            elements,
            discovery,
        })
    }
    fn read_text(
        &self,
        target: &WindowTarget,
        _: &(),
        request: TextRequest,
        call: &CallContext<'_>,
    ) -> Result<BackendTextPage, Error> {
        call.remaining()?;
        let mut model = self.0.model.lock().unwrap();
        if let Some(error) = model.text_error.take() {
            return Err(error);
        }
        let text = model
            .window_semantics
            .get(&target.native_id)
            .or(model.semantic_elements.as_ref())
            .and_then(|elements| {
                elements
                    .iter()
                    .find(|element| element.id == request.element)
            })
            .and_then(|element| element.value.as_deref())
            .ok_or(Error::UnsupportedCapability)?;
        Ok(BackendTextPage {
            target: target.clone(),
            page: text_page::page(text, request.offset, request.limit)?,
        })
    }
    fn visual_sample(
        &self,
        _: &WindowTarget,
        _: Option<&()>,
        _: Option<&()>,
        _: &[ElementId],
        call: &CallContext<'_>,
    ) -> Result<VisualSample, Error> {
        call.remaining()?;
        self.0
            .model
            .lock()
            .unwrap()
            .visual_samples
            .pop_front()
            .unwrap_or(Err(Error::UnsupportedCapability))
    }
    fn uses_foreground_capture(&self) -> bool {
        self.0
            .model
            .lock()
            .unwrap()
            .foreground_capture_masked
            .is_some()
    }
    fn capture_for_frame(
        &self,
        target: &WindowTarget,
        call: &CallContext<'_>,
    ) -> Result<BackendObservation<()>, Error> {
        self.0.frame_checks.fetch_add(1, Ordering::SeqCst);
        self.capture(target, call)
    }
    fn capture(
        &self,
        target: &WindowTarget,
        _: &CallContext<'_>,
    ) -> Result<BackendObservation<()>, Error> {
        let count = self.0.captures.fetch_add(1, Ordering::SeqCst) + 1;
        let failure = {
            let mut model = self.0.model.lock().unwrap();
            if model
                .capture_error_at
                .as_ref()
                .is_some_and(|(at, _)| *at == count)
            {
                model.capture_error_at.take().map(|(_, error)| error)
            } else {
                model.capture_errors.pop_front()
            }
        };
        if let Some(error) = failure {
            return Err(error);
        }
        let observation = self.read(target, true);
        let mut model = self.0.model.lock().unwrap();
        if let Some(next) = model.windows_after_capture.take() {
            match next {
                Ok(inventory) => model.inventory = Some(inventory),
                Err(error) => model.window_errors.push_back(error),
            }
        }
        if let Some(error) = model.cleanup_after_capture.take() {
            model.cleanup_error.get_or_insert(error);
        }
        Ok(observation)
    }
    fn press(
        &self,
        target: &WindowTarget,
        _: &(),
        element: ElementId,
        call: &CallContext<'_>,
    ) -> ActionOutcome {
        self.0.press_targets.lock().unwrap().push(target.clone());
        self.0.pressed_elements.lock().unwrap().push(element);
        let outcome = self.act(call);
        self.0.model.lock().unwrap().confirmed_editor = matches!(&outcome.evidence, EffectEvidence::Confirmed(code) if code == "element_focused");
        outcome
    }
    fn input(
        &self,
        target: &WindowTarget,
        _: &WindowInput,
        call: &CallContext<'_>,
    ) -> ActionOutcome {
        self.0.input_targets.lock().unwrap().push(target.clone());
        self.act(call)
    }
    fn supports_scroll_anchor(&self, _: ObservationKind) -> bool {
        true
    }
    fn scroll_at(
        &self,
        target: &WindowTarget,
        _: &(),
        scroll: ScrollRequest,
        call: &CallContext<'_>,
    ) -> ActionOutcome {
        self.0
            .anchored_scrolls
            .lock()
            .unwrap()
            .push((target.clone(), scroll));
        self.act(call)
    }
    fn set_value(
        &self,
        _: &WindowTarget,
        _: &(),
        element: ElementId,
        value: &str,
        call: &CallContext<'_>,
    ) -> ActionOutcome {
        self.0
            .set_values
            .lock()
            .unwrap()
            .push((element, value.into()));
        self.act(call)
    }
    fn click_with_options(
        &self,
        _: &WindowTarget,
        _: &(),
        point: PixelPoint,
        _: ClickOptions,
        call: &CallContext<'_>,
    ) -> ActionOutcome {
        self.0.model.lock().unwrap().pixel_clicks.push(point);
        self.act(call)
    }
    fn click(
        &self,
        _: &WindowTarget,
        _: &(),
        point: PixelPoint,
        call: &CallContext<'_>,
    ) -> ActionOutcome {
        self.0.model.lock().unwrap().pixel_clicks.push(point);
        self.act(call)
    }
}
fn application() -> AppInstance {
    AppInstance {
        identity: AppIdentity("org.example.Controlled".into()),
        pid: 42,
        generation: u64::MAX,
    }
}
fn coordinator() -> (Arc<Coordinator<MockBackend>>, MockBackend) {
    let backend = MockBackend::new();
    (
        Coordinator::new(backend.clone(), application(), "Controlled".into()),
        backend,
    )
}
fn submit<B: Backend + 'static>(
    owner: &Arc<Coordinator<B>>,
    id: &str,
    window: Option<&str>,
    command: Command,
) -> Submit {
    Submit {
        request_id: id.into(),
        target: Target {
            app_ref: owner.handle(Request::Describe).data["app"]["app_ref"]
                .as_str()
                .unwrap()
                .into(),
            window_ref: window.map(str::to_owned),
        },
        command,
    }
}
fn start<B: Backend + 'static>(owner: &Arc<Coordinator<B>>, submitted: Submit) -> Reply {
    owner.handle(Request::Submit(submitted))
}
fn result<B: Backend + 'static>(owner: &Arc<Coordinator<B>>, id: &str) -> Reply {
    owner.handle(Request::Result {
        request_id: id.into(),
    })
}
fn finish<B: Backend + 'static>(owner: &Arc<Coordinator<B>>, id: &str) -> Reply {
    assert!(
        owner.wait_idle(Duration::from_secs(5)),
        "accepted job did not settle"
    );
    let reply = result(owner, id);
    assert_eq!(reply.data["status"], "completed", "{}", reply.data);
    reply
}
fn run<B: Backend + 'static>(
    owner: &Arc<Coordinator<B>>,
    id: &str,
    window: Option<&str>,
    command: Command,
) -> Reply {
    let accepted = start(owner, submit(owner, id, window, command));
    assert_eq!(accepted.data["status"], "running", "{}", accepted.data);
    finish(owner, id)
}
fn windows<B: Backend + 'static>(owner: &Arc<Coordinator<B>>, id: &str) -> Vec<String> {
    run(owner, id, None, Command::Windows).data["value"]["windows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["window_ref"].as_str().unwrap().into())
        .collect()
}
fn observe<B: Backend + 'static>(
    owner: &Arc<Coordinator<B>>,
    id: &str,
    window: &str,
) -> (String, String) {
    let reply = run(owner, id, Some(window), Command::Observe);
    (
        reply.data["value"]["observation_ref"]
            .as_str()
            .unwrap()
            .into(),
        reply.data["value"]["elements"][0]["element_ref"]
            .as_str()
            .unwrap()
            .into(),
    )
}
fn press(observation: &str, element: &str) -> Command {
    Command::Press {
        observation_ref: observation.into(),
        element_ref: element.into(),
    }
}
fn assert_code(reply: &Reply, code: &str) {
    assert!(reply.is_error, "{}", reply.data);
    assert_eq!(reply.data["error"]["code"], code, "{}", reply.data);
}

pub(super) fn assert_reference(value: &str, prefix: &str) {
    let tail = value.strip_prefix(&format!("{prefix}_")).unwrap();
    let (namespace, counter) = tail.rsplit_once('_').unwrap();
    assert_eq!(namespace.len(), 11);
    assert!(namespace
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte)));
    assert!(!counter.starts_with('0'));
    assert!(u64::from_str_radix(counter, 36).unwrap() > 0);
    assert!(value.len() <= prefix.len() + 26);
}

#[test]
fn describe_reports_the_bound_app_and_backend_support() {
    let (owner, _) = coordinator();
    let description = owner.handle(Request::Describe).data;
    assert_eq!(description["app"]["name"], "Controlled");
    assert!(description["app"].get("pid").is_none());
    assert!(description.get("grant").is_none());
    assert_eq!(
        description["supported_capabilities"],
        json!([
            "launch",
            "quit",
            "closeWindow",
            "windows",
            "observe",
            "press",
            "capture",
            "click",
            "move",
            "drag",
            "typeText",
            "keypress",
            "scroll",
            "focus",
            "setValue",
            "readText",
            "invokeMenu",
            "showMenu",
            "selectOption"
        ])
    );
}

#[test]
fn running_and_completed_ids_deduplicate_while_busy_rejections_are_reusable() {
    let (owner, backend) = coordinator();
    let window = windows(&owner, "windows").remove(0);
    let gate = backend.read_gate();
    let original = submit(&owner, "read", Some(&window), Command::Observe);
    assert_eq!(start(&owner, original.clone()).data["status"], "running");
    gate.entered();
    assert_eq!(start(&owner, original.clone()).data["status"], "running");
    assert_code(
        &start(
            &owner,
            submit(&owner, "read", Some(&window), Command::Capture),
        ),
        "request_conflict",
    );
    let later = submit(&owner, "later", Some(&window), Command::Observe);
    assert_code(&start(&owner, later.clone()), "busy");
    assert_code(&result(&owner, "later"), "unknown_request");
    assert_eq!(backend.0.observes.load(Ordering::SeqCst), 1);
    gate.release();
    let completed = finish(&owner, "read");
    assert_eq!(start(&owner, original).data, completed.data);
    assert_eq!(start(&owner, later).data["status"], "running");
    assert!(!finish(&owner, "later").is_error);
    assert_eq!(backend.0.observes.load(Ordering::SeqCst), 2);
}

#[test]
fn public_references_do_not_cross_contexts_or_accept_native_ids() {
    let (first, _) = coordinator();
    let (second, backend) = coordinator();
    let first_window = windows(&first, "windows").remove(0);
    let (foreign_observation, foreign_element) = observe(&first, "observe", &first_window);
    // Populate both contexts before testing old keys: per-context counters that
    // reset to one would otherwise appear safe against an empty lookup map.
    let window = windows(&second, "windows").remove(0);
    let (own_observation, own_element) = observe(&second, "observe", &window);
    for (value, prefix) in [
        (&first.app_ref, "app"),
        (&second.app_ref, "app"),
        (&first_window, "win"),
        (&window, "win"),
        (&foreign_observation, "obs"),
        (&own_observation, "obs"),
        (&foreign_element, "el"),
        (&own_element, "el"),
    ] {
        assert_reference(value, prefix);
    }
    assert_ne!(first.app_ref, second.app_ref);
    assert_ne!(first_window, window);
    assert_ne!(foreign_observation, own_observation);
    assert_ne!(foreign_element, own_element);
    let foreign_app = submit(&first, "cross-app", None, Command::Windows);
    assert_code(&start(&second, foreign_app), "wrong_app");
    assert_code(&result(&second, "cross-app"), "unknown_request");
    assert_code(
        &run(
            &second,
            "cross-window",
            Some(&first_window),
            Command::Observe,
        ),
        "target_changed",
    );
    assert_code(
        &run(&second, "native-window", Some("101"), Command::Observe),
        "target_changed",
    );
    assert_code(
        &run(
            &second,
            "cross-observation",
            Some(&window),
            press(&foreign_observation, &foreign_element),
        ),
        "invalid_observation",
    );
    assert_code(
        &run(
            &second,
            "native-element",
            Some(&window),
            press(&own_observation, "9007199254740993"),
        ),
        "invalid_observation",
    );
    assert!(
        !run(
            &second,
            "valid",
            Some(&window),
            press(&own_observation, &own_element)
        )
        .is_error
    );
    assert_eq!(backend.0.actions.load(Ordering::SeqCst), 1);
}

#[test]
fn retired_window_references_are_not_reused_when_the_same_native_target_returns() {
    let (owner, backend) = coordinator();
    let original = windows(&owner, "original").remove(0);
    let target = owner.state.lock().unwrap().windows[&original].clone();
    let (old_observation, old_element) = observe(&owner, "observe-old", &original);
    backend.0.model.lock().unwrap().inventory = Some(test_inventory(vec![]));
    assert!(windows(&owner, "disappeared").is_empty());
    backend.0.model.lock().unwrap().inventory = Some(test_inventory(vec![WindowInfo {
        scene: None,
        target,
        title: "Returned target".into(),
        visible: true,
    }]));
    let returned = windows(&owner, "returned").remove(0);
    assert_reference(&returned, "win");
    assert_ne!(returned, original);
    assert_code(
        &run(&owner, "old-window", Some(&original), Command::Observe),
        "target_changed",
    );
    let (observation, element) = observe(&owner, "observe-returned", &returned);
    assert_ne!(observation, old_observation);
    assert_ne!(element, old_element);
    assert_code(
        &run(
            &owner,
            "old-observation",
            Some(&returned),
            press(&old_observation, &old_element),
        ),
        "invalid_observation",
    );
    assert!(
        !run(
            &owner,
            "current",
            Some(&returned),
            press(&observation, &element)
        )
        .is_error
    );
    assert_eq!(backend.0.actions.load(Ordering::SeqCst), 1);
}

#[test]
fn wrong_window_rejection_preserves_binding_and_success_consumes_it_once() {
    let (owner, backend) = coordinator();
    let targets = windows(&owner, "windows");
    let (observation, element) = observe(&owner, "observe", &targets[0]);
    let rejected = run(
        &owner,
        "wrong-window",
        Some(&targets[1]),
        press(&observation, &element),
    );
    assert_code(&rejected, "target_changed");
    assert_eq!(
        rejected.data["receipt"]["outcome"]["dispatch"],
        "not_dispatched"
    );
    assert!(rejected.data["receipt"]["provider_outcome"].is_null());
    let original = submit(
        &owner,
        "press",
        Some(&targets[0]),
        press(&observation, &element),
    );
    start(&owner, original.clone());
    let completed = finish(&owner, "press");
    assert_eq!(
        completed.data["receipt"]["outcome"]["dispatch"],
        "dispatched"
    );
    assert_eq!(
        completed.data["receipt"]["outcome"]["evidence"]["kind"],
        "unverified"
    );
    assert_code(
        &run(
            &owner,
            "replay",
            Some(&targets[0]),
            press(&observation, &element),
        ),
        "stale_observation",
    );
    owner.close();
    assert_eq!(start(&owner, original.clone()).data, completed.data);
    let mut conflict = original;
    conflict.command = Command::Observe;
    assert_code(&start(&owner, conflict), "request_conflict");
    assert_eq!(backend.0.actions.load(Ordering::SeqCst), 1);
}

#[test]
fn replacement_retires_only_its_query_and_inventory_preserves_unchanged_targets() {
    let (owner, backend) = coordinator();
    let first_window = windows(&owner, "windows-1").remove(0);
    let (old_observation, old_element) = observe(&owner, "old", &first_window);
    let (current_observation, current_element) = observe(&owner, "current", &first_window);
    assert_code(
        &run(
            &owner,
            "old-ref",
            Some(&first_window),
            press(&old_observation, &old_element),
        ),
        "invalid_observation",
    );
    let refreshed = windows(&owner, "windows-2").remove(0);
    assert_eq!(first_window, refreshed);
    assert!(
        !run(
            &owner,
            "retained-ref",
            Some(&refreshed),
            press(&current_observation, &current_element)
        )
        .is_error
    );
    assert_eq!(backend.0.actions.load(Ordering::SeqCst), 1);
}

#[test]
fn semantic_and_pixel_bindings_keep_their_kind_and_rejected_points_do_not_consume() {
    let (owner, backend) = coordinator();
    let window = windows(&owner, "windows").remove(0);
    let (semantic, element) = observe(&owner, "semantic", &window);
    assert_code(
        &run(
            &owner,
            "wrong-kind",
            Some(&window),
            Command::Click {
                observation_ref: semantic.clone(),
                x: 1.0,
                y: 1.0,
            },
        ),
        "invalid_observation",
    );
    assert!(!run(&owner, "press", Some(&window), press(&semantic, &element)).is_error);
    let captured = run(&owner, "capture", Some(&window), Command::Capture);
    let pixels = captured.data["value"]["observation_ref"].as_str().unwrap();
    assert_eq!(
        captured.data["value"]["image"]["coordinate_space"],
        "image_pixels"
    );
    assert_eq!(captured.mcp()["content"][1]["type"], "image");
    assert_code(
        &run(
            &owner,
            "invalid-point",
            Some(&window),
            Command::Click {
                observation_ref: pixels.into(),
                x: -1.0,
                y: 1.0,
            },
        ),
        "invalid_point",
    );
    assert!(
        !run(
            &owner,
            "click",
            Some(&window),
            Command::Click {
                observation_ref: pixels.into(),
                x: 19.0,
                y: 9.0,
            }
        )
        .is_error
    );
    assert_eq!(backend.0.actions.load(Ordering::SeqCst), 2);
}

#[test]
fn late_cancel_of_completed_or_unknown_id_cannot_stop_the_current_job() {
    let (owner, backend) = coordinator();
    let window = windows(&owner, "completed").remove(0);
    let gate = backend.read_gate();
    start(
        &owner,
        submit(&owner, "active", Some(&window), Command::Observe),
    );
    gate.entered();
    for id in ["completed", "never-accepted"] {
        let cancelled = owner.handle(Request::Cancel {
            request_id: id.into(),
        });
        assert_eq!(cancelled.data["cancel_requested"], false);
        assert_eq!(cancelled.data["context_state"], "open");
    }
    assert_eq!(backend.0.shutdowns.load(Ordering::SeqCst), 0);
    assert_eq!(result(&owner, "active").data["status"], "running");
    gate.release();
    assert!(!finish(&owner, "active").is_error);
}

#[test]
fn cancelling_an_entered_action_retains_original_evidence_and_never_replays() {
    let (owner, backend) = coordinator();
    let window = windows(&owner, "windows").remove(0);
    let (observation, element) = observe(&owner, "observe", &window);
    let provider = ActionOutcome {
        delivery: None,
        dispatch: DispatchState::Dispatched,
        evidence: EffectEvidence::Mismatch {
            expected: "counter=1".into(),
            observed: "counter=2".into(),
        },
        error: Some(Error::BackendFailed("late provider diagnostic".into())),
    };
    backend.0.model.lock().unwrap().outcome = provider.clone();
    let gate = backend.action_gate();
    let original = submit(
        &owner,
        "action",
        Some(&window),
        press(&observation, &element),
    );
    start(&owner, original.clone());
    gate.entered();
    let cancelled = owner.handle(Request::Cancel {
        request_id: "action".into(),
    });
    assert_eq!(cancelled.data["cancel_requested"], true);
    assert_eq!(cancelled.data["context_state"], "cancelled");
    assert_eq!(result(&owner, "action").data["status"], "running");
    assert_code(
        &start(&owner, submit(&owner, "new", None, Command::Windows)),
        "cancelled",
    );
    gate.release();
    let completed = finish(&owner, "action");
    let expected = ActionReceipt {
        outcome: ActionOutcome::unknown(Error::Cancelled),
        provider_outcome: Some(provider),
        interruption: Some(Error::Cancelled),
    };
    assert_eq!(completed.data["receipt"], wire::receipt(&expected));
    assert_eq!(start(&owner, original).data, completed.data);
    assert_eq!(backend.0.actions.load(Ordering::SeqCst), 1);
}

#[test]
fn cancellation_does_not_replace_a_known_not_dispatched_provider_result() {
    let (owner, backend) = coordinator();
    let window = windows(&owner, "windows").remove(0);
    let (observation, element) = observe(&owner, "observe", &window);
    let provider = ActionOutcome::rejected(Error::BackendFailed(
        "native refused before dispatch".into(),
    ));
    backend.0.model.lock().unwrap().outcome = provider.clone();
    let gate = backend.action_gate();
    start(
        &owner,
        submit(
            &owner,
            "action",
            Some(&window),
            press(&observation, &element),
        ),
    );
    gate.entered();
    owner.handle(Request::Cancel {
        request_id: "action".into(),
    });
    gate.release();
    let expected = ActionReceipt {
        outcome: provider.clone(),
        provider_outcome: Some(provider),
        interruption: Some(Error::Cancelled),
    };
    assert_eq!(
        finish(&owner, "action").data["receipt"],
        wire::receipt(&expected)
    );
}

#[test]
fn close_then_cancel_keeps_the_closed_state_and_reports_shutdown_failures() {
    let (owner, backend) = coordinator();
    let window = windows(&owner, "windows").remove(0);
    let (observation, element) = observe(&owner, "observe", &window);
    backend.0.model.lock().unwrap().shutdown_error =
        Some(Error::BackendFailed("reap failed".into()));
    let gate = backend.action_gate();
    start(
        &owner,
        submit(
            &owner,
            "action",
            Some(&window),
            press(&observation, &element),
        ),
    );
    gate.entered();
    let closed = owner.close();
    assert!(closed.is_error);
    assert_eq!(closed.data["context_state"], "closed");
    assert_eq!(closed.data["shutdown_error"]["message"], "reap failed");
    let cancelled = owner.handle(Request::Cancel {
        request_id: "action".into(),
    });
    assert_eq!(cancelled.data["cancel_requested"], false);
    assert_eq!(cancelled.data["context_state"], "closed");
    assert_eq!(backend.0.shutdowns.load(Ordering::SeqCst), 1);
    gate.release();
    assert_eq!(
        finish(&owner, "action").data["receipt"]["interruption"]["code"],
        "closed"
    );
    assert_code(
        &start(&owner, submit(&owner, "late", None, Command::Windows)),
        "closed",
    );
}

#[test]
fn completed_job_history_slides_while_retained_ids_still_deduplicate() {
    let (mut owner, backend) = coordinator();
    let config = Arc::get_mut(&mut owner).unwrap();
    config.retention.records = 4;
    config.retention.payload_bytes = 1024;
    let window = windows(&owner, "windows").remove(0);
    let (observation, element) = observe(&owner, "observe", &window);
    let action = submit(
        &owner,
        "action",
        Some(&window),
        press(&observation, &element),
    );
    start(&owner, action.clone());
    let completed = finish(&owner, "action");
    let capture = submit(&owner, "capture", Some(&window), Command::Capture);
    start(&owner, capture.clone());
    let expired = finish(&owner, "capture");
    assert!(expired.data["value"].is_null());
    assert_eq!(expired.data["payload_expired"], true);
    assert!(expired.image.is_none());
    assert_eq!(result(&owner, "windows").data["payload_expired"], true);
    assert_eq!(result(&owner, "observe").data["payload_expired"], true);
    assert_eq!(result(&owner, "action").data, completed.data);
    start(&owner, submit(&owner, "fifth", None, Command::Windows));
    assert!(!finish(&owner, "fifth").is_error);
    assert_code(&result(&owner, "windows"), "unknown_request");
    assert_eq!(owner.state.lock().unwrap().jobs.len(), 4);
    assert_eq!(start(&owner, capture).data, expired.data);
    assert_eq!(start(&owner, action).data, completed.data);
    assert_eq!(backend.0.actions.load(Ordering::SeqCst), 1);
    assert_eq!(backend.0.captures.load(Ordering::SeqCst), 1);
}

#[test]
fn provider_panic_finishes_the_job_as_unknown_and_seals_the_context() {
    let (owner, backend) = coordinator();
    let window = windows(&owner, "windows").remove(0);
    let (observation, element) = observe(&owner, "observe", &window);
    backend.0.model.lock().unwrap().panic_action = true;
    let reply = run(
        &owner,
        "panic",
        Some(&window),
        press(&observation, &element),
    );
    assert_eq!(reply.data["receipt"]["outcome"]["dispatch"], "unknown");
    assert_eq!(reply.data["receipt"]["interruption"]["code"], "closed");
    assert!(reply.data["receipt"]["provider_outcome"].is_null());
    assert_eq!(
        owner.handle(Request::Describe).data["context"]["state"],
        "closed"
    );
    assert_code(
        &start(&owner, submit(&owner, "late", None, Command::Windows)),
        "closed",
    );
    assert_eq!(backend.0.actions.load(Ordering::SeqCst), 1);
}

#[test]
fn close_after_cancel_keeps_the_original_cancellation_cause_in_late_receipts() {
    let (owner, backend) = coordinator();
    let window = windows(&owner, "windows").remove(0);
    let (observation, element) = observe(&owner, "observe", &window);
    let provider = ActionOutcome {
        delivery: None,
        dispatch: DispatchState::Dispatched,
        evidence: EffectEvidence::Confirmed("controlled postcondition".into()),
        error: None,
    };
    backend.0.model.lock().unwrap().outcome = provider.clone();
    let gate = backend.action_gate();
    start(
        &owner,
        submit(
            &owner,
            "action",
            Some(&window),
            press(&observation, &element),
        ),
    );
    gate.entered();
    let cancelled = owner.handle(Request::Cancel {
        request_id: "action".into(),
    });
    assert_eq!(cancelled.data["cancel_requested"], true);
    assert_eq!(cancelled.data["context_state"], "cancelled");
    let closed = owner.close();
    assert!(!closed.is_error);
    assert_eq!(closed.data["context_state"], "cancelled");
    assert_eq!(result(&owner, "action").data["status"], "running");
    gate.release();
    let expected = ActionReceipt {
        outcome: ActionOutcome::unknown(Error::Cancelled),
        provider_outcome: Some(provider),
        interruption: Some(Error::Cancelled),
    };
    assert_eq!(
        finish(&owner, "action").data["receipt"],
        wire::receipt(&expected)
    );
    assert_eq!(backend.0.actions.load(Ordering::SeqCst), 1);
    assert_code(
        &start(&owner, submit(&owner, "late", None, Command::Windows)),
        "cancelled",
    );
}

#[path = "script_tests.rs"]
mod script_tests;

#[path = "inventory_tests.rs"]
mod inventory_tests;

#[path = "standard_tests.rs"]
mod standard_tests;

#[path = "discovery_tests.rs"]
mod discovery_tests;

#[path = "selection_tests.rs"]
mod selection_tests;

#[path = "capture_tests.rs"]
mod capture_tests;

#[path = "multi_instance_tests.rs"]
mod multi_instance;
