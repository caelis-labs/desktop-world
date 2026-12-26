//! Explicit frame matching is independent of the legacy pixel route. This
//! implementation admits one unobscured native surface on a single display.
use super::*;

const MAX_BOXES: usize = 32;
const MAX_REGION_BYTES: usize = 4096;
const PATCH_RADIUS: u32 = 16;

pub(super) struct Frame {
    token: String,
    published: bool,
    window: String,
    provider: ProviderStamp,
    surface: VisualSurface,
    pixels: ObservationRef,
}

impl Frame {
    pub(super) fn matches(&self, rows: &[Value], coverage: &Value) -> bool {
        let mut visible = rows.iter().filter(|row| row["visible"] == true);
        matches!(visible.next(), Some(row) if row["window_ref"] == self.window
            && bounds(row) == Some(self.surface.bounds))
            && visible.next().is_none()
            && coverage["complete_within_scope"] == true
            && coverage["windows_truncated"] != true
    }
}

impl SceneState {
    pub(in crate::app_protocol) fn invalidate_frame(&mut self) {
        self.frame = None;
    }

    // A semantic locator can observe a move or overlay without publishing
    // a new scene. Returning to the original geometry cannot undo that read.
    pub(in crate::app_protocol) fn check_frame_inventory(
        &mut self,
        rows: &[Value],
        coverage: &Value,
    ) {
        if self
            .frame
            .as_ref()
            .is_some_and(|f| !f.matches(rows, coverage))
        {
            self.invalidate_frame();
        }
    }

    // Never allow a JS intermediate result or an earlier image in the same
    // execution to grant a match. Only the returned PNG can publish a token.
    pub(in crate::app_protocol) fn publish_frame(&mut self, image: Option<&mut Value>) {
        if let Some(frame) = self.frame.as_mut() {
            if image
                .as_deref()
                .is_some_and(|info| info["frame"] == frame.token)
            {
                frame.published = true;
                return;
            }
            if !frame.published {
                self.frame = None;
            }
        }
        // A later operation can retire a pending token even when the user
        // explicitly requested the PNG. Do not advertise the retired match.
        if let Some(info) = image.and_then(Value::as_object_mut) {
            if info.remove("frame").is_some() {
                info.remove("hit_regions");
                info.remove("regions_omitted");
                info.insert("alignment".into(), json!("unknown"));
            }
        }
    }
}

pub(super) struct Before {
    window: String,
    provider: ProviderStamp,
    semantic: ObservationRef,
    candidates: Vec<(ElementId, String)>,
    sample: VisualSample,
}

fn stale() -> wire::WireError {
    error("stale_scene", "The published image, surface or requested patch could not be confirmed. Inspect a fresh capture before input")
}

fn visual_error(reason: &Error) -> wire::WireError {
    let failure = wire::core_error(reason);
    if terminal_read_error(&failure.code) {
        failure
    } else {
        stale()
    }
}

