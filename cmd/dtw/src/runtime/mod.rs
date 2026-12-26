//! One app-bound execution context, with window- and kind-scoped observations.
//!
//! This module owns app identity, reference lifetime and execution admission.
//! Harness approval policy is outside DTW; no authorization state is kept here.

pub use crate::computer::validate_app_instances;
use crate::computer::*;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Mutex, MutexGuard,
};
use std::time::{Duration, Instant};

#[cfg(test)]
mod input_tests;
mod lifecycle;
mod predicate;
pub use predicate::{Presence, ReceiptPhase};
#[cfg(test)]
mod tests;
mod visual;
mod window_wait;

// In the dependency-free Core and in normal builds this is a direct call.
// Count actual provider entries, including failed reads, once per member.
pub(crate) fn provider_read<T>(
    _operation: &'static str,
    read: impl FnOnce() -> Result<T, Error>,
) -> Result<T, Error> {
    #[cfg(feature = "acceptance-trace")]
    return crate::acceptance_trace::read(_operation, read);
    #[cfg(not(feature = "acceptance-trace"))]
    read()
}

/// Deliberate probe and settle pauses only. Native calls, VM waits for host
/// replies and transport backpressure are accounted for separately.
pub(crate) fn probe_delay(delay: Duration) {
    #[cfg(feature = "acceptance-trace")]
    let _stage = crate::acceptance_trace::stage("wait");
    std::thread::sleep(delay);
}

static NEXT_CONTEXT: AtomicU64 = AtomicU64::new(1);

/// Maximum budget of one atomic backend call; scripts may tighten it further.
const MAX_CALL_DURATION: Duration = Duration::from_secs(15);
const MAX_OBSERVATION_SLOTS: usize = 32;
const MAX_QUERY_ELEMENTS: usize = 4096;
const MAX_QUERY_VISITED: u32 = 8192;
const MAX_OBSERVATION_BYTES: usize = 8 * 1024 * 1024;

/// Context-level conclusion plus the provider's original evidence. A cancelled
/// context can be uncertain even when a late provider reply reports success.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionReceipt {
    pub outcome: ActionOutcome,
    pub provider_outcome: Option<ActionOutcome>,
    pub interruption: Option<Error>,
}

impl ActionReceipt {
    fn rejected(error: Error) -> Self {
        Self {
            outcome: ActionOutcome::rejected(error),
            provider_outcome: None,
            interruption: None,
        }
    }

    fn from_provider(provider_outcome: ActionOutcome, interruption: Option<Error>) -> Self {
        let outcome = match &interruption {
            Some(error) if provider_outcome.dispatch != DispatchState::NotDispatched => {
                let mut uncertain = ActionOutcome::unknown(error.clone());
                uncertain.delivery = provider_outcome.delivery.clone();
                uncertain
            }
            _ => provider_outcome.clone(),
        };
        Self {
            outcome,
            provider_outcome: Some(provider_outcome),
            interruption,
        }
    }
}

pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
}

pub struct MonotonicClock;
impl Clock for MonotonicClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

#[derive(Clone, Copy)]
enum PixelRead {
    FrameCheck,
    Crop(ForegroundCrop),
    Bind(ForegroundFrame),
}

struct LiveObservation<B> {
    reference: ObservationRef,
    provider: ProviderStamp,
    target: WindowTarget,
    expires_at: Instant,
    elements: Vec<Element>,
    kind: ObservationKind,
    image_size: Option<(u32, u32)>,
    query: Option<ObserveQuery>,
    discovery: Option<DiscoveryPage>,
    native: B,
}

/// Temporarily owns a binding across a native read without holding Core's lock.
/// Reinstatement never extends its original lifetime or revives a closed context.
struct HeldObservation<'a, B: Backend, C: Clock> {
    runtime: &'a Runtime<B, C>,
    live: Option<LiveObservation<B::Binding>>,
    preserve: bool,
}
impl<B: Backend, C: Clock> Drop for HeldObservation<'_, B, C> {
    fn drop(&mut self) {
        let Some(live) = self.live.take() else {
            return;
        };
        let mut state = self.runtime.state();
        if self.preserve
            && self.runtime.live_context(&state).is_ok()
            && live.provider == self.runtime.backend.stamp()
            && self.runtime.clock.now() < live.expires_at
            && state.apps.contains(&live.target.app)
        {
            state.observations.push(live);
        } else {
            drop(state);
            drop(live);
        }
    }
}

struct State<B> {
    apps: Vec<AppInstance>,
    busy: bool,
    cancelled: bool,
    closed: bool,
    generation: u64,
    observations: Vec<LiveObservation<B>>,
}

pub struct Runtime<B: Backend, C: Clock = MonotonicClock> {
    // Rust drops fields in declaration order. Release native bindings before
    // shutting down the provider they may need for cleanup.
    state: Mutex<State<B::Binding>>,
    backend: B,
    clock: C,
    observation_ttl: Duration,
    context: u64,
    application_id: Option<String>,
}

impl<B: Backend> Runtime<B> {
    pub fn for_application(
        backend: B,
        app_id: String,
        apps: Vec<AppInstance>,
        observation_ttl: Duration,
    ) -> Result<Self, Error> {
        let mut runtime =
            Self::with_apps_and_clock_inner(backend, apps, observation_ttl, MonotonicClock, true)?;
        runtime.application_id = Some(app_id);
        Ok(runtime)
    }
    pub fn new(backend: B, app: AppInstance, observation_ttl: Duration) -> Self {
        Self::with_clock(backend, app, observation_ttl, MonotonicClock)
    }

    pub fn with_apps(
        backend: B,
        apps: Vec<AppInstance>,
        observation_ttl: Duration,
    ) -> Result<Self, Error> {
        Self::with_apps_and_clock(backend, apps, observation_ttl, MonotonicClock)
    }
}

impl<B: Backend, C: Clock> Runtime<B, C> {
    pub fn with_clock(backend: B, app: AppInstance, observation_ttl: Duration, clock: C) -> Self {
        Self::with_apps_and_clock(backend, vec![app], observation_ttl, clock)
            .expect("single application instance is valid")
    }

    pub fn with_apps_and_clock(
        backend: B,
        apps: Vec<AppInstance>,
        observation_ttl: Duration,
        clock: C,
    ) -> Result<Self, Error> {
        Self::with_apps_and_clock_inner(backend, apps, observation_ttl, clock, false)
    }

    fn with_apps_and_clock_inner(
        backend: B,
        apps: Vec<AppInstance>,
        observation_ttl: Duration,
        clock: C,
        dormant: bool,
    ) -> Result<Self, Error> {
        let apps = if dormant && apps.is_empty() {
            apps
        } else {
            normalized_instances(apps)?
        };
        let context = NEXT_CONTEXT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .expect("execution context identity exhausted");
        Ok(Self {
            backend,
            clock,
            observation_ttl,
            context,
            application_id: None,
            state: Mutex::new(State {
                apps,
                busy: false,
                cancelled: false,
                closed: false,
                generation: 0,
                observations: Vec::new(),
            }),
        })
    }

