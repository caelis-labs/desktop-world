//! DTW-owned contracts. Native implementation types stay behind `Backend`.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppIdentity(pub String);

/// Exact identity returned by discovery; a PID alone cannot identify an instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppInstance {
    pub identity: AppIdentity,
    pub pid: u32,
    pub generation: u64,
}

/// A logical installed target can exist before its first native instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplicationTarget {
    pub app_id: String,
    pub name: String,
    pub instances: Vec<AppInstance>,
}

pub struct ApplicationLaunch {
    pub outcome: ActionOutcome,
    /// Only positively identified instances, including after partial delivery.
    pub instances: Vec<AppInstance>,
}

/// Catalog admission is about exact native members, not path equality. A stable
/// public application ID may cover more than one installed copy of an app.
pub fn validate_app_instances(apps: &[AppInstance]) -> Result<(), Error> {
    if apps.is_empty() || apps.len() > 32 {
        return Err(Error::NativeFailure {
            code: "invalid_app_instances".into(),
            message: "An application context requires between 1 and 32 verified instances".into(),
        });
    }
    if apps.iter().enumerate().any(|(index, app)| {
        apps[..index]
            .iter()
            .any(|prior| prior.pid == app.pid && prior != app)
    }) {
        return Err(Error::NativeFailure {
            code: "invalid_app_instances".into(),
            message: "One process cannot have conflicting native identities in the same catalog"
                .into(),
        });
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowTarget {
    pub app: AppInstance,
    pub native_id: u64,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputRoute {
    Semantic,
    Background,
    Foreground,
}
impl InputRoute {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Semantic => "semantic",
            Self::Background => "background",
            Self::Foreground => "foreground",
        }
    }
}

/// Provider-reported routing evidence, independent of effect confirmation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputDelivery {
    /// Action transport used by the provider.
    pub route: Option<InputRoute>,
    pub reason: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capability {
    Launch,
    Quit,
    CloseWindow,
    Windows,
    Observe,
    Press,
    Capture,
    Click,
    Move,
    Drag,
    TypeText,
    Keypress,
    Scroll,
    Focus,
    SetValue,
    ReadText,
    InvokeMenu,
    ShowMenu,
    SelectOption,
}

impl Capability {
    pub const ALL: [Self; 19] = [
        Self::Launch,
        Self::Quit,
        Self::CloseWindow,
        Self::Windows,
        Self::Observe,
        Self::Press,
        Self::Capture,
        Self::Click,
        Self::Move,
        Self::Drag,
        Self::TypeText,
        Self::Keypress,
        Self::Scroll,
        Self::Focus,
        Self::SetValue,
        Self::ReadText,
        Self::InvokeMenu,
        Self::ShowMenu,
        Self::SelectOption,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Launch => "launch",
            Self::Quit => "quit",
            Self::CloseWindow => "closeWindow",
            Self::Windows => "windows",
            Self::Observe => "observe",
            Self::Press => "press",
            Self::Capture => "capture",
            Self::Click => "click",
            Self::Move => "move",
            Self::Drag => "drag",
            Self::TypeText => "typeText",
            Self::Keypress => "keypress",
            Self::Scroll => "scroll",
            Self::Focus => "focus",
            Self::SetValue => "setValue",
            Self::ReadText => "readText",
            Self::InvokeMenu => "invokeMenu",
            Self::ShowMenu => "showMenu",
            Self::SelectOption => "selectOption",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|capability| capability.as_str() == name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderStamp {
    pub id: String,
    /// Changes when native state/worker ownership is replaced.
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ElementId(pub u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Element {
    pub id: ElementId,
    /// Comparison identity for view deltas only. May be reused over time.
    pub identity: Option<String>,
    /// Provider-retained object credential for renewal across observations.
    /// Comparison IDs (for example UIA runtime IDs) are not such a credential.
    pub rebind_identity: Option<String>,
    pub label: String,
    /// Semantic role reported independently of the human-readable label.
    pub role: String,
    pub name: Option<String>,
    /// The provider shortened the name or could not finish reading it.
    pub name_incomplete: bool,
    pub value: Option<String>,
    pub value_truncated: bool,
    /// None means the provider did not expose a readable enabled state.
    pub enabled: Option<bool>,
    pub focused: bool,
    /// DTW operations available on this element, not unimplemented native actions.
    pub actions: Vec<String>,
    pub can_press: bool,
}

/// Opaque to callers; context identity prevents cross-runtime reuse.
/// This is an in-process reference, not an authentication secret or wire format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObservationRef {
    pub(crate) context: u64,
    pub(crate) generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObservationKind {
    Semantic,
    Pixels,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObserveQuery {
    pub role: Option<String>,
    pub text: Option<String>,
    pub limit: u32,
}

impl Default for ObserveQuery {
    fn default() -> Self {
        Self {
            role: None,
            text: None,
            limit: 40,
        }
    }
}

/// Progress through a live native traversal, not an atomic UI snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveryPage {
    pub has_more: bool,
    pub complete: bool,
    pub reason: Option<String>,
    /// Cumulative native nodes visited by this query, including prior pages.
    pub visited: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageTransform {
    pub source: [f64; 4],
    pub size: [u32; 2],
}

impl ImageTransform {
    pub fn sample_axis(&self, axis: usize, pixel: u32) -> f64 {
        self.source[axis]
            + (f64::from(pixel) + 0.5) * self.source[axis + 2] / f64::from(self.size[axis])
    }

    pub fn pixel(&self, x: f64, y: f64, fraction: bool) -> Option<[u32; 2]> {
        let point = [x, y];
        let mut pixels = [0; 2];
        for axis in 0..2 {
            let extent = f64::from(self.size[axis]);
            let coord = if fraction {
                point[axis] * extent
            } else {
                point[axis]
            };
            if !(0.0..extent).contains(&coord) {
                return None;
            }
            pixels[axis] = coord as u32;
        }
        Some(pixels)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForegroundFrame {
    pub bounds: [i32; 4],
    pub dpi: u32,
    pub render_size: [i32; 2],
    pub source: [i32; 4],
    pub size: [u32; 2],
}

impl ForegroundFrame {
    pub fn transform(&self) -> ImageTransform {
        ImageTransform {
            source: self.source.map(f64::from),
            size: self.size,
        }
    }

    pub fn matches_geometry(&self, bounds: [i32; 4], dpi: u32, render_size: [i32; 2]) -> bool {
        self.bounds == bounds && self.dpi == dpi && self.render_size == render_size
    }
}

#[derive(Clone, Copy)]
pub struct ForegroundCrop {
    pub region: [f64; 4],
    // A follow-up discards the old region if the foreground canvas changed.
    pub previous_bounds: Option<[i32; 4]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageFrame {
    /// Foreign-window occlusion removed pixels from this capture.
    pub masked: bool,
    pub foreground: Option<ForegroundFrame>,
    pub width: u32,
    pub height: u32,
    pub png: Vec<u8>,
}

/// A private, independently sampled single-display surface. Providers must
/// prove full visibility and equal layer order before and after capture. Geometry is in the same screen space as WindowLayout.
#[derive(Clone, Debug, PartialEq)]
pub struct VisualSurface {
    pub target: WindowTarget,
    pub bounds: [f64; 4],
    pub display_id: u64,
    pub display_bounds: [f64; 4],
    pub display_pixels: [u32; 2],
    /// Provider-local comparison only. Never serialized into the model view.
    pub stack_token: [u8; 32],
}

#[derive(Clone, Debug, PartialEq)]
pub struct VisualSample {
    pub surface: VisualSurface,
    /// Only fully visible, non-sensitive objects from the supplied binding.
    pub regions: Vec<(ElementId, [f64; 4])>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PixelPoint {
    pub x: f64,
    pub y: f64,
}

/// A region in pixels of one retained capture, never desktop coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PixelRegion {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObserveScopeKind {
    Window,
    Menu,
    Subtree,
    Region,
    // Internal proofs. These are not user-selectable observation scopes.
    Descendants,
    NamedWindow,
}
impl ObserveScopeKind {
    pub const ALL: [Self; 4] = [Self::Window, Self::Menu, Self::Subtree, Self::Region];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Window => "window",
            Self::Menu => "menu",
            Self::Subtree => "subtree",
            Self::Region => "region",
            Self::Descendants => "descendants",
            Self::NamedWindow => "named_window",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ObserveScope {
    Window,
    Menu,
    Subtree(ElementId),
    /// Excludes the root. The binding must pin the original named parent
    /// and revalidate native ancestry before dispatch, even after paging.
    Descendants(ElementId),
    /// Retain the complete native title and recheck it at dispatch.
    NamedWindow,
    /// A private postcondition read. The provider must prove continuity
    /// with the exact native root retained by the preceding verified press.
    PressedWindow,
    Region(PixelRegion),
}
impl ObserveScope {
    pub fn kind(self) -> ObserveScopeKind {
        match self {
            Self::Window => ObserveScopeKind::Window,
            Self::Menu => ObserveScopeKind::Menu,
            Self::Subtree(_) => ObserveScopeKind::Subtree,
            Self::Descendants(_) => ObserveScopeKind::Descendants,
            Self::NamedWindow | Self::PressedWindow => ObserveScopeKind::NamedWindow,
            Self::Region(_) => ObserveScopeKind::Region,
        }
    }
    pub fn observation_kind(self) -> Option<ObservationKind> {
        match self {
            Self::Subtree(_) | Self::Descendants(_) => Some(ObservationKind::Semantic),
            Self::Region(_) => Some(ObservationKind::Pixels),
            _ => None,
        }
    }
}

/// UTF-16 offsets follow native text APIs and JS strings. Providers never split
/// surrogate pairs and pin the first read's content in the existing binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextRequest {
    pub element: ElementId,
    pub offset: u32,
    pub limit: u32,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextPage {
    pub text: String,
    pub offset: u32,
    pub next_offset: Option<u32>,
    pub total_length: u32,
}
pub struct BackendTextPage {
    pub target: WindowTarget,
    pub page: TextPage,
}

/// A scroll point bound to a retained observation, never a global coordinate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScrollAnchor {
    Pixels(PixelPoint),
    Element(ElementId),
}
impl ScrollAnchor {
    pub fn kind(self) -> ObservationKind {
        match self {
            Self::Pixels(_) => ObservationKind::Pixels,
            Self::Element(_) => ObservationKind::Semantic,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollRequest {
    pub anchor: ScrollAnchor,
    pub delta_x: i32,
    pub delta_y: i32,
}

/// One complete input transaction. No held keys or buttons escape an atomic call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowInput {
    Focus,
    TypeText { text: String },
    Keypress { keys: Vec<String> },
    Scroll { delta_x: i32, delta_y: i32 },
    InvokeMenu { path: Vec<String> },
}
impl WindowInput {
    pub fn capability(&self) -> Capability {
        match self {
            Self::Focus => Capability::Focus,
            Self::TypeText { .. } => Capability::TypeText,
            Self::Keypress { .. } => Capability::Keypress,
            Self::Scroll { .. } => Capability::Scroll,
            Self::InvokeMenu { .. } => Capability::InvokeMenu,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}
impl MouseButton {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Middle => "middle",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClickModifier {
    Cmd,
    Shift,
    Option,
    Ctrl,
}
impl ClickModifier {
    pub const ALL: [Self; 4] = [Self::Cmd, Self::Shift, Self::Option, Self::Ctrl];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cmd => "cmd",
            Self::Shift => "shift",
            Self::Option => "option",
            Self::Ctrl => "ctrl",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClickModifiers(u8);
impl ClickModifiers {
    pub fn insert(&mut self, modifier: ClickModifier) -> bool {
        let bit = 1 << modifier as u8;
        let inserted = self.0 & bit == 0;
        self.0 |= bit;
        inserted
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn names(self) -> impl Iterator<Item = &'static str> {
        ClickModifier::ALL
            .into_iter()
            .filter(move |modifier| self.0 & (1 << *modifier as u8) != 0)
            .map(ClickModifier::as_str)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClickOptions {
    pub button: MouseButton,
    pub count: u8,
    pub modifiers: ClickModifiers,
}
impl Default for ClickOptions {
    fn default() -> Self {
        Self {
            button: MouseButton::Left,
            count: 1,
            modifiers: ClickModifiers::default(),
        }
    }
}

/// A complete pointer transaction bound to one captured window. Never holds
/// buttons across calls; providers release an admitted drag on every exit.
#[derive(Clone, Debug, PartialEq)]
pub enum PointerGesture {
    Move(PixelPoint),
    Drag(Vec<PixelPoint>),
}
impl PointerGesture {
    pub fn points(&self) -> &[PixelPoint] {
        match self {
            Self::Move(point) => std::slice::from_ref(point),
            Self::Drag(path) => path,
        }
    }
    pub fn capability(&self) -> Capability {
        match self {
            Self::Move(_) => Capability::Move,
            Self::Drag(_) => Capability::Drag,
        }
    }
}

/// Validated screen-space layout; native JSON stays outside the portable core.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowLayout {
    bounds: [f64; 4],
    pub rank: u32,
    /// Optional native keyboard receiver, independent of visual z-order.
    pub keyboard_focused: Option<bool>,
    /// A proven modal receiver overrides its parent's stale focus hint.
    pub keyboard_modal: Option<bool>,
    /// Explicit native exclusion from active semantics, never from pixels or
    /// pointer hit testing. Unknown providers preserve z-order selection.
    pub semantic_candidate: Option<bool>,
}
impl Eq for WindowLayout {} // The constructor excludes NaN and infinity.
impl WindowLayout {
    pub fn new(bounds: [f64; 4], rank: u32) -> Option<Self> {
        (bounds.iter().all(|v| v.is_finite()) && bounds[2] > 0.0 && bounds[3] > 0.0).then_some(
            Self {
                bounds,
                rank,
                keyboard_focused: None,
                keyboard_modal: None,
                semantic_candidate: None,
            },
        )
    }
    pub fn bounds(&self) -> [f64; 4] {
        self.bounds
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    pub scene: Option<WindowLayout>,
    pub target: WindowTarget,
    pub title: String,
    pub visible: bool,
}

/// Read-only conditions for one exact registered window, never an input retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowWaitState {
    Dialog,
    Unblocked,
    Closed,
}
impl WindowWaitState {
    pub const ALL: [Self; 3] = [Self::Dialog, Self::Unblocked, Self::Closed];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dialog => "dialog",
            Self::Unblocked => "unblocked",
            Self::Closed => "closed",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowKind {
    Window,
    Dialog,
    Sheet,
}
impl WindowKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Window => "window",
            Self::Dialog => "dialog",
            Self::Sheet => "sheet",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowRelation {
    SameWindow,
    ChildModal,
    ApplicationModal,
}
impl WindowRelation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SameWindow => "same_window",
            Self::ChildModal => "child_modal",
            Self::ApplicationModal => "application_modal",
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchedWindow {
    pub window: WindowInfo,
    pub kind: WindowKind,
    pub relation: WindowRelation,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowStateProbe {
    /// A successful scoped read did not prove the requested condition yet.
    Pending {
        reason: String,
    },
    /// Only an exact native disappearance proves this condition.
    Closed,
    Window(MatchedWindow),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowWaitResult {
    pub probe: WindowStateProbe,
    pub samples: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InventoryScope {
    SameProcessStandardWindows,
    SameProcessApplicationSurfaces,
    /// The same-process inventory plus individually proven associated surfaces.
    /// This never claims that every possible association was discovered.
    ApplicationAndProvenAssociatedSurfaces {
        associated_count: u32,
    },
}

impl InventoryScope {
    pub(crate) fn associated_count(self) -> Option<u32> {
        match self {
            Self::ApplicationAndProvenAssociatedSurfaces { associated_count } => {
                Some(associated_count)
            }
            _ => None,
        }
    }
}

/// Bounded provider evidence, not an authorization or a retry instruction.
/// Names and error codes are provider-specific; no native handles or titles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InventoryDiagnostics {
    pub provider: String,
    pub counters: Vec<(String, u64)>,
    pub error_codes: Vec<i32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InventoryReport {
    pub scope: InventoryScope,
    pub candidate_count: u32,
    pub supported_count: u32,
    pub excluded_count: u32,
    pub diagnostics: InventoryDiagnostics,
}

impl InventoryReport {
    pub(crate) fn valid(&self) -> bool {
        let names = &self.diagnostics.counters;
        let valid_name = |name: &str| {
            !name.is_empty()
                && name.len() <= 64
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        };
        self.candidate_count <= 256
            && self
                .scope
                .associated_count()
                .is_none_or(|count| count <= self.supported_count)
            && u64::from(self.supported_count) + u64::from(self.excluded_count)
                <= u64::from(self.candidate_count)
            && valid_name(&self.diagnostics.provider)
            && names.len() <= 32
            && names.iter().enumerate().all(|(index, (name, count))| {
                valid_name(name)
                    && *count <= 1_000_000
                    && !names[..index].iter().any(|(previous, _)| previous == name)
            })
            && self.diagnostics.error_codes.len() <= 8
    }
}

/// A successful inventory proves its declared subset, never that an app has
/// no windows. Unsupported windows may remain even when `windows` is empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInventory {
    pub windows: Vec<WindowInfo>,
    pub report: InventoryReport,
}

/// Each provider inventory retains its exact process owner. A failed member
/// cannot prove that its previous windows disappeared or erase a healthy peer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceInventory {
    pub app: AppInstance,
    pub report: Result<InventoryReport, Error>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppWindowInventory {
    pub windows: Vec<WindowInfo>,
    pub instances: Vec<InstanceInventory>,
}

/// A live execution budget and cancellation view; providers poll it during IPC waits.
/// Remaining time is monotonic and cannot be extended by the provider.
pub struct CallContext<'a> {
    pub(crate) poll: &'a (dyn Fn() -> Result<std::time::Duration, Error> + Sync),
}
impl CallContext<'_> {
    pub fn remaining(&self) -> Result<std::time::Duration, Error> {
        (self.poll)()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observation {
    pub reference: ObservationRef,
    pub target: WindowTarget,
    pub elements: Vec<Element>,
    pub image: Option<ImageFrame>,
    pub kind: ObservationKind,
    pub discovery: Option<DiscoveryPage>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Closed,
    Cancelled,
    Busy,
    WrongApp,
    UnsupportedCapability,
    StaleObservation,
    WrongProvider,
    TargetChanged,
    InvalidObservation,
    InvalidPoint,
    ElementNotFound,
    ElementNotPressable,
    TimedOut,
    InventoryUnproven(InventoryReport),
    AppInventoryUnproven(Vec<Error>),
    BackendFailed(String),
    NativeFailure {
        code: String,
        message: String,
    },
    PermissionRequired {
        capability: String,
        message: String,
        host_name: Option<String>,
        host_bundle_id: Option<String>,
        restart_may_be_required: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchState {
    NotDispatched,
    Dispatched,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffectEvidence {
    /// Describes the specific postcondition observed, never overall task success.
    Confirmed(String),
    Unverified,
    Mismatch {
        expected: String,
        observed: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionOutcome {
    pub delivery: Option<InputDelivery>,
    pub dispatch: DispatchState,
    pub evidence: EffectEvidence,
    pub error: Option<Error>,
}

impl ActionOutcome {
    pub fn rejected(error: Error) -> Self {
        Self {
            delivery: None,
            dispatch: DispatchState::NotDispatched,
            evidence: EffectEvidence::Unverified,
            error: Some(error),
        }
    }

    pub fn unknown(error: Error) -> Self {
        Self {
            delivery: None,
            dispatch: DispatchState::Unknown,
            evidence: EffectEvidence::Unverified,
            error: Some(error),
        }
    }
}

pub struct BackendObservation<B> {
    /// Actual verified target, checked against the requested target on return.
    pub target: WindowTarget,
    pub elements: Vec<Element>,
    pub image: Option<ImageFrame>,
    pub binding: B,
    pub discovery: Option<DiscoveryPage>,
}

/// A continuation updates the original binding; ownership is never duplicated.
pub struct BackendObservationPage {
    pub target: WindowTarget,
    pub elements: Vec<Element>,
    pub discovery: DiscoveryPage,
}

/// An exact record-specific receipt that must still be absent after native
/// input preparation. This is private to a single verified locator press.
#[derive(Clone)]
pub struct AbsentReceipt {
    pub role: String,
    pub name: String,
}

/// Statically selected capability groups; no generic tool escape.
///
/// Implementations revalidate OS ownership and retain handles through completion.
/// Actions the provider can bind to a fresh, scoped native identity.
/// Read access to descendants alone never grants a write capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocatorActions {
    Unsupported,
    GroupButton,
    Scoped,
}

/// Native adapters isolate blocking APIs in supervised workers and poll the call
/// context. Cancellation cannot undo dispatched input. `stamp` and `supports`
/// are nonblocking. Binding cleanup must be bounded and safe on any calling thread.
pub trait Backend: Send + Sync {
    type Binding: Send;

    fn locator_actions() -> LocatorActions
    where
        Self: Sized,
    {
        LocatorActions::Unsupported
    }

    /// Tighten one existing binding before a strict locator input. No I/O,
    /// payload or new authority is permitted here. The provider must recheck
    /// this budget at native admission, without shortening receipt/cleanup
    /// timeouts. None allows one sample under the execution deadline.
    fn bind_locator(
        _binding: &mut Self::Binding,
        _before: Option<std::time::Instant>,
        _absent: Option<AbsentReceipt>,
    ) -> Result<(), Error>
    where
        Self: Sized,
    {
        Err(Error::UnsupportedCapability)
    }

    /// Whether this native owner can admit future work. This is a nonblocking
    /// lifecycle read, not a target validation or permission check. A false
    /// result does not erase the original error or prove cleanup succeeded;
    /// the host must retire this owner before replacing it for a new request.
    fn is_available(&self) -> bool {
        true
    }
    /// Positive evidence that the exact native process has exited.
    fn is_reaped(&self) -> bool {
        false
    }

    /// Sticky failure to settle owned native resources after an operation.
    /// Reading this never performs cleanup and never replaces the operation's
    /// original result. Execution owners must seal admission and report it
    /// separately, including when a script catches the operation's own error.
    fn cleanup_error(&self) -> Option<Error> {
        None
    }

    /// Release temporary resources owned by one script.
    /// App state and native observations remain available to later scripts.
    fn finish_execution(&self) -> Result<(), Error> {
        Ok(())
    }

    /// Stop and reap native resources. Failure does not reopen admission.
    fn shutdown(&self) -> Result<(), Error> {
        Ok(())
    }
    fn stamp(&self) -> ProviderStamp;
    fn supports(&self, capability: Capability) -> bool;
    /// A provider that exposes read-only multi-window discovery must keep
    /// selector writes on one proven window throughout the original request.
    fn single_window_selector_writes(&self) -> bool {
        false
    }
    fn uses_foreground_capture(&self) -> bool {
        false
    }
    /// Samples must validate the exact pixel binding's native content bounds
    /// when supplied. Unknown visibility must never yield a sample.
    fn visual_sample(
        &self,
        _target: &WindowTarget,
        _semantic: Option<&Self::Binding>,
        _pixels: Option<&Self::Binding>,
        _elements: &[ElementId],
        _call: &CallContext<'_>,
    ) -> Result<VisualSample, Error> {
        Err(Error::UnsupportedCapability)
    }
    fn capture_foreground(
        &self,
        _target: &WindowTarget,
        _crop: ForegroundCrop,
        _call: &CallContext<'_>,
    ) -> Result<BackendObservation<Self::Binding>, Error> {
        Err(Error::UnsupportedCapability)
    }
    /// Refresh a pointer binding against the physical bounds of a published frame.
    fn bind_foreground_pixels(
        &self,
        _target: &WindowTarget,
        _frame: ForegroundFrame,
        _call: &CallContext<'_>,
    ) -> Result<BackendObservation<Self::Binding>, Error> {
        Err(Error::UnsupportedCapability)
    }
    /// Stable provider coverage and runtime conditions for tool discovery.
    fn coverage(&self) -> &'static str {
        "Provider-defined application window subset"
    }
    fn conditions(&self) -> &'static [&'static str] {
        &[]
    }
    fn launch_application(&self, _app_id: &str, _call: &CallContext<'_>) -> ApplicationLaunch {
        ApplicationLaunch {
            outcome: ActionOutcome::rejected(Error::UnsupportedCapability),
            instances: Vec::new(),
        }
    }
    fn focus_application(&self, _app: &AppInstance, _call: &CallContext<'_>) -> ActionOutcome {
        ActionOutcome::rejected(Error::UnsupportedCapability)
    }
    fn keypress_application(
        &self,
        _app: &AppInstance,
        _keys: &[String],
        _call: &CallContext<'_>,
    ) -> ActionOutcome {
        ActionOutcome::rejected(Error::UnsupportedCapability)
    }
    fn quit_application(&self, _app: &AppInstance, _call: &CallContext<'_>) -> ActionOutcome {
        ActionOutcome::rejected(Error::UnsupportedCapability)
    }
    /// Read-only proof that this exact native incarnation has exited. Missing
    /// window/AX metadata is not exit evidence. Unknown/unsupported providers
    /// return an error, preserving the original failed observation.
    fn application_exited(
        &self,
        _app: &AppInstance,
        _call: &CallContext<'_>,
    ) -> Result<bool, Error> {
        Err(Error::UnsupportedCapability)
    }
    fn close_window(&self, _target: &WindowTarget, _call: &CallContext<'_>) -> ActionOutcome {
        ActionOutcome::rejected(Error::UnsupportedCapability)
    }
    fn windows(
        &self,
        _app: &AppInstance,
        _call: &CallContext<'_>,
    ) -> Result<WindowInventory, Error> {
        Err(Error::UnsupportedCapability)
    }
    fn supported_window_wait_states(&self) -> &'static [WindowWaitState] {
        &[]
    }
    fn probe_window_state(
        &self,
        _target: &WindowTarget,
        _state: WindowWaitState,
        _call: &CallContext<'_>,
    ) -> Result<WindowStateProbe, Error> {
        Err(Error::UnsupportedCapability)
    }
    fn observe(
        &self,
        target: &WindowTarget,
        call: &CallContext<'_>,
    ) -> Result<BackendObservation<Self::Binding>, Error>;
    fn observe_page(
        &self,
        target: &WindowTarget,
        query: &ObserveQuery,
        call: &CallContext<'_>,
    ) -> Result<BackendObservation<Self::Binding>, Error> {
        if query.role.is_some() || query.text.is_some() {
            return Err(Error::UnsupportedCapability);
        }
        let mut observed = self.observe(target, call)?;
        if observed.elements.len() > query.limit as usize {
            return Err(Error::UnsupportedCapability);
        }
        if observed.discovery.is_none() {
            observed.discovery = Some(DiscoveryPage {
                has_more: false,
                complete: true,
                reason: None,
                visited: observed.elements.len() as u32,
            });
        }
        Ok(observed)
    }
    fn supports_observe_scope(&self, scope: ObserveScopeKind) -> bool {
        scope == ObserveScopeKind::Window
    }
    fn observe_scoped(
        &self,
        target: &WindowTarget,
        query: &ObserveQuery,
        scope: ObserveScope,
        _binding: Option<&Self::Binding>,
        call: &CallContext<'_>,
    ) -> Result<BackendObservation<Self::Binding>, Error> {
        if scope != ObserveScope::Window {
            return Err(Error::UnsupportedCapability);
        }
        self.observe_page(target, query, call)
    }
    /// Optional diagnostic names for two retained, otherwise identical
    /// buttons. Never return a value field, handle, or another app's data.
    fn group_hints(
        &self,
        _target: &WindowTarget,
        _binding: &Self::Binding,
        _elements: [ElementId; 2],
        _call: &CallContext<'_>,
    ) -> Result<Option<[String; 2]>, Error> {
        Ok(None)
    }
    fn read_text(
        &self,
        _target: &WindowTarget,
        _binding: &Self::Binding,
        _request: TextRequest,
        _call: &CallContext<'_>,
    ) -> Result<BackendTextPage, Error> {
        Err(Error::UnsupportedCapability)
    }
    fn continue_observation(
        &self,
        _target: &WindowTarget,
        _binding: &Self::Binding,
        _call: &CallContext<'_>,
    ) -> Result<BackendObservationPage, Error> {
        Err(Error::UnsupportedCapability)
    }
    fn press(
        &self,
        target: &WindowTarget,
        binding: &Self::Binding,
        element: ElementId,
        call: &CallContext<'_>,
    ) -> ActionOutcome;
    /// A private frame comparison must fail on the first unstable sample.
    /// A provider's ordinary capture may retry and cannot substitute here.
    fn capture_for_frame(
        &self,
        _target: &WindowTarget,
        _call: &CallContext<'_>,
    ) -> Result<BackendObservation<Self::Binding>, Error> {
        Err(Error::UnsupportedCapability)
    }
    fn capture(
        &self,
        _target: &WindowTarget,
        _call: &CallContext<'_>,
    ) -> Result<BackendObservation<Self::Binding>, Error> {
        Err(Error::UnsupportedCapability)
    }
    fn input(
        &self,
        _target: &WindowTarget,
        _input: &WindowInput,
        _call: &CallContext<'_>,
    ) -> ActionOutcome {
        ActionOutcome::rejected(Error::UnsupportedCapability)
    }
    /// Separate from center scrolling, so unsupported providers reject before
    /// Core consumes the observation.
    fn supports_scroll_anchor(&self, _kind: ObservationKind) -> bool {
        false
    }
    fn scroll_at(
        &self,
        _target: &WindowTarget,
        _binding: &Self::Binding,
        _scroll: ScrollRequest,
        _call: &CallContext<'_>,
    ) -> ActionOutcome {
        ActionOutcome::rejected(Error::UnsupportedCapability)
    }
    fn set_value(
        &self,
        _target: &WindowTarget,
        _binding: &Self::Binding,
        _element: ElementId,
        _value: &str,
        _call: &CallContext<'_>,
    ) -> ActionOutcome {
        ActionOutcome::rejected(Error::UnsupportedCapability)
    }
    fn show_menu(
        &self,
        _target: &WindowTarget,
        _binding: &Self::Binding,
        _element: ElementId,
        _call: &CallContext<'_>,
    ) -> ActionOutcome {
        ActionOutcome::rejected(Error::UnsupportedCapability)
    }
    fn select_option(
        &self,
        _target: &WindowTarget,
        _binding: &Self::Binding,
        _element: ElementId,
        _option: &str,
        _call: &CallContext<'_>,
    ) -> ActionOutcome {
        ActionOutcome::rejected(Error::UnsupportedCapability)
    }
    fn supports_type_text_target(&self) -> bool {
        false
    }
    /// The last input pinned an editor. Skip settling and refuse windowless
    /// shortcuts while pinned. The backend must still recheck the receiver.
    fn has_confirmed_editor(&self) -> bool {
        false
    }
    fn type_text_at(
        &self,
        _target: &WindowTarget,
        _binding: &Self::Binding,
        _element: ElementId,
        _text: &str,
        _call: &CallContext<'_>,
    ) -> ActionOutcome {
        ActionOutcome::rejected(Error::UnsupportedCapability)
    }
    fn pointer_gesture(
        &self,
        _target: &WindowTarget,
        _binding: &Self::Binding,
        _gesture: &PointerGesture,
        _call: &CallContext<'_>,
    ) -> ActionOutcome {
        ActionOutcome::rejected(Error::UnsupportedCapability)
    }
    fn click_with_options(
        &self,
        target: &WindowTarget,
        binding: &Self::Binding,
        point: PixelPoint,
        options: ClickOptions,
        call: &CallContext<'_>,
    ) -> ActionOutcome {
        if options == ClickOptions::default() {
            self.click(target, binding, point, call)
        } else {
            ActionOutcome::rejected(Error::UnsupportedCapability)
        }
    }
    fn click(
        &self,
        _target: &WindowTarget,
        _binding: &Self::Binding,
        _point: PixelPoint,
        _call: &CallContext<'_>,
    ) -> ActionOutcome {
        ActionOutcome::rejected(Error::UnsupportedCapability)
    }
}

#[cfg(test)]
pub(crate) fn test_inventory(windows: Vec<WindowInfo>) -> WindowInventory {
    WindowInventory {
        report: InventoryReport {
            scope: InventoryScope::SameProcessStandardWindows,
            candidate_count: windows.len() as u32,
            supported_count: windows.len() as u32,
            excluded_count: 0,
            diagnostics: InventoryDiagnostics {
                provider: "test".into(),
                counters: vec![],
                error_codes: vec![],
            },
        },
        windows,
    }
}