impl<B: Backend + 'static> Coordinator<B> {
    pub(super) fn visual_before(
        &self,
        visible: &[Value],
        coverage: &Value,
        nodes: &[Value],
        deadline: Instant,
    ) -> Result<Before, Error> {
        if self.runtime.uses_foreground_capture() {
            return Err(Error::UnsupportedCapability);
        }
        let [row] = visible else {
            return Err(Error::UnsupportedCapability);
        };
        if coverage["complete_within_scope"] != true || coverage["windows_truncated"] == true {
            return Err(Error::StaleObservation);
        }
        let provider = self.runtime.provider_stamp();
        let window = row["window_ref"].as_str().ok_or(Error::StaleObservation)?;
        let (target, semantic, candidates) = {
            let state = self.state.lock().unwrap();
            let target = state.windows.get(window).ok_or(Error::StaleObservation)?;
            let node = nodes.first().ok_or(Error::StaleObservation)?;
            let observation = state
                .observations
                .iter()
                .find(|o| {
                    o.public == node["observation_ref"]
                        && o.window_ref == window
                        && o.kind == ObservationKind::Semantic
                        && !o.retired
                })
                .ok_or(Error::StaleObservation)?;
            let mut candidates = Vec::new();
            for node in nodes {
                if node["window_ref"] != window || node["observation_ref"] != observation.public {
                    return Err(Error::StaleObservation);
                }
                // Restrict the first adapter to named native buttons. Fields
                // and static text can contain private content.
                let expected = &node["expected"];
                if expected["role"] != "button"
                    || expected["name_incomplete"] == true
                    || expected["name"].as_str().is_none_or(str::is_empty)
                {
                    continue;
                }
                let key = node["element_ref"]
                    .as_str()
                    .ok_or(Error::StaleObservation)?;
                let element = observation
                    .elements
                    .get(key)
                    .ok_or(Error::StaleObservation)?;
                let handle = node["id"].as_str().ok_or(Error::StaleObservation)?;
                candidates.push((*element, handle.to_owned()));
            }
            (target.clone(), observation.core, candidates)
        };
        let ids: Vec<_> = candidates.iter().map(|(id, _)| *id).collect();
        let sample =
            self.runtime
                .visual_sample_until(&target, Some(semantic), None, &ids, deadline)?;
        if Some(sample.surface.bounds) != bounds(row) {
            return Err(Error::StaleObservation);
        }
        Ok(Before {
            window: window.into(),
            provider,
            semantic,
            candidates,
            sample,
        })
    }

    fn pixel_binding(
        &self,
        raster: &Raster,
        window: &str,
        surface: &VisualSurface,
    ) -> Result<ObservationRef, Error> {
        let [layer] = raster.layers.as_slice() else {
            return Err(Error::StaleObservation);
        };
        if raster.masked
            || raster.foreground_frame.is_some()
            || layer.window != window
            || layer.instance != surface.target.app
            || layer.bounds != surface.bounds
            || raster.bounds != surface.bounds
        {
            return Err(Error::StaleObservation);
        }
        let state = self.state.lock().unwrap();
        if state.windows.get(window) != Some(&surface.target) {
            return Err(Error::TargetChanged);
        }
        state
            .observations
            .iter()
            .find(|o| {
                !o.retired
                    && o.window_ref == window
                    && o.kind == ObservationKind::Pixels
                    && o.public == layer.pixels.observation
            })
            .map(|o| o.core)
            .ok_or(Error::StaleObservation)
    }

    pub(super) fn visual_after(
        &self,
        before: Result<Before, Error>,
        raster: &Raster,
        info: &mut Value,
        deadline: Instant,
    ) -> Result<Frame, Error> {
        let before = before?;
        let pixels = self.pixel_binding(raster, &before.window, &before.sample.surface)?;
        let ids: Vec<_> = before.candidates.iter().map(|(id, _)| *id).collect();
        let after = self.runtime.visual_sample_until(
            &before.sample.surface.target,
            Some(before.semantic),
            Some(pixels),
            &ids,
            deadline,
        )?;
        if before.provider != self.runtime.provider_stamp() || before.sample != after {
            return Err(Error::StaleObservation);
        }
        let token = reference("f")?;
        let regions = raster.hit_regions(&before.candidates, &after.regions);
        info["alignment"] = json!("validated");
        info["regions_omitted"] = json!(before.candidates.len() - regions.len());
        info["hit_regions"] = Value::Array(regions);
        info["frame"] = json!(token);
        Ok(Frame {
            token,
            published: false,
            window: before.window,
            provider: before.provider,
            surface: after.surface,
            pixels,
        })
    }

    pub(super) fn scene_frame_click(
        &self,
        id: &str,
        args: &Value,
        frame: Option<Frame>,
        deadline: Instant,
    ) -> Result<(Value, NewWindowBaseline), wire::WireError> {
        let frame = frame
            .filter(|f| {
                f.published
                    && args["frame"] == f.token
                    && self.runtime.provider_stamp() == f.provider
                    && self.runtime.retains_observation(f.pixels)
            })
            .ok_or_else(stale)?;
        let previous = self
            .state
            .lock()
            .unwrap()
            .scene
            .raster
            .take()
            .ok_or_else(stale)?;
        if self
            .pixel_binding(&previous, &frame.window, &frame.surface)
            .map_err(|e| visual_error(&e))?
            != frame.pixels
        {
            return Err(stale());
        }
        let fraction = args["unit"] == "fraction";
        let center = previous.image_pixel(args, fraction)?;
        if previous.opaque_pixel(center).is_none() {
            return Err(stale());
        }
        let checked_inventory = || {
            let inventory = self.scene_atomic(id, "windows", json!({}), deadline);
            if let Some(e) = inventory.completed.error {
                return Err(if terminal_read_error(&e.code) {
                    e
                } else {
                    stale()
                });
            }
            let value = inventory.completed.value.ok_or_else(stale)?;
            let rows: Vec<_> = value["windows"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|row| row["visible"] == true)
                .cloned()
                .collect();
            if !frame.matches(&rows, &value["coverage"]) {
                return Err(stale());
            }
            let baseline = self.scene_baseline_from_rows(
                &frame.surface.target.app,
                value["windows"].as_array().ok_or_else(stale)?,
            );
            Ok((rows, baseline))
        };
        let (rows, _) = checked_inventory()?;
        let check = |pixels| {
            let sample = self
                .runtime
                .visual_sample_until(&frame.surface.target, None, pixels, &[], deadline)
                .map_err(|e| visual_error(&e))?;
            if sample.surface != frame.surface || self.runtime.provider_stamp() != frame.provider {
                return Err(stale());
            }
            Ok(())
        };
        check(Some(frame.pixels))?;
        // On a fast provider the private capture can take less than a
        // display refresh. Require distinct samples even there. No payload
        // is admitted while waiting or when the stack changes.
        crate::runtime::probe_delay(
            Duration::from_millis(80).min(deadline.saturating_duration_since(Instant::now())),
        );
        self.check_execution_wait(id, deadline)
            .map_err(|e| visual_error(&e))?;
        // Explicit matching never prepares focus, changes crop, admits a new
        // overlay, or retries after an inconclusive private refresh.
        let mut fresh = self
            .scene_capture(id, &rows, None, CaptureIntent::FrameCheck, None, deadline)
            .map_err(|e| {
                let code = e["code"].as_str().unwrap_or("");
                if terminal_read_error(code) {
                    wire::WireError {
                        code: code.into(),
                        message: e["message"]
                            .as_str()
                            .unwrap_or("Frame refresh failed")
                            .into(),
                        details: e.get("details").cloned(),
                    }
                } else {
                    stale()
                }
            })?;
        let pixels = self
            .pixel_binding(&fresh, &frame.window, &frame.surface)
            .map_err(|e| visual_error(&e))?;
        fresh.set_image(
            self.state.lock().unwrap().scene.capture_options.region,
            MAX_IMAGE_DIMENSION,
        );
        if !previous.same_projection(&fresh)
            || (args["guard"] == "unchanged_patch" && !previous.unchanged_patch(&fresh, center))
        {
            return Err(stale());
        }
        let mapped = fresh.frame_point(center).ok_or_else(stale)?;
        // A new sibling or a locked desktop during the private capture
        // invalidates the match. Reuse this checked inventory for post-action
        // reporting. No best-effort window read after the final stack proof.
        let (_, baseline) = checked_inventory()?;
        check(Some(pixels))?;
        let mut state = self.state.lock().unwrap();
        state.scene.raster = Some(previous);
        state.scene.pixels = true;
        Ok((mapped, baseline))
    }
}

