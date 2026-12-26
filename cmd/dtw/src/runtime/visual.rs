//! Read-only geometry for a single published semantic page and window. Taking
//! the two bindings out of State keeps native work outside the runtime lock.
use super::*;

fn contained(inner: [f64; 4], outer: [f64; 4]) -> bool {
    [inner, outer].iter().all(|rect| {
        rect.iter().all(|v| v.is_finite())
            && (0..2).all(|axis| {
                let end = rect[axis] + rect[axis + 2];
                end.is_finite() && end > rect[axis]
            })
    }) && (0..2).all(|axis| {
        inner[axis] >= outer[axis] && inner[axis] + inner[axis + 2] <= outer[axis] + outer[axis + 2]
    })
}

impl<B: Backend, C: Clock> Runtime<B, C> {
    pub fn visual_sample_until(
        &self,
        target: &WindowTarget,
        semantic: Option<ObservationRef>,
        pixels: Option<ObservationRef>,
        elements: &[ElementId],
        deadline: Instant,
    ) -> Result<VisualSample, Error> {
        if elements.len() > 80
            || (semantic.is_none() && !elements.is_empty())
            || elements
                .iter()
                .enumerate()
                .any(|(i, id)| elements[..i].contains(id))
        {
            return Err(Error::InvalidObservation);
        }
        let deadline = self.bounded_deadline(Some(deadline));
        let (flight, provider, held) = {
            let mut state = self.state();
            if state.busy {
                return Err(Error::Busy);
            }
            self.validate_target(&state, &target.app, Capability::Capture)?;
            self.check_deadline(deadline)?;
            if let Some(reference) = semantic {
                self.validate_target(&state, &target.app, Capability::Observe)?;
                let index =
                    self.bound_observation(&state, target, reference, ObservationKind::Semantic)?;
                let observation = &state.observations[index];
                if elements
                    .iter()
                    .any(|&id| !observation.elements.iter().any(|e| e.id == id))
                {
                    return Err(Error::ElementNotFound);
                }
            }
            if let Some(reference) = pixels {
                self.bound_observation(&state, target, reference, ObservationKind::Pixels)?;
            }
            let held = take_observations(&mut state, |o| {
                Some(o.reference) == semantic || Some(o.reference) == pixels
            });
            state.busy = true;
            (Flight::new(&self.state), self.backend.stamp(), held)
        };
        let held: Vec<_> = held
            .into_iter()
            .map(|live| HeldObservation {
                runtime: self,
                live: Some(live),
                preserve: true,
            })
            .collect();
        let until = held
            .iter()
            .filter_map(|o| o.live.as_ref().map(|live| live.expires_at))
            .min()
            .unwrap_or(deadline.expect("bounded visual read"));
        let poll = || self.remaining(until, deadline);
        let binding = |kind| {
            held.iter()
                .filter_map(|o| o.live.as_ref())
                .find(|live| live.kind == kind)
                .map(|live| &live.native)
        };
        let result = poll()
            .and_then(|_| {
                provider_read("visualSample", || {
                    self.backend.visual_sample(
                        target,
                        binding(ObservationKind::Semantic),
                        binding(ObservationKind::Pixels),
                        elements,
                        &CallContext { poll: &poll },
                    )
                })
            })
            .and_then(|sample| {
                let surface = &sample.surface;
                if surface.target != *target {
                    return Err(Error::TargetChanged);
                }
                if surface.display_id == 0
                    || surface.display_pixels.contains(&0)
                    || !contained(surface.bounds, surface.display_bounds)
                    || sample.regions.len() > elements.len()
                    || sample.regions.iter().enumerate().any(|(i, (id, rect))| {
                        !elements.contains(id)
                            || sample.regions[..i].iter().any(|(prior, _)| prior == id)
                            || !contained(*rect, surface.bounds)
                    })
                {
                    return Err(Error::InvalidObservation);
                }
                poll()?;
                Ok(sample)
            });
        drop(held);
        let state = flight.finish();
        self.live_context(&state)?;
        self.check_deadline(deadline)?;
        if self.backend.stamp() != provider {
            return Err(Error::WrongProvider);
        }
        result
    }
}