    fn state(&self) -> MutexGuard<'_, State<B::Binding>> {
        self.state.lock().expect("execution state poisoned")
    }

    pub fn instances(&self) -> Vec<AppInstance> {
        self.state().apps.clone()
    }

    /// Reconciliation is an admission operation. Retiring one native member
    /// neither resets logical app state nor shuts down the shared provider.
    pub fn reconcile_instances(&self, apps: Vec<AppInstance>) -> Result<(), Error> {
        let apps = if self.application_id.is_some() && apps.is_empty() {
            apps
        } else {
            normalized_instances(apps)?
        };
        let (flight, retired) = {
            let mut state = self.state();
            self.live_context(&state)?;
            if state.busy {
                return Err(Error::Busy);
            }
            state.busy = true;
            let retired = take_observations(&mut state, |o| !apps.contains(&o.target.app));
            state.apps = apps;
            (Flight::new(&self.state), retired)
        };
        drop(retired);
        let state = flight.finish();
        self.live_context(&state)?;
        self.backend.cleanup_error().map_or(Ok(()), Err)
    }

    /// Resource cleanup diagnostics remain separate from native action evidence.
    pub fn cleanup_error(&self) -> Option<Error> {
        self.backend.cleanup_error()
    }

    /// Used only at a new execution boundary. Recovery never replays a call or
    /// transfers native references from a retired provider to its replacement.
    pub fn provider_available(&self) -> bool {
        self.backend.is_available()
    }
    pub fn provider_reaped(&self) -> bool {
        self.backend.is_reaped()
    }

    pub fn finish_execution(&self) -> Result<(), Error> {
        self.backend.finish_execution()
    }

    /// Reports retained ownership for public reference-cache cleanup only.
    /// This does not call the provider or validate whether an action can dispatch.
    pub fn retains_observation(&self, reference: ObservationRef) -> bool {
        let state = self.state();
        !state.closed
            && !state.cancelled
            && state
                .observations
                .iter()
                .any(|live| live.reference == reference && self.clock.now() < live.expires_at)
    }

    fn validate_target(
        &self,
        state: &State<B::Binding>,
        app: &AppInstance,
        capability: Capability,
    ) -> Result<(), Error> {
        self.live_context(state)?;
        if !state.apps.contains(app) {
            return Err(Error::WrongApp);
        }
        if !self.backend.supports(capability) {
            return Err(Error::UnsupportedCapability);
        }
        Ok(())
    }

    fn live_context(&self, state: &State<B::Binding>) -> Result<(), Error> {
        if state.closed {
            return Err(Error::Closed);
        }
        if state.cancelled {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    fn bounded_deadline(&self, requested: Option<Instant>) -> Option<Instant> {
        let maximum = self.clock.now() + MAX_CALL_DURATION;
        Some(requested.map_or(maximum, |deadline| deadline.min(maximum)))
    }

    // This check takes no state lock: callers also use it while holding admission.
    fn check_deadline(&self, deadline: Option<Instant>) -> Result<(), Error> {
        if deadline.is_some_and(|until| self.clock.now() >= until) {
            Err(Error::TimedOut)
        } else {
            Ok(())
        }
    }

    fn remaining(&self, expires_at: Instant, deadline: Option<Instant>) -> Result<Duration, Error> {
        self.live_context(&self.state())?;
        let expires_at = deadline.map_or(expires_at, |until| until.min(expires_at));
        let remaining = expires_at.saturating_duration_since(self.clock.now());
        if remaining.is_zero() {
            Err(Error::TimedOut)
        } else {
            Ok(remaining)
        }
    }

    /// Discovers surfaces independently of semantic observation support.
    pub fn windows(&self) -> Result<AppWindowInventory, Error> {
        self.list_windows(None)
    }

    /// Tightens this call's execution budget.
    pub fn windows_until(&self, deadline: Instant) -> Result<AppWindowInventory, Error> {
        self.list_windows(Some(deadline))
    }

    fn list_windows(&self, deadline: Option<Instant>) -> Result<AppWindowInventory, Error> {
        let deadline = self.bounded_deadline(deadline);
        let (flight, retired, provider, apps) = {
            let mut state = self.state();
            if state.busy {
                return Err(Error::Busy);
            }
            self.live_context(&state)?;
            if state.apps.is_empty() {
                return Err(Error::NativeFailure {
                    code: "app_unavailable".into(),
                    message: "Application has no running instance; call app.launch() first".into(),
                });
            }
            if !self.backend.supports(Capability::Windows) {
                return Err(Error::UnsupportedCapability);
            }
            self.check_deadline(deadline)?;
            state.busy = true;
            let now = self.clock.now();
            let retired = take_observations(&mut state, |o| o.expires_at <= now);
            (
                Flight::new(&self.state),
                retired,
                self.backend.stamp(),
                state.apps.clone(),
            )
        };
        drop(retired);
        let poll = || self.remaining(deadline.expect("bounded call deadline"), deadline);
        let call = CallContext { poll: &poll };
        let mut inventory = AppWindowInventory {
            windows: Vec::new(),
            instances: Vec::new(),
        };
        let mut fatal = None;
        for app in apps {
            // Context cancellation, provider replacement and the overall deadline
            // terminate the operation. A member's own inventory failure does not.
            let admission = call.remaining().and_then(|_| {
                if self.backend.stamp() == provider {
                    Ok(())
                } else {
                    Err(Error::WrongProvider)
                }
            });
            if let Err(error) = admission {
                fatal = Some(error);
                break;
            }
            let report = match provider_read("windows", || self.backend.windows(&app, &call))
                .and_then(|value| validate_inventory(&app, value))
            {
                Ok(value) if inventory.windows.len() + value.windows.len() <= 256 => {
                    inventory.windows.extend(value.windows);
                    Ok(value.report)
                }
                Ok(_) => Err(resource_limit(
                    "Aggregate window inventory exceeds 256 windows",
                )),
                Err(Error::InventoryUnproven(report)) if !report.valid() => {
                    Err(Error::BackendFailed("Invalid inventory diagnostics".into()))
                }
                Err(error) => Err(error),
            };
            if let Err(error) = &report {
                // A session transition invalidates even the members already read.
                if matches!(
                    error,
                    Error::Closed | Error::Cancelled | Error::WrongProvider
                ) || matches!(error, Error::NativeFailure { code, .. }
                        if matches!(code.as_str(), "screen_locked" | "desktop_unavailable"))
                {
                    fatal = Some(error.clone());
                    break;
                }
            }
            inventory.instances.push(InstanceInventory { app, report });
        }
        let validated = match fatal {
            Some(error) => Err(error),
            None if inventory
                .instances
                .iter()
                .all(|instance| instance.report.is_err()) =>
            {
                let errors: Vec<_> = inventory
                    .instances
                    .into_iter()
                    .map(|instance| instance.report.unwrap_err())
                    .collect();
                if errors.len() == 1 {
                    Err(errors.into_iter().next().unwrap())
                } else {
                    Err(Error::AppInventoryUnproven(errors))
                }
            }
            None => Ok(inventory),
        };
        let mut state = self.state();
        let result = self
            .live_context(&state)
            .and_then(|_| self.check_deadline(deadline))
            .and_then(|_| {
                if self.backend.stamp() == provider {
                    Ok(())
                } else {
                    Err(Error::WrongProvider)
                }
            })
            .and(validated);
        // Only a member's complete validated inventory proves that member's
        // target disappeared. An unavailable sibling retains its live references.
        let retired =
            match &result {
                Ok(inventory) => take_observations(&mut state, |o| {
                    o.expires_at <= self.clock.now()
                        || (inventory.instances.iter().any(|instance| {
                            instance.app == o.target.app && instance.report.is_ok()
                        }) && !inventory
                            .windows
                            .iter()
                            .any(|window| window.target == o.target))
                }),
                Err(_) => Vec::new(),
            };
        drop(state);
        drop(retired);
        let state = flight.finish();
        self.live_context(&state)?;
        self.check_deadline(deadline)?;
        if self.backend.stamp() != provider {
            return Err(Error::WrongProvider);
        }
        result
    }

    pub fn observe(&self, target: &WindowTarget) -> Result<Observation, Error> {
        self.read(
            target,
            ObservationKind::Semantic,
            Some(&ObserveQuery::default()),
            None,
        )
    }

    pub fn observe_until(
        &self,
        target: &WindowTarget,
        deadline: Instant,
    ) -> Result<Observation, Error> {
        self.observe_query_until(target, &ObserveQuery::default(), deadline)
    }

    pub fn observe_query_until(
        &self,
        target: &WindowTarget,
        query: &ObserveQuery,
        deadline: Instant,
    ) -> Result<Observation, Error> {
        self.read(
            target,
            ObservationKind::Semantic,
            Some(query),
            Some(deadline),
        )
    }

    pub fn capture(&self, target: &WindowTarget) -> Result<Observation, Error> {
        self.read(target, ObservationKind::Pixels, None, None)
    }

    pub fn capture_until(
        &self,
        target: &WindowTarget,
        deadline: Instant,
    ) -> Result<Observation, Error> {
        self.read(target, ObservationKind::Pixels, None, Some(deadline))
    }

    pub(crate) fn capture_for_frame_until(
        &self,
        target: &WindowTarget,
        deadline: Instant,
    ) -> Result<Observation, Error> {
        self.read_scoped(
            target,
            ObservationKind::Pixels,
            None,
            Some(deadline),
            ObserveScope::Window,
            None,
            Some(PixelRead::FrameCheck),
        )
    }

    pub fn supports_observe_scope(&self, scope: ObserveScopeKind) -> bool {
        self.backend.supports(Capability::Observe) && self.backend.supports_observe_scope(scope)
    }

    pub fn single_window_selector_writes(&self) -> bool {
        self.backend.single_window_selector_writes()
    }

    pub fn uses_foreground_capture(&self) -> bool {
        self.backend.uses_foreground_capture()
    }

    pub fn has_confirmed_editor(&self) -> bool {
        self.backend.has_confirmed_editor()
    }

    pub fn capture_foreground_until(
        &self,
        target: &WindowTarget,
        crop: ForegroundCrop,
        deadline: Instant,
    ) -> Result<Observation, Error> {
        self.read_scoped(
            target,
            ObservationKind::Pixels,
            None,
            Some(deadline),
            ObserveScope::Window,
            None,
            Some(PixelRead::Crop(crop)),
        )
    }

    pub fn bind_foreground_pixels_until(
        &self,
        target: &WindowTarget,
        frame: ForegroundFrame,
        deadline: Instant,
    ) -> Result<Observation, Error> {
        self.read_scoped(
            target,
            ObservationKind::Pixels,
            None,
            Some(deadline),
            ObserveScope::Window,
            None,
            Some(PixelRead::Bind(frame)),
        )
    }

    fn read(
        &self,
        target: &WindowTarget,
        kind: ObservationKind,
        query: Option<&ObserveQuery>,
        deadline: Option<Instant>,
    ) -> Result<Observation, Error> {
        self.read_scoped(
            target,
            kind,
            query,
            deadline,
            ObserveScope::Window,
            None,
            None,
        )
    }

    pub fn observe_scoped_until(
        &self,
        target: &WindowTarget,
        query: &ObserveQuery,
        scope: ObserveScope,
        reference: Option<ObservationRef>,
        deadline: Instant,
    ) -> Result<Observation, Error> {
        self.read_scoped(
            target,
            ObservationKind::Semantic,
            Some(query),
            Some(deadline),
            scope,
            reference,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn read_scoped(
        &self,
        target: &WindowTarget,
        kind: ObservationKind,
        query: Option<&ObserveQuery>,
        deadline: Option<Instant>,
        scope: ObserveScope,
        source_ref: Option<ObservationRef>,
        pixels: Option<PixelRead>,
    ) -> Result<Observation, Error> {
        if let Some(query) = query {
            validate_query(query)?;
        }
        if kind == ObservationKind::Semantic && !self.backend.supports_observe_scope(scope.kind()) {
            return Err(Error::UnsupportedCapability);
        }
        if scope.observation_kind().is_some() != source_ref.is_some() {
            return Err(Error::InvalidObservation);
        }
        let deadline = self.bounded_deadline(deadline);
        let capability = match kind {
            ObservationKind::Semantic => Capability::Observe,
            ObservationKind::Pixels => Capability::Capture,
        };
        let (flight, reference, provider, started_at, retired, source) = {
            let mut state = self.state();
            if state.busy {
                return Err(Error::Busy);
            }
            self.validate_target(&state, &target.app, capability)?;
            self.check_deadline(deadline)?;
            let source_index = source_ref
                .map(|reference| {
                    let index = self.bound_observation(
                        &state,
                        target,
                        reference,
                        scope.observation_kind().unwrap(),
                    )?;
                    let live = &state.observations[index];
                    match scope {
                        ObserveScope::Subtree(element) | ObserveScope::Descendants(element)
                            if !live.elements.iter().any(|e| e.id == element) =>
                        {
                            return Err(Error::ElementNotFound)
                        }
                        ObserveScope::Region(region) => validate_region(
                            region,
                            live.image_size.ok_or(Error::InvalidObservation)?,
                        )?,
                        _ => {}
                    }
                    Ok(index)
                })
                .transpose()?;
            let now = self.clock.now();
            if state
                .observations
                .iter()
                .filter(|o| o.expires_at > now && !(o.target == *target && o.kind == kind))
                .count()
                >= MAX_OBSERVATION_SLOTS
            {
                return Err(resource_limit("Observation slot limit reached"));
            }
            state.generation = state
                .generation
                .checked_add(1)
                .expect("observation identity exhausted");
            let reference = ObservationRef {
                context: self.context,
                generation: state.generation,
            };
            let source = source_index.map(|index| state.observations.swap_remove(index));
            let retired = take_observations(&mut state, |o| {
                o.expires_at <= now || (o.target == *target && o.kind == kind)
            });
            let provider = self.backend.stamp();
            let started_at = self.clock.now();
            state.busy = true;
            (
                Flight::new(&self.state),
                reference,
                provider,
                started_at,
                retired,
                source,
            )
        };
        let source = HeldObservation {
            runtime: self,
            live: source,
            preserve: matches!(scope, ObserveScope::Region(_)),
        };
        let expires_at = started_at
            .checked_add(self.observation_ttl)
            .unwrap_or(started_at);
        // A new query gets its own lifetime, but its source must remain fresh
        // until this read finishes proving the scope against the native target.
        let source_expires_at = source
            .live
            .as_ref()
            .map_or(expires_at, |live| live.expires_at.min(expires_at));
        // Native bindings can have meaningful destructors. Never drop them under
        // the state lock; cancellation must remain able to acquire that lock.
        drop(retired);
        // Cleanup can block. Recheck the target before starting a new native read,
        // rather than reading after cancellation and merely discarding its data.
        let ready = {
            let state = self.state();
            self.validate_target(&state, &target.app, capability)
                .and_then(|_| self.check_deadline(deadline))
                .and_then(|_| {
                    if self.backend.stamp() != provider {
                        Err(Error::WrongProvider)
                    } else if self.clock.now() >= source_expires_at {
                        Err(Error::StaleObservation)
                    } else {
                        Ok(())
                    }
                })
        };
        if let Err(error) = ready {
            drop(source);
            drop(flight.finish());
            return Err(error);
        }
        let poll = || self.remaining(source_expires_at, deadline);
        let call = CallContext { poll: &poll };
        let bound_size = match pixels {
            Some(PixelRead::Bind(frame)) => Some((frame.size[0], frame.size[1])),
            _ => None,
        };
        let read_name = match (kind, pixels) {
            (ObservationKind::Semantic, _) => "observe",
            (_, Some(PixelRead::Bind(_))) => "bind",
            _ => "capture",
        };
        let received = provider_read(read_name, || match kind {
            ObservationKind::Semantic => self.backend.observe_scoped(
                target,
                query.unwrap(),
                scope,
                source.live.as_ref().map(|live| &live.native),
                &call,
            ),
            ObservationKind::Pixels => match pixels {
                Some(PixelRead::Crop(crop)) => self.backend.capture_foreground(target, crop, &call),
                Some(PixelRead::Bind(frame)) => {
                    self.backend.bind_foreground_pixels(target, frame, &call)
                }
                Some(PixelRead::FrameCheck) => self.backend.capture_for_frame(target, &call),
                None => self.backend.capture(target, &call),
            },
        })
        .and_then(|observed| {
            // Validate/drop rejected native replies outside the lock, while the
            // operation is still busy. Cleanup is part of this admission slot.
            if observed.target != *target {
                return Err(Error::TargetChanged);
            }
            match (kind, &observed.image) {
                (ObservationKind::Semantic, None) => {
                    validate_page(
                        query.unwrap(),
                        &observed.elements,
                        observed.discovery.as_ref(),
                        None,
                    )?;
                }
                (ObservationKind::Pixels, Some(image))
                    if bound_size.is_none()
                        && image.width > 0
                        && image.height > 0
                        && !image.png.is_empty()
                        && observed.elements.is_empty()
                        && observed.discovery.is_none() => {}
                (ObservationKind::Pixels, None)
                    if bound_size.is_some()
                        && observed.elements.is_empty()
                        && observed.discovery.is_none() => {}
                _ => return Err(Error::InvalidObservation),
            }
            let mut ids = std::collections::HashSet::new();
            if observed.elements.iter().any(|e| !ids.insert(e.id.0)) {
                return Err(Error::InvalidObservation);
            }
            Ok(observed)
        });
        drop(source);
        let observed = match received {
            Ok(observed) => observed,
            Err(error) => {
                let state = flight.finish();
                self.live_context(&state)?;
                self.check_deadline(deadline)?;
                return Err(error);
            }
        };
        let mut state = self.state();
        let invalidated = self
            .live_context(&state)
            .err()
            .or_else(|| self.check_deadline(deadline).err())
            .or_else(|| (self.backend.stamp() != provider).then_some(Error::WrongProvider))
            .or_else(|| (self.clock.now() >= source_expires_at).then_some(Error::StaleObservation))
            .or_else(|| {
                (observation_bytes(&state) + element_bytes(&observed.elements)
                    > MAX_OBSERVATION_BYTES)
                    .then(|| resource_limit("Observation metadata limit reached"))
            });
        if let Some(error) = invalidated {
            drop(state);
            drop(observed);
            // Do not release admission until native cleanup really returned.
            let state = flight.finish();
            self.live_context(&state)?;
            self.check_deadline(deadline)?;
            return Err(error);
        }
        let result = Observation {
            reference,
            target: target.clone(),
            elements: observed.elements.clone(),
            image: observed.image.clone(),
            kind,
            discovery: observed.discovery.clone(),
        };
        state.observations.push(LiveObservation {
            reference,
            provider,
            target: target.clone(),
            expires_at,
            elements: observed.elements,
            kind,
            image_size: bound_size.or_else(|| observed.image.as_ref().map(|i| (i.width, i.height))),
            query: query.cloned(),
            discovery: observed.discovery,
            native: observed.binding,
        });
        flight.finish_locked(&mut state);
        Ok(result)
    }

    /// Continue the original native traversal without refreshing its lifetime.
    /// Every returned page belongs to the same observation and element ID space.
    pub fn continue_observation_until(
        &self,
        target: &WindowTarget,
        reference: ObservationRef,
        deadline: Instant,
    ) -> Result<Observation, Error> {
        let deadline = self.bounded_deadline(Some(deadline));
        let (flight, mut live) = {
            let mut state = self.state();
            if state.busy {
                return Err(Error::Busy);
            }
            self.validate_target(&state, &target.app, Capability::Observe)?;
            self.check_deadline(deadline)?;
            let index = state
                .observations
                .iter()
                .position(|o| o.reference == reference)
                .ok_or(Error::StaleObservation)?;
            let live = &state.observations[index];
            if self.clock.now() >= live.expires_at {
                return Err(Error::StaleObservation);
            }
            if live.target != *target {
                return Err(Error::TargetChanged);
            }
            if live.provider != self.backend.stamp() {
                return Err(Error::WrongProvider);
            }
            if live.kind != ObservationKind::Semantic
                || !live.discovery.as_ref().is_some_and(|page| page.has_more)
            {
                return Err(Error::InvalidObservation);
            }
            let live = state.observations.swap_remove(index);
            state.busy = true;
            (Flight::new(&self.state), live)
        };
        let poll = || self.remaining(live.expires_at, deadline);
        let call = CallContext { poll: &poll };
        let received = call
            .remaining()
            .and_then(|_| {
                provider_read("continue", || {
                    self.backend
                        .continue_observation(target, &live.native, &call)
                })
            })
            .and_then(|page| {
                if page.target != *target {
                    return Err(Error::TargetChanged);
                }
                validate_page(
                    live.query.as_ref().expect("semantic query"),
                    &page.elements,
                    Some(&page.discovery),
                    Some((&live.elements, live.discovery.as_ref().unwrap().visited)),
                )?;
                Ok(page)
            });
        let page = match received {
            Ok(page) => page,
            Err(error) => {
                // Native progress may already have advanced. Never restore this
                // query after a failed continuation or automatically replay it.
                drop(live);
                let state = flight.finish();
                self.live_context(&state)?;
                self.check_deadline(deadline)?;
                return Err(error);
            }
        };
        let mut state = self.state();
        let invalidated = self
            .live_context(&state)
            .err()
            .or_else(|| self.check_deadline(deadline).err())
            .or_else(|| (self.backend.stamp() != live.provider).then_some(Error::WrongProvider))
            .or_else(|| (self.clock.now() >= live.expires_at).then_some(Error::StaleObservation))
            .or_else(|| {
                (observation_bytes(&state)
                    + element_bytes(&live.elements)
                    + element_bytes(&page.elements)
                    > MAX_OBSERVATION_BYTES)
                    .then(|| resource_limit("Observation metadata limit reached"))
            });
        if let Some(error) = invalidated {
            drop(state);
            drop(live);
            let state = flight.finish();
            self.live_context(&state)?;
            self.check_deadline(deadline)?;
            return Err(error);
        }
        let result = Observation {
            reference: live.reference,
            target: live.target.clone(),
            elements: page.elements.clone(),
            image: None,
            kind: ObservationKind::Semantic,
            discovery: Some(page.discovery.clone()),
        };
        live.elements.extend(page.elements);
        live.discovery = Some(page.discovery);
        state.observations.push(live);
        flight.finish_locked(&mut state);
        Ok(result)
    }

    fn bound_observation(
        &self,
        state: &State<B::Binding>,
        target: &WindowTarget,
        reference: ObservationRef,
        kind: ObservationKind,
    ) -> Result<usize, Error> {
        let index = state
            .observations
            .iter()
            .position(|o| o.reference == reference)
            .ok_or(Error::StaleObservation)?;
        let live = &state.observations[index];
        if self.clock.now() >= live.expires_at {
            return Err(Error::StaleObservation);
        }
        if live.target != *target {
            return Err(Error::TargetChanged);
        }
        if live.provider != self.backend.stamp() {
            return Err(Error::WrongProvider);
        }
        if live.kind != kind {
            return Err(Error::InvalidObservation);
        }
        Ok(index)
    }

    pub fn read_text_until(
        &self,
        target: &WindowTarget,
        reference: ObservationRef,
        request: TextRequest,
        deadline: Instant,
    ) -> Result<TextPage, Error> {
        if !(2..=16384).contains(&request.limit) {
            return Err(Error::InvalidObservation);
        }
        self.retained_read(
            target,
            reference,
            &[request.element],
            Capability::ReadText,
            deadline,
            |binding, call| {
                let reply = provider_read("readText", || {
                    self.backend.read_text(target, binding, request, call)
                })?;
                if reply.target != *target {
                    return Err(Error::TargetChanged);
                }
                validate_text_page(&reply.page, request)?;
                Ok(reply.page)
            },
        )
    }

    pub fn group_hints(
        &self,
        target: &WindowTarget,
        reference: ObservationRef,
        elements: [ElementId; 2],
        deadline: Instant,
    ) -> Result<Option<[String; 2]>, Error> {
        self.retained_read(
            target,
            reference,
            &elements,
            Capability::Observe,
            deadline,
            |binding, call| {
                provider_read("groupHints", || {
                    self.backend.group_hints(target, binding, elements, call)
                })
            },
        )
    }

    fn retained_read<T>(
        &self,
        target: &WindowTarget,
        reference: ObservationRef,
        elements: &[ElementId],
        capability: Capability,
        deadline: Instant,
        read: impl FnOnce(&B::Binding, &CallContext<'_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let deadline = self.bounded_deadline(Some(deadline));
        let (flight, live) = {
            let mut state = self.state();
            if state.busy {
                return Err(Error::Busy);
            }
            self.validate_target(&state, &target.app, capability)?;
            self.check_deadline(deadline)?;
            let index =
                self.bound_observation(&state, target, reference, ObservationKind::Semantic)?;
            if !elements.iter().all(|id| {
                state.observations[index]
                    .elements
                    .iter()
                    .any(|e| e.id == *id)
            }) {
                return Err(Error::ElementNotFound);
            }
            let live = state.observations.swap_remove(index);
            state.busy = true;
            (Flight::new(&self.state), live)
        };
        let mut held = HeldObservation {
            runtime: self,
            live: Some(live),
            preserve: false,
        };
        let live = held.live.as_ref().unwrap();
        let expires_at = live.expires_at;
        let poll = || self.remaining(expires_at, deadline);
        let result = poll()
            .and_then(|_| read(&live.native, &CallContext { poll: &poll }))
            .and_then(|reply| {
                poll()?;
                if self.backend.stamp() != live.provider {
                    return Err(Error::WrongProvider);
                }
                Ok(reply)
            });
        held.preserve = result.is_ok()
            || matches!(&result, Err(Error::UnsupportedCapability))
            || matches!(&result, Err(Error::NativeFailure { code, .. }) if code == "invalid_text_range");
        drop(held);
        let state = flight.finish();
        self.live_context(&state)?;
        self.check_deadline(deadline)?;
        result
    }

    /// Keep the stricter admission deadline on this credential only. A
    /// subsequent query cannot inherit it or reuse an older native object.
    pub fn bind_locator(
        &self,
        target: &WindowTarget,
        reference: ObservationRef,
        before: Option<Instant>,
        absent: Option<AbsentReceipt>,
    ) -> Result<(), Error> {
        let mut state = self.state();
        if state.busy {
            return Err(Error::Busy);
        }
        self.live_context(&state)?;
        let index = self.bound_observation(&state, target, reference, ObservationKind::Semantic)?;
        B::bind_locator(&mut state.observations[index].native, before, absent)
    }

    pub fn press(
        &self,
        target: &WindowTarget,
        reference: ObservationRef,
        element: ElementId,
    ) -> ActionReceipt {
        self.act(target, reference, Action::Press(element), None)
    }

    pub fn press_until(
        &self,
        target: &WindowTarget,
        reference: ObservationRef,
        element: ElementId,
        deadline: Instant,
    ) -> ActionReceipt {
        self.act(target, reference, Action::Press(element), Some(deadline))
    }

    pub fn click(
        &self,
        target: &WindowTarget,
        reference: ObservationRef,
        point: PixelPoint,
    ) -> ActionReceipt {
        self.act(
            target,
            reference,
            Action::Click(point, ClickOptions::default()),
            None,
        )
    }

    pub fn click_until(
        &self,
        target: &WindowTarget,
        reference: ObservationRef,
        point: PixelPoint,
        deadline: Instant,
    ) -> ActionReceipt {
        self.act(
            target,
            reference,
            Action::Click(point, ClickOptions::default()),
            Some(deadline),
        )
    }

    pub fn set_value_until(
        &self,
        target: &WindowTarget,
        reference: ObservationRef,
        element: ElementId,
        value: &str,
        deadline: Instant,
    ) -> ActionReceipt {
        self.act(
            target,
            reference,
            Action::SetValue(element, value),
            Some(deadline),
        )
    }
    pub fn show_menu_until(
        &self,
        target: &WindowTarget,
        reference: ObservationRef,
        element: ElementId,
        deadline: Instant,
    ) -> ActionReceipt {
        self.act(target, reference, Action::ShowMenu(element), Some(deadline))
    }

    pub fn select_option_until(
        &self,
        target: &WindowTarget,
        reference: ObservationRef,
        element: ElementId,
        option: &str,
        deadline: Instant,
    ) -> ActionReceipt {
        self.act(
            target,
            reference,
            Action::SelectOption(element, option),
            Some(deadline),
        )
    }

    pub fn type_text_at_until(
        &self,
        target: &WindowTarget,
        reference: ObservationRef,
        element: ElementId,
        text: &str,
        deadline: Instant,
    ) -> ActionReceipt {
        self.act(
            target,
            reference,
            Action::TypeText(element, text),
            Some(deadline),
        )
    }

    pub fn click_with_options_until(
        &self,
        target: &WindowTarget,
        reference: ObservationRef,
        point: PixelPoint,
        options: ClickOptions,
        deadline: Instant,
    ) -> ActionReceipt {
        self.act(
            target,
            reference,
            Action::Click(point, options),
            Some(deadline),
        )
    }

    pub fn pointer_until(
        &self,
        target: &WindowTarget,
        reference: ObservationRef,
        gesture: &PointerGesture,
        deadline: Instant,
    ) -> ActionReceipt {
        self.act(target, reference, Action::Pointer(gesture), Some(deadline))
    }

    pub fn scroll_at_until(
        &self,
        target: &WindowTarget,
        reference: ObservationRef,
        scroll: ScrollRequest,
        deadline: Instant,
    ) -> ActionReceipt {
        self.act(target, reference, Action::Scroll(scroll), Some(deadline))
    }

    /// Window-targeted input needs no semantic or pixel binding. Native input
    /// owns focus and the shared desktop through completion of the transaction.
    pub fn input_until(
        &self,
        target: &WindowTarget,
        input: &WindowInput,
        deadline: Instant,
    ) -> ActionReceipt {
        let deadline = self.bounded_deadline(Some(deadline));
        let prepared = (|| {
            let mut state = self.state();
            if state.busy {
                return Err(Error::Busy);
            }
            self.validate_target(&state, &target.app, input.capability())?;
            self.check_deadline(deadline)?;
            let provider = self.backend.stamp();
            let retired = take_observations(&mut state, |o| o.target == *target);
            state.busy = true;
            Ok((Flight::new(&self.state), provider, retired))
        })();
        let (flight, provider, retired) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return ActionReceipt::rejected(error),
        };
        drop(retired);
        let poll = || self.remaining(deadline.unwrap(), deadline);
        let call = CallContext { poll: &poll };
        let ready = call.remaining().and_then(|_| {
            if self.backend.stamp() == provider {
                Ok(())
            } else {
                Err(Error::WrongProvider)
            }
        });
        #[cfg(feature = "acceptance-trace")]
        let started = crate::acceptance_trace::now_us();
        let outcome = match ready {
            Ok(()) => self.backend.input(target, input, &call),
            Err(error) => ActionOutcome::rejected(error),
        };
        #[cfg(feature = "acceptance-trace")]
        crate::acceptance_trace::dispatch(
            started,
            input.capability().as_str(),
            Some(target),
            &outcome,
        );
        let state = flight.finish();
        let interruption = self
            .live_context(&state)
            .err()
            .or_else(|| self.check_deadline(deadline).err())
            .or_else(|| (self.backend.stamp() != provider).then_some(Error::WrongProvider));
        ActionReceipt::from_provider(outcome, interruption)
    }

    fn act(
        &self,
        target: &WindowTarget,
        reference: ObservationRef,
        action: Action<'_>,
        deadline: Option<Instant>,
    ) -> ActionReceipt {
        let deadline = self.bounded_deadline(deadline);
        let prepared = {
            let mut state = self.state();
            self.prepare_action(&mut state, target, reference, action, deadline)
        };
        let (flight, observation, retired) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return ActionReceipt::rejected(error),
        };
        drop(retired);
        let poll = || self.remaining(observation.expires_at, deadline);
        let call = CallContext { poll: &poll };
        let ready = call.remaining().and_then(|_| {
            if self.backend.stamp() == observation.provider {
                Ok(())
            } else {
                Err(Error::WrongProvider)
            }
        });
        #[cfg(feature = "acceptance-trace")]
        let started = crate::acceptance_trace::now_us();
        let outcome = match ready {
            Err(error) => ActionOutcome::rejected(error),
            Ok(_) => match action {
                Action::Pointer(gesture) => {
                    self.backend
                        .pointer_gesture(target, &observation.native, gesture, &call)
                }
                Action::Scroll(scroll) => {
                    self.backend
                        .scroll_at(target, &observation.native, scroll, &call)
                }
                Action::Press(element) => {
                    self.backend
                        .press(target, &observation.native, element, &call)
                }
                Action::SetValue(element, value) => {
                    self.backend
                        .set_value(target, &observation.native, element, value, &call)
                }
                Action::ShowMenu(element) => {
                    self.backend
                        .show_menu(target, &observation.native, element, &call)
                }
                Action::SelectOption(element, option) => {
                    self.backend
                        .select_option(target, &observation.native, element, option, &call)
                }
                Action::TypeText(element, text) => {
                    self.backend
                        .type_text_at(target, &observation.native, element, text, &call)
                }
                Action::Click(point, options) => self.backend.click_with_options(
                    target,
                    &observation.native,
                    point,
                    options,
                    &call,
                ),
            },
        };
        #[cfg(feature = "acceptance-trace")]
        crate::acceptance_trace::dispatch(
            started,
            action.requirements().0.as_str(),
            Some(target),
            &outcome,
        );
        let provider = observation.provider.clone();
        let expires_at = observation.expires_at;
        // Cleanup remains in the admission slot and outside the state lock.
        drop(observation);
        let state = flight.finish();
        let interruption = self
            .live_context(&state)
            .err()
            .or_else(|| self.check_deadline(deadline).err())
            .or_else(|| (self.backend.stamp() != provider).then_some(Error::WrongProvider))
            .or_else(|| (self.clock.now() >= expires_at).then_some(Error::TimedOut));
        ActionReceipt::from_provider(outcome, interruption)
    }

    fn prepare_action<'a>(
        &'a self,
        state: &mut State<B::Binding>,
        target: &WindowTarget,
        reference: ObservationRef,
        action: Action<'_>,
        deadline: Option<Instant>,
    ) -> Result<
        (
            Flight<'a, B::Binding>,
            LiveObservation<B::Binding>,
            Vec<LiveObservation<B::Binding>>,
        ),
        Error,
    > {
        if state.busy {
            return Err(Error::Busy);
        }
        let (capability, kind) = action.requirements();
        self.validate_target(state, &target.app, capability)?;
        if matches!(action, Action::Scroll(_)) && !self.backend.supports_scroll_anchor(kind) {
            return Err(Error::UnsupportedCapability);
        }
        if matches!(action, Action::TypeText(_, _)) && !self.backend.supports_type_text_target() {
            return Err(Error::UnsupportedCapability);
        }
        self.check_deadline(deadline)?;
        let index = state
            .observations
            .iter()
            .position(|o| o.reference == reference)
            .ok_or(Error::StaleObservation)?;
        let live = &state.observations[index];
        if live.reference != reference || self.clock.now() >= live.expires_at {
            return Err(Error::StaleObservation);
        }
        if live.target != *target {
            return Err(Error::TargetChanged);
        }
        if live.provider != self.backend.stamp() {
            return Err(Error::WrongProvider);
        }
        if live.kind != kind {
            return Err(Error::InvalidObservation);
        }
        match action {
            Action::Press(element) => {
                let found = live
                    .elements
                    .iter()
                    .find(|e| e.id == element)
                    .ok_or(Error::ElementNotFound)?;
                if !found.can_press {
                    return Err(Error::ElementNotPressable);
                }
            }
            Action::SetValue(element, _)
            | Action::ShowMenu(element)
            | Action::SelectOption(element, _) => {
                let expected = capability.as_str();
                let found = live
                    .elements
                    .iter()
                    .find(|e| e.id == element)
                    .ok_or(Error::ElementNotFound)?;
                if !found.actions.iter().any(|action| action == expected) {
                    return Err(Error::UnsupportedCapability);
                }
            }
            Action::TypeText(element, _) => {
                if !live
                    .elements
                    .iter()
                    .any(|candidate| candidate.id == element)
                {
                    return Err(Error::ElementNotFound);
                }
            }
            Action::Scroll(scroll) => match scroll.anchor {
                ScrollAnchor::Pixels(point) => validate_pixel_point(point, live.image_size)?,
                ScrollAnchor::Element(element) => {
                    if !live
                        .elements
                        .iter()
                        .any(|candidate| candidate.id == element)
                    {
                        return Err(Error::ElementNotFound);
                    }
                }
            },
            Action::Pointer(gesture) => {
                let points = gesture.points();
                if points.is_empty()
                    || points.len() > 256
                    || matches!(gesture, PointerGesture::Drag(_) if points.len() < 2)
                {
                    return Err(Error::InvalidPoint);
                }
                for point in points {
                    validate_pixel_point(*point, live.image_size)?;
                }
                if matches!(gesture, PointerGesture::Drag(_))
                    && points.iter().all(|p| *p == points[0])
                {
                    return Err(Error::InvalidPoint);
                }
            }
            Action::Click(point, options) => {
                if !(1..=2).contains(&options.count) {
                    return Err(Error::InvalidPoint);
                }
                validate_pixel_point(point, live.image_size)?;
            }
        }
        // Consume before dispatch. No outcome permits replay of this binding.
        let observation = state.observations.swap_remove(index);
        // An admitted action can change this window's semantics and pixels.
        // Other windows retain their independent, revalidated observations.
        let retired = take_observations(state, |o| o.target == *target);
        state.busy = true;
        Ok((Flight::new(&self.state), observation, retired))
    }

    /// Terminal for this context. Native providers observe cancellation through
    /// CallContext; busy remains held until the call and cleanup return.
    pub fn cancel(&self) -> Result<(), Error> {
        let retired = {
            let mut state = self.state();
            state.cancelled = true;
            std::mem::take(&mut state.observations)
        };
        drop(retired);
        self.backend.shutdown()
    }

    pub fn close(&self) -> Result<(), Error> {
        let retired = {
            let mut state = self.state();
            state.closed = true;
            std::mem::take(&mut state.observations)
        };
        drop(retired);
        self.backend.shutdown()
    }
}

fn normalized_instances(apps: Vec<AppInstance>) -> Result<Vec<AppInstance>, Error> {
    let mut unique = Vec::new();
    for app in apps {
        if !unique.contains(&app) {
            unique.push(app);
        }
    }
    validate_app_instances(&unique)?;
    Ok(unique)
}

fn validate_inventory(
    app: &AppInstance,
    inventory: WindowInventory,
) -> Result<WindowInventory, Error> {
    let windows = &inventory.windows;
    if windows.iter().any(|window| window.target.app != *app) {
        return Err(Error::WrongApp);
    }
    let report = &inventory.report;
    if !report.valid()
        || windows.len() != report.supported_count as usize
        || report.supported_count + report.excluded_count != report.candidate_count
        || windows.iter().enumerate().any(|(index, window)| {
            window.target.native_id == 0
                || window.target.generation == 0
                || window.title.len() > 4096
                || windows[..index]
                    .iter()
                    .any(|prior| prior.target.native_id == window.target.native_id)
        })
    {
        return Err(Error::BackendFailed(
            "Invalid or incomplete window inventory".into(),
        ));
    }
    Ok(inventory)
}

fn resource_limit(message: &str) -> Error {
    Error::NativeFailure {
        code: "resource_limit".into(),
        message: message.into(),
    }
}

fn validate_query(query: &ObserveQuery) -> Result<(), Error> {
    if !(1..=100).contains(&query.limit)
        || query
            .role
            .as_ref()
            .is_some_and(|role| role.is_empty() || role.chars().count() > 64)
        || query
            .text
            .as_ref()
            .is_some_and(|text| text.is_empty() || text.chars().count() > 256)
    {
        return Err(Error::NativeFailure {
            code: "invalid_query".into(),
            message: "Observe query exceeds its declared bounds".into(),
        });
    }
    Ok(())
}

fn validate_region(region: PixelRegion, image: (u32, u32)) -> Result<(), Error> {
    if ![region.x, region.y, region.width, region.height]
        .iter()
        .all(|v| v.is_finite())
        || region.x < 0.0
        || region.y < 0.0
        || region.width <= 0.0
        || region.height <= 0.0
        || region.x + region.width > image.0 as f64
        || region.y + region.height > image.1 as f64
    {
        return Err(Error::InvalidPoint);
    }
    Ok(())
}
fn validate_text_page(page: &TextPage, request: TextRequest) -> Result<(), Error> {
    let length = page.text.encode_utf16().count() as u64;
    let end = page.offset as u64 + length;
    if page.offset != request.offset
        || length > request.limit as u64
        || end > page.total_length as u64
        || (end < page.total_length as u64
            && (length == 0 || page.next_offset.map(u64::from) != Some(end)))
        || (end == page.total_length as u64 && page.next_offset.is_some())
    {
        return Err(Error::InvalidObservation);
    }
    Ok(())
}

/// Only a page boundary with a real continuation can be discharged by
/// exhausting that traversal. Native ownership and metadata gaps are sticky.
pub(crate) fn traversal_gap(reason: Option<&str>, more: bool) -> bool {
    reason.is_some_and(|reason| {
        !more
            || !matches!(
                reason,
                "page_limit"
                    | "page_byte_limit"
                    | "page_element_limit"
                    | "page_node_limit"
                    | "page_time_limit"
            )
    })
}

fn validate_page(
    query: &ObserveQuery,
    elements: &[Element],
    discovery: Option<&DiscoveryPage>,
    prior: Option<(&[Element], u32)>,
) -> Result<(), Error> {
    let page = discovery.ok_or(Error::InvalidObservation)?;
    let (previous, visited) = prior.unwrap_or((&[], 0));
    if elements.len() > query.limit as usize
        || page.visited < visited
        || page.visited < (previous.len() + elements.len()) as u32
        || (page.complete && (page.has_more || page.reason.is_some()))
        || (!page.complete && !page.has_more && page.reason.is_none())
        || page
            .reason
            .as_ref()
            .is_some_and(|reason| reason.is_empty() || reason.len() > 128)
    {
        return Err(Error::InvalidObservation);
    }
    if previous.len() + elements.len() > MAX_QUERY_ELEMENTS || page.visited > MAX_QUERY_VISITED {
        return Err(resource_limit(
            "Native discovery exceeds the query retention limit",
        ));
    }
    let mut ids: std::collections::HashSet<_> =
        previous.iter().map(|element| element.id.0).collect();
    if elements.iter().any(|element| !ids.insert(element.id.0)) {
        return Err(Error::InvalidObservation);
    }
    Ok(())
}

fn take_observations<B>(
    state: &mut State<B>,
    mut retire: impl FnMut(&LiveObservation<B>) -> bool,
) -> Vec<LiveObservation<B>> {
    let mut retired = Vec::new();
    let mut index = 0;
    while index < state.observations.len() {
        if retire(&state.observations[index]) {
            retired.push(state.observations.swap_remove(index));
        } else {
            index += 1;
        }
    }
    retired
}

fn element_bytes(elements: &[Element]) -> usize {
    elements
        .iter()
        .map(|element| {
            std::mem::size_of::<Element>()
                + element.label.len()
                + element.role.len()
                + element.name.as_ref().map_or(0, String::len)
                + element.value.as_ref().map_or(0, String::len)
                + element.actions.iter().map(String::len).sum::<usize>()
        })
        .sum()
}

fn observation_bytes<B>(state: &State<B>) -> usize {
    state
        .observations
        .iter()
        .map(|observation| element_bytes(&observation.elements))
        .sum()
}

#[derive(Clone, Copy)]
enum Action<'a> {
    Press(ElementId),
    SetValue(ElementId, &'a str),
    ShowMenu(ElementId),
    SelectOption(ElementId, &'a str),
    TypeText(ElementId, &'a str),
    Click(PixelPoint, ClickOptions),
    Pointer(&'a PointerGesture),
    Scroll(ScrollRequest),
}

impl Action<'_> {
    fn requirements(self) -> (Capability, ObservationKind) {
        match self {
            Action::Pointer(gesture) => (gesture.capability(), ObservationKind::Pixels),
            Action::Press(_) => (Capability::Press, ObservationKind::Semantic),
            Action::Click(_, _) => (Capability::Click, ObservationKind::Pixels),
            Action::SetValue(_, _) => (Capability::SetValue, ObservationKind::Semantic),
            Action::ShowMenu(_) => (Capability::ShowMenu, ObservationKind::Semantic),
            Action::SelectOption(_, _) => (Capability::SelectOption, ObservationKind::Semantic),
            Action::TypeText(_, _) => (Capability::TypeText, ObservationKind::Semantic),
            Action::Scroll(scroll) => (Capability::Scroll, scroll.anchor.kind()),
        }
    }
}

fn validate_pixel_point(point: PixelPoint, image_size: Option<(u32, u32)>) -> Result<(), Error> {
    let (width, height) = image_size.ok_or(Error::InvalidObservation)?;
    if !point.x.is_finite()
        || !point.y.is_finite()
        || point.x < 0.0
        || point.y < 0.0
        || point.x >= width as f64
        || point.y >= height as f64
    {
        return Err(Error::InvalidPoint);
    }
    Ok(())
}

/// Releases admission on every return path. A panicking backend closes the
/// context rather than permitting reuse of potentially inconsistent native state.
struct Flight<'a, B> {
    state: &'a Mutex<State<B>>,
    completed: bool,
}
impl<'a, B> Flight<'a, B> {
    fn new(state: &'a Mutex<State<B>>) -> Self {
        Self {
            state,
            completed: false,
        }
    }
    fn finish_locked(mut self, state: &mut State<B>) {
        state.busy = false;
        self.completed = true;
    }
    fn finish(mut self) -> MutexGuard<'a, State<B>> {
        let mut state = self.state.lock().expect("execution state poisoned");
        state.busy = false;
        self.completed = true;
        state
    }
}
impl<B> Drop for Flight<'_, B> {
    fn drop(&mut self) {
        if !self.completed {
            let retired = {
                let mut state = self.state.lock().expect("execution state poisoned");
                state.closed = true;
                state.busy = false;
                std::mem::take(&mut state.observations)
            };
            drop(retired);
        }
    }
}