impl Raster {
    fn same_projection(&self, fresh: &Self) -> bool {
        matches!((self.layers.as_slice(), fresh.layers.as_slice()), ([a], [b]) if
            !self.masked && !fresh.masked && self.foreground_frame.is_none() && fresh.foreground_frame.is_none()
            && a.instance == b.instance && a.window == b.window && a.bounds == b.bounds
            && a.pixels.width == b.pixels.width && a.pixels.height == b.pixels.height
            && self.bounds == fresh.bounds && self.transform() == fresh.transform())
    }

    // Only pixel lookup rounds down. Retain the PNG sample's continuous
    // position in the source image for the native window transform.
    fn frame_point(&self, [x, y]: [u32; 2]) -> Option<Value> {
        self.opaque_pixel([x, y])?;
        let layer = self.layers.first()?;
        let transform = self.transform();
        let point = layer.sample_point(transform.sample_axis(0, x), transform.sample_axis(1, y));
        Some(
            json!({"window_ref":layer.window,"observation_ref":layer.pixels.observation,
            "x":point.x,"y":point.y}),
        )
    }

    // With exactly one layer, an opaque sample is byte-for-byte the emitted
    // RGBA pixel. Never compare hidden source pixels or composited guesses.
    fn opaque_pixel(&self, [x, y]: [u32; 2]) -> Option<&[u8]> {
        let [layer] = self.layers.as_slice() else {
            return None;
        };
        if self.masked || x >= self.width || y >= self.height || self.foreground_frame.is_some() {
            return None;
        }
        let transform = self.transform();
        let sx = transform.sample_axis(0, x);
        let sy = transform.sample_axis(1, y);
        if !contains_point(layer.bounds, [sx, sy]) {
            return None;
        }
        let rgba = layer.sample(sx, sy)?;
        (rgba[3] == 255).then_some(rgba)
    }

