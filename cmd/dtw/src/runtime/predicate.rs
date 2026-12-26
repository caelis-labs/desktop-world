//! A private semantic sample for appeared. It cannot publish an object, refresh
//! a credential, or replace the action's existing binding on the same window.
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReceiptPhase {
    Before,
    After,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Presence {
    Absent,
    Unique,
    Multiple,
    Incomplete,
}

impl<B: Backend, C: Clock> Runtime<B, C> {
    pub fn provider_stamp(&self) -> ProviderStamp {
        self.backend.stamp()
    }

    pub fn sample_presence(
        &self,
        target: &WindowTarget,
        phase: ReceiptPhase,
        role: &str,
        name: &str,
        until: Instant,
        deadline: Instant,
    ) -> Result<Presence, Error> {
        let query = ObserveQuery {
            role: Some(role.into()),
            text: None,
            limit: 80,
        };
        validate_query(&query)?;
        let deadline = self.bounded_deadline(Some(deadline));
        let (flight, provider) = {
            let mut state = self.state();
            if state.busy {
                return Err(Error::Busy);
            }
            self.validate_target(&state, &target.app, Capability::Observe)?;
            self.check_deadline(deadline)?;
            let provider = self.backend.stamp();
            state.busy = true;
            (Flight::new(&self.state), provider)
        };
        let sample = (|| {
            let poll = || self.remaining(deadline.unwrap(), deadline);
            let call = CallContext { poll: &poll };
            call.remaining()?;
            let scope = match phase {
                ReceiptPhase::Before => ObserveScope::NamedWindow,
                ReceiptPhase::After => ObserveScope::PressedWindow,
            };
            let mut page = provider_read("predicate", || {
                self.backend
                    .observe_scoped(target, &query, scope, None, &call)
            })?;
            if page.target != *target || page.image.is_some() {
                return Err(Error::InvalidObservation);
            }
            let mut prior = Vec::new();
            let mut visited = None;
            let mut count = 0;
            let mut gap = false;
            for _ in 0..128 {
                validate_page(
                    &query,
                    &page.elements,
                    page.discovery.as_ref(),
                    visited.map(|n| (prior.as_slice(), n)),
                )?;
                if element_bytes(&prior).saturating_add(element_bytes(&page.elements))
                    > MAX_OBSERVATION_BYTES
                {
                    return Ok(Presence::Incomplete);
                }
                let evidence = page.discovery.as_ref().ok_or(Error::InvalidObservation)?;
                // Only a page boundary can be discharged by the next page.
                // A later complete page cannot repair a native read gap.
                gap |= traversal_gap(evidence.reason.as_deref(), evidence.has_more);
                for element in &page.elements {
                    if element.role != role {
                        continue;
                    }
                    if element.name_incomplete {
                        gap = true;
                    } else if element.name.as_deref() == Some(name) {
                        count += 1;
                    }
                }
                if count > 1 {
                    return Ok(Presence::Multiple);
                }
                if !evidence.has_more {
                    return Ok(if gap || !evidence.complete {
                        Presence::Incomplete
                    } else if count == 1 {
                        Presence::Unique
                    } else {
                        Presence::Absent
                    });
                }
                if self.clock.now() >= until {
                    break;
                }
                call.remaining()?;
                if self.backend.stamp() != provider {
                    return Err(Error::WrongProvider);
                }
                prior.append(&mut page.elements);
                visited = Some(evidence.visited);
                let next = provider_read("predicateNext", || {
                    self.backend
                        .continue_observation(target, &page.binding, &call)
                })?;
                if next.target != *target {
                    return Err(Error::TargetChanged);
                }
                page.elements = next.elements;
                page.discovery = Some(next.discovery);
            }
            Ok(Presence::Incomplete)
        })();
        // The disposable binding has already dropped, outside the state lock.
        let state = flight.finish();
        self.live_context(&state)?;
        self.check_deadline(deadline)?;
        if self.backend.stamp() != provider {
            return Err(Error::WrongProvider);
        }
        sample
    }
}