    fn unchanged_patch(&self, fresh: &Self, [x, y]: [u32; 2]) -> bool {
        if !self.same_projection(fresh)
            || x < PATCH_RADIUS
            || y < PATCH_RADIUS
            || x.saturating_add(PATCH_RADIUS) > self.width
            || y.saturating_add(PATCH_RADIUS) > self.height
        {
            return false;
        }
        (y - PATCH_RADIUS..y + PATCH_RADIUS).all(|row| {
            (x - PATCH_RADIUS..x + PATCH_RADIUS).all(|col| {
                self.opaque_pixel([col, row])
                    .is_some_and(|pixel| fresh.opaque_pixel([col, row]) == Some(pixel))
            })
        })
    }

    fn projected_rect(&self, rect: [f64; 4]) -> Option<[u32; 4]> {
        if !contains_bounds(self.area, rect) {
            return None;
        }
        let transform = self.transform();
        // Count pixel centers strictly below each edge. This uses the same
        // floating-point operations as rendering at fractional crop edges.
        let edge = |axis: usize, bound: f64| {
            let (mut low, mut high) = (0, transform.size[axis]);
            while low < high {
                let middle = (low + high) / 2;
                if transform.sample_axis(axis, middle) < bound {
                    low = middle + 1;
                } else {
                    high = middle;
                }
            }
            low
        };
        let (left, top) = (edge(0, rect[0]), edge(1, rect[1]));
        let (right, bottom) = (edge(0, rect[0] + rect[2]), edge(1, rect[1] + rect[3]));
        if left >= right
            || top >= bottom
            || !(top..bottom).all(|y| (left..right).all(|x| self.opaque_pixel([x, y]).is_some()))
        {
            return None;
        }
        Some([left, top, right - left, bottom - top])
    }

    fn hit_regions(
        &self,
        candidates: &[(ElementId, String)],
        regions: &[(ElementId, [f64; 4])],
    ) -> Vec<Value> {
        let mut output = Vec::new();
        let mut bytes = 2;
        for (id, target) in candidates {
            let Some((_, rect)) = regions.iter().find(|(key, _)| key == id) else {
                continue;
            };
            if regions
                .iter()
                .any(|(other, bounds)| id != other && intersects_bounds(*bounds, *rect))
            {
                continue;
            }
            let Some(rect) = self.projected_rect(*rect) else {
                continue;
            };
            let entry = json!({"target":target, "rect":rect});
            bytes += entry.to_string().len() + usize::from(!output.is_empty());
            if bytes > MAX_REGION_BYTES {
                break;
            }
            output.push(entry);
            if output.len() == MAX_BOXES {
                break;
            }
        }
        output
    }
}

impl Layer {
    fn sample_point(&self, x: f64, y: f64) -> PixelPoint {
        PixelPoint {
            x: (x - self.bounds[0]) / self.bounds[2] * f64::from(self.pixels.width),
            y: (y - self.bounds[1]) / self.bounds[3] * f64::from(self.pixels.height),
        }
    }

    pub(super) fn sample(&self, x: f64, y: f64) -> Option<&[u8]> {
        let point = self.sample_point(x, y);
        let (px, py) = (point.x as usize, point.y as usize);
        if px >= self.pixels.width as usize || py >= self.pixels.height as usize {
            return None;
        }
        let offset = (py * self.pixels.width as usize + px) * 4;
        self.pixels.rgba.get(offset..offset + 4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(width: u32, height: u32) -> Raster {
        let mut rgba = Vec::new();
        for y in 0..height {
            for x in 0..width {
                rgba.extend([x as u8, y as u8, (x ^ y) as u8, 255]);
            }
        }
        let layer = Layer {
            instance: AppInstance {
                identity: AppIdentity("example".into()),
                pid: 5,
                generation: 9,
            },
            window: "owner".into(),
            bounds: [-10., 20., width.into(), height.into()],
            pixels: LayerPixels {
                observation: "image".into(),
                width,
                height,
                rgba,
            },
        };
        let mut raster = Raster::new(vec![layer], None).unwrap();
        raster.width = width;
        raster.height = height;
        raster
    }

    #[test]
    fn exact_patch_requires_all_1024_pixels_and_excludes_every_neighbor() {
        let original = fixture(48, 48);
        let mut latest = fixture(48, 48);
        for [x, y] in [[15, 16], [16, 15], [33, 32], [32, 33]] {
            assert!(!original.unchanged_patch(&latest, [x, y]));
        }
        assert!(original.unchanged_patch(&latest, [16, 16]));
        assert!(original.unchanged_patch(&latest, [32, 32]));
        for y in 0..48 {
            for x in 0..48 {
                let index = (y * 48 + x) * 4;
                latest.layers[0].pixels.rgba[index] ^= 1;
                assert_eq!(
                    original.unchanged_patch(&latest, [24, 24]),
                    !(8..40).contains(&x) || !(8..40).contains(&y)
                );
                latest.layers[0].pixels.rgba[index] ^= 1;
            }
        }
        latest.masked = true;
        assert!(!original.unchanged_patch(&latest, [24, 24]));
        latest.masked = false;
        latest.area[0] += 0.001;
        assert!(!original.unchanged_patch(&latest, [24, 24]));
        let mut transparent = fixture(48, 48);
        transparent.layers[0].pixels.rgba[(8 * 48 + 8) * 4 + 3] = 0;
        assert!(!transparent.unchanged_patch(&transparent, [24, 24]));
    }

    #[test]
    fn frame_click_maps_the_sample_center_even_when_the_native_image_is_scaled_down() {
        let mut raster = fixture(1600, 800);
        raster.bounds = [0., 0., 3200., 1600.];
        raster.layers[0].bounds = raster.bounds;
        raster.set_image(None, MAX_IMAGE_DIMENSION);
        let args = json!({"x":416,"y":225});
        let pixel = raster.image_pixel(&args, false).unwrap();
        let point = raster.frame_point(pixel).unwrap();
        // Project the continuous image point back to the native window.
        assert_eq!(point["x"].as_f64().unwrap() * 2., 833.);
        assert_eq!(point["y"].as_f64().unwrap() * 2., 451.);
        // Existing, unframed inputs retain their discrete mapping.
        let legacy = raster.point(&args, false).unwrap();
        assert_eq!(legacy["x"], 416.);
        assert_eq!(legacy["y"], 225.);
        raster.layers[0].pixels.rgba[(225 * 1600 + 416) * 4 + 3] = 0;
        assert!(raster.frame_point(pixel).is_none());
    }

    #[test]
    fn fractional_crops_and_negative_origins_match_png_and_independent_pixel_centers() {
        let mut raster = fixture(119, 73);
        for scale in [25, 43, 77, 131, 249] {
            raster.set_image(Some([0.035, 0.125, 0.76, 0.74]), scale);
            let encoded = raster.encode().unwrap();
            let png = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap();
            let (width, height, rgba) = decode(&png).unwrap();
            let rect = [-3.2, 36.2, 41.1, 11.3];
            let [left, top, w, h] = raster.projected_rect(rect).unwrap();
            for y in 0..height {
                for x in 0..width {
                    let index = (y * width + x) as usize * 4;
                    let pixel = raster.opaque_pixel([x, y]).unwrap();
                    assert_eq!(&rgba[index..index + 4], pixel);
                    let px = 119. * (0.035 + (f64::from(x) + 0.5) * 0.76 / f64::from(width));
                    let py = 73. * (0.125 + (f64::from(y) + 0.5) * 0.74 / f64::from(height));
                    assert_eq!([pixel[0], pixel[1]], [px as u8, py as u8]);
                    let point = raster.frame_point([x, y]).unwrap();
                    assert!((point["x"].as_f64().unwrap() - px).abs() < 1e-10);
                    assert!((point["y"].as_f64().unwrap() - py).abs() < 1e-10);
                    assert_eq!(
                        (left..left + w).contains(&x) && (top..top + h).contains(&y),
                        contains_point(rect, [px - 10., py + 20.])
                    );
                }
            }
            assert!(raster.projected_rect([-10., 36., 18., 10.]).is_none());
        }
        let transform = ImageTransform {
            source: [100., 50., 1600., 900.],
            size: [800, 450],
        };
        assert_eq!(
            [transform.sample_axis(0, 416), transform.sample_axis(1, 225)],
            [933., 501.]
        );
    }

    #[test]
    fn whole_boxes_only_with_disjoint_geometry_and_bounded_output() {
        let mut raster = fixture(80, 40);
        let mut labels: Vec<_> = (0..80)
            .map(|i| (ElementId(i), format!("w1.e{i}")))
            .collect();
        let mut regions: Vec<_> = (0..80)
            .map(|i| (ElementId(i), [i as f64 - 10., 20., 1., 40.]))
            .collect();
        let hits = raster.hit_regions(&labels, &regions);
        assert_eq!(hits.len(), 32);
        assert_eq!(hits[0]["rect"], json!([0, 0, 1, 40]));
        regions[1].1 = regions[0].1;
        raster.layers[0].pixels.rgba[2 * 4 + 3] = 254;
        for (_, name) in &mut labels {
            name.push_str(&"z".repeat(200));
        }
        let hits = raster.hit_regions(&labels, &regions);
        assert_eq!(hits[0]["rect"], json!([3, 0, 1, 40]));
        assert!(hits.len() < 32 && serde_json::to_vec(&hits).unwrap().len() <= MAX_REGION_BYTES);
    }
}
