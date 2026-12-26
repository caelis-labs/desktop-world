//! QuickJS → app scene → controlled provider. No native display or input.
use super::*;

const CAPTURE: &str =
    "await app.capture({semantics:true, boxes:true, region:{x:.25,y:0,width:.5,height:1}})";

fn sample(boxes: bool) -> VisualSample {
    VisualSample {
        surface: VisualSurface {
            target: WindowTarget {
                app: application(),
                native_id: 101,
                generation: 3,
            },
            bounds: [-120., 50., 80., 40.],
            display_id: 27,
            display_bounds: [-640., 0., 640., 480.],
            display_pixels: [1280, 960],
            stack_token: [47; 32],
        },
        regions: if boxes {
            vec![(ElementId(9007199254740993), [-90., 60., 20., 20.])]
        } else {
            vec![]
        },
    }
}

fn png(color: [u8; 4]) -> Vec<u8> {
    let mut image = vec![];
    {
        let mut encoder = png::Encoder::new(&mut image, 20, 10);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&color.repeat(200))
            .unwrap();
    }
    image
}

fn setup() -> (Arc<Server<Catalog>>, Catalog) {
    let (server, catalog) = agent();
    let mut model = catalog.backend.0.model.lock().unwrap();
    let surface = sample(true).surface;
    model.inventory = Some(test_inventory(vec![WindowInfo {
        target: surface.target,
        title: "Document".into(),
        visible: true,
        scene: WindowLayout::new(surface.bounds, 0),
    }]));
    model.capture_png = Some(png([11, 22, 33, 255]));
    model
        .visual_samples
        .extend([true, true, false, false].map(|boxes| Ok(sample(boxes))));
    drop(model);
    (server, catalog)
}

fn published(server: &Arc<Server<Catalog>>) -> String {
    let result = crate::app_protocol::projection::execution(exec(server, "capture", CAPTURE));
    assert!(
        !result.is_error && result.image.is_some(),
        "{}",
        result.data
    );
    let info = &result.data["view"]["image"];
    assert_eq!(info["alignment"], "validated", "{}", result.data);
    assert_eq!(
        info["hit_regions"],
        json!([{"target":"w1.e1","rect":[20,20,40,40]}])
    );
    assert_eq!(info["regions_omitted"], 0);
    assert_eq!(info["bounds"], json!([-100., 50., 40., 40.]));
    info["frame"].as_str().unwrap().into()
}

fn guarded(token: &str) -> String {
    format!("await app.click({{frame:'{token}', x:.5, y:.5, unit:'fraction', guard:'unchanged_patch'}})")
}

#[test]
fn implicit_pixels_never_follow_a_guarded_refusal_even_after_an_explicit_capture() {
    for prior_image in [false, true] {
        let (server, catalog) = setup();
        if prior_image {
            published(&server);
        } else {
            catalog.backend.0.model.lock().unwrap().semantic_elements = Some(vec![]);
        }
        let before = catalog.backend.0.captures.load(Ordering::SeqCst);
        let reply = exec(
            &server,
            "scoped",
            "await app.getByRole('button', {name:'Increment',within:{role:'group',name:'Only'}}).click();",
        );
        assert_code(&reply, "unsupported_capability");
        assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
        assert_eq!(catalog.backend.0.captures.load(Ordering::SeqCst), before);
        assert!(reply.image.is_none());
    }
}

#[test]
fn rejected_action_arguments_never_start_an_implicit_capture() {
    for action in [
        "app.click({x:1,y:1,frame:'x',guard:'typo'})",
        "app.getByRole('button',{within:{role:'group',name:'X'}}).click({verify:{role:'static_text',name:'ok',transition:'typo'}})",
        "app.getByRole('text_field',{within:{role:'group',name:'X'}}).setValue('y',{timeout:-1})",
    ] {
        for catch in [false, true] {
            let (server, catalog) = setup();
            let token = published(&server);
            let source = if catch {
                format!("try {{ await {action} }} catch (e) {{ return e.code }}")
            } else {
                format!("await {action}")
            };
            let reply = exec(&server, "invalid", &source);
            if catch {
                assert_eq!(reply.data["value"]["result"], "invalid_arguments", "{action}");
            } else {
                assert_code(&reply, "invalid_arguments");
            }
            assert!(reply.image.is_none(), "{action}");
            assert_eq!(catalog.backend.0.captures.load(Ordering::SeqCst), 1);
            assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
            assert_code(&exec(&server, "spent", &guarded(&token)), "stale_scene");
        }
    }
}

#[test]
fn automatic_pixels_never_raise_an_occluded_window() {
    for foreground in [false, true] {
        let (server, catalog) = setup();
        let backend = &catalog.backend.0;
        {
            let mut model = backend.model.lock().unwrap();
            model.foreground_capture_masked = foreground.then_some(false);
            model.semantic_elements = Some(vec![]);
            model.capture_errors.push_back(Error::NativeFailure {
                code: "windows_capture_occluded".into(),
                message: "Window covered".into(),
            });
        }
        assert_eq!(catalog.backend.uses_foreground_capture(), foreground);
        let reply = exec(&server, "covered", "await app.look();");
        assert!(!reply.is_error && reply.image.is_none(), "{}", reply.data);
        assert_eq!(
            reply.data["value"]["view"]["image"]["error"]["code"], "windows_capture_occluded",
            "{}",
            reply.data
        );
        assert!(reply.data["script"]["steps"][0].get("resolution").is_none());
        assert_eq!(backend.captures.load(Ordering::SeqCst), 1);
        assert_eq!(backend.actions.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn useful_semantics_avoid_pixels_and_empty_views_can_still_capture() {
    for empty in [false, true] {
        let (server, catalog) = setup();
        if empty {
            catalog.backend.0.model.lock().unwrap().semantic_elements = Some(vec![]);
        }
        let look = exec(&server, "first", "await app.look();");
        assert!(!look.is_error, "{}", look.data);
        assert_eq!(
            catalog.backend.0.captures.load(Ordering::SeqCst),
            usize::from(empty)
        );
        assert_eq!(look.image.is_some(), empty);
        let explicit = exec(&server, "pixels", "await app.capture();");
        assert!(
            !explicit.is_error && explicit.image.is_some(),
            "{}",
            explicit.data
        );
        assert_eq!(
            catalog.backend.0.captures.load(Ordering::SeqCst),
            usize::from(empty) + 1
        );
        assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn guarded_click_uses_one_new_binding_and_never_replays_a_spent_frame() {
    let (server, catalog) = setup();
    let source = guarded(&published(&server));
    let action = exec(&server, "first_click", &source);
    assert!(!action.is_error, "{}", action.data);
    assert_eq!(
        catalog.backend.0.model.lock().unwrap().pixel_clicks,
        [PixelPoint {
            x: 10.0625,
            y: 5.0625
        }]
    );
    assert_code(&exec(&server, "spent", &source), "stale_scene");
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 1);
}

fn read_locator(server: &Arc<Server<Catalog>>, catalog: &Catalog) {
    catalog.backend.0.model.lock().unwrap().filtered_observation = true;
    let before = catalog.backend.0.windows.load(Ordering::SeqCst);
    let reply = exec(
        server,
        "read_locator",
        "await app.getByRole('button', {name:'Increment'}).waitFor({state:'attached',timeout:0})",
    );
    assert!(!reply.is_error && reply.image.is_none(), "{}", reply.data);
    assert!(catalog.backend.0.windows.load(Ordering::SeqCst) > before);
}

#[test]
fn an_explicit_image_cannot_advertise_a_token_retired_later_in_the_script() {
    for suffix in [
        "try { await app.click({x:1,y:1,guard:'typo'}) } catch {}",
        "try { await app.capture({boxes:undefined}) } catch {return 'caught'}",
        "throw Error('stopped')",
    ] {
        let (server, catalog) = setup();
        let reply = crate::app_protocol::projection::execution(exec(
            &server,
            "retired",
            &format!("{CAPTURE}; {suffix}"),
        ));
        assert!(reply.image.is_some(), "{}", reply.data);
        let info = reply
            .data
            .get("image")
            .unwrap_or(&reply.data["view"]["image"]);
        assert_eq!(info["alignment"], "unknown", "{suffix}: {}", reply.data);
        for key in ["frame", "hit_regions", "regions_omitted"] {
            assert!(info.get(key).is_none(), "{suffix}: {key}");
        }
        assert_eq!(catalog.backend.0.captures.load(Ordering::SeqCst), 1);
        assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn failed_locator_wait_discards_the_pending_image_even_when_caught() {
    for catch in [false, true] {
        let (server, catalog) = setup();
        catalog.backend.0.model.lock().unwrap().filtered_observation = true;
        let wait =
            "await app.getByRole('button',{name:'missing'}).waitFor({state:'attached',timeout:0})";
        let source = if catch {
            format!("{CAPTURE}; try {{ {wait} }} catch (e) {{ return e.code }}")
        } else {
            format!("{CAPTURE}; {wait}")
        };
        let reply = exec(&server, "expired", &source);
        if catch {
            assert_eq!(reply.data["value"]["result"], "wait_timeout");
        } else {
            assert_code(&reply, "wait_timeout");
        }
        assert!(reply.image.is_none());
        assert!(reply.data["value"]["last_capture"].is_null());
        assert!(reply.data["value"].get("view").is_none());
        assert_eq!(catalog.backend.0.captures.load(Ordering::SeqCst), 1);
        assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn locator_read_preserves_frame_when_inventory_is_unchanged() {
    let (server, catalog) = setup();
    let click = guarded(&published(&server));
    read_locator(&server, &catalog);
    let result = exec(&server, "unchanged", &click);
    assert!(!result.is_error, "{}", result.data);
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 1);
}

#[test]
fn locator_read_retires_frame_when_a_failed_inventory_is_retried() {
    let (server, catalog) = setup();
    let click = guarded(&published(&server));
    catalog
        .backend
        .0
        .model
        .lock()
        .unwrap()
        .window_errors
        .push_back(Error::TargetChanged);
    read_locator(&server, &catalog);
    assert_code(&exec(&server, "retried", &click), "stale_scene");
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
}

#[test]
fn locator_read_retires_frame_even_if_geometry_or_layers_return_to_normal() {
    for overlay in [false, true] {
        let (server, catalog) = setup();
        let click = guarded(&published(&server));
        let original = {
            let mut model = catalog.backend.0.model.lock().unwrap();
            let original = model.inventory.take().unwrap();
            let mut changed = original.windows[0].clone();
            let windows = if overlay {
                changed.target.native_id += 1;
                changed.scene = WindowLayout::new([-60., 52., 10., 10.], 1);
                vec![original.windows[0].clone(), changed]
            } else {
                changed.scene = WindowLayout::new([-120., 52., 80., 40.], 0);
                vec![changed]
            };
            model.inventory = Some(test_inventory(windows));
            original
        };
        read_locator(&server, &catalog);
        catalog.backend.0.model.lock().unwrap().inventory = Some(original);
        assert_code(&exec(&server, "restored", &click), "stale_scene");
        assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn locator_read_retires_frame_when_only_inventory_coverage_changes() {
    let (server, catalog) = setup();
    let mut sibling = application();
    sibling.pid += 1;
    let key = (sibling.pid, sibling.generation);
    catalog.entries.lock().unwrap().push(Application {
        app_id: APP.into(),
        app: sibling,
        name: "Sibling".into(),
    });
    let model = &catalog.backend.0.model;
    model
        .lock()
        .unwrap()
        .instance_inventories
        .insert(key, test_inventory(vec![]));
    let click = guarded(&published(&server));
    // The sibling's fallback inventory now belongs to the wrong process.
    // Only the first process can prove its windows during the locator read.
    let empty = model
        .lock()
        .unwrap()
        .instance_inventories
        .remove(&key)
        .unwrap();
    read_locator(&server, &catalog);
    model
        .lock()
        .unwrap()
        .instance_inventories
        .insert(key, empty);
    assert_code(&exec(&server, "coverage_restored", &click), "stale_scene");
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
}

#[test]
fn current_script_and_sibling_connection_cannot_use_the_token() {
    let (server, catalog) = setup();
    let source = format!("const v = {CAPTURE}; await app.click({{frame:v.image.frame,x:40,y:40}})");
    assert_code(&exec(&server, "intermediate", &source), "stale_scene");
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
    let (server, _) = setup();
    let (other, catalog) = setup();
    let source = guarded(&published(&server));
    let own = published(&other);
    assert_code(&exec(&other, "foreign", &source), "stale_scene");
    assert_code(
        &exec(&other, "denied_attempt_spent_it", &guarded(&own)),
        "stale_scene",
    );
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
}

#[test]
fn sibling_discards_image_and_accounts_for_the_refused_click() {
    let (server, catalog) = setup();
    published(&server);
    let mut sibling = catalog.entries.lock().unwrap()[0].clone();
    sibling.app.pid += 1;
    catalog.entries.lock().unwrap().push(sibling);
    let refusal = crate::app_protocol::projection::mcp_execution(exec(
        &server,
        "added_sibling",
        "await app.click({x:1,y:1})",
    ));
    assert!(refusal.is_error, "{}", refusal.data);
    assert_eq!(refusal.data["failure"]["code"], "capture_required");
    assert_eq!(refusal.data["failure"]["dispatch"], "not_dispatched");
    assert_eq!(
        refusal.data["effects"]["dispatch"],
        json!({"not_dispatched":1})
    );
    assert!(refusal.data["effects"].get("focus_preparation").is_none());
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
}

#[test]
fn frame_check_never_uses_the_retryable_capture_route() {
    let (server, catalog) = setup();
    let source = guarded(&published(&server));
    let backend = &catalog.backend.0;
    assert_eq!(backend.frame_checks.load(Ordering::SeqCst), 0);
    backend.model.lock().unwrap().capture_error_at = Some((
        2,
        Error::NativeFailure {
            code: "capture_geometry_changed".into(),
            message: "moved during frame match".into(),
        },
    ));
    let refused = exec(&server, "moved", &source);
    assert_code(&refused, "stale_scene");
    assert!(
        refused.image.is_none(),
        "a failed frame match must not auto-capture"
    );
    assert_eq!(backend.frame_checks.load(Ordering::SeqCst), 1);
    assert_eq!(backend.captures.load(Ordering::SeqCst), 2);
    assert_code(&exec(&server, "returned", &source), "stale_scene");
    assert_eq!(backend.actions.load(Ordering::SeqCst), 0);
}

#[test]
fn changed_inventory_during_private_recapture_cannot_reach_input() {
    for expected in ["stale_scene", "screen_locked"] {
        let (server, catalog) = setup();
        let source = guarded(&published(&server));
        {
            let mut model = catalog.backend.0.model.lock().unwrap();
            let original = model.inventory.as_ref().unwrap().windows[0].clone();
            let mut sibling = original.clone();
            sibling.target.native_id += 1;
            sibling.scene = WindowLayout::new([-60., 52., 10., 10.], 1);
            model.windows_after_capture = Some(if expected == "screen_locked" {
                Err(Error::NativeFailure {
                    code: expected.into(),
                    message: "locked".into(),
                })
            } else {
                Ok(test_inventory(vec![original, sibling]))
            });
        }
        assert_code(&exec(&server, expected, &source), expected);
        assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 0);
        assert!(catalog
            .backend
            .0
            .model
            .lock()
            .unwrap()
            .pixel_clicks
            .is_empty());
    }
}

#[test]
fn changed_pixels_display_occlusion_and_expired_geometry_never_reach_click() {
    for case in [
        "patch",
        "alpha",
        "masked",
        "display",
        "scale",
        "covered",
        "stack",
        "moved",
        "replacement",
        "extra",
    ] {
        let (server, catalog) = setup();
        let source = guarded(&published(&server));
        {
            let mut model = catalog.backend.0.model.lock().unwrap();
            let mut changed = sample(false);
            match case {
                "patch" => model.capture_png = Some(png([11, 22, 34, 255])),
                "alpha" => model.capture_png = Some(png([11, 22, 33, 254])),
                "masked" => model.layer_capture_masked = true,
                "display" => changed.surface.display_id += 1,
                "scale" => changed.surface.display_pixels[0] += 1,
                "stack" => changed.surface.stack_token[0] += 1,
                "covered" => model.visual_samples[0] = Err(Error::StaleObservation),
                "moved" => {
                    model.inventory.as_mut().unwrap().windows[0].scene =
                        WindowLayout::new([-120., 52., 80., 40.], 0)
                }
                "replacement" => {
                    model.inventory.as_mut().unwrap().windows[0]
                        .target
                        .generation += 1
                }
                "extra" => {
                    let mut overlay = model.inventory.as_ref().unwrap().windows[0].clone();
                    overlay.target.native_id += 1;
                    overlay.scene = WindowLayout::new([-60., 52., 10., 10.], 1);
                    let original = model.inventory.take().unwrap().windows.remove(0);
                    model.inventory = Some(test_inventory(vec![original, overlay]));
                }
                _ => unreachable!(),
            }
            model.visual_samples[1] = Ok(changed);
        }
        let click = exec(&server, case, &source);
        assert_code(&click, "stale_scene");
        assert_eq!(
            click.data["script"]["steps"][0]["receipt"]["outcome"]["dispatch"],
            "not_dispatched"
        );
        assert_eq!(
            catalog.backend.0.actions.load(Ordering::SeqCst),
            0,
            "{case}"
        );
    }
}

#[test]
fn masked_capture_does_not_publish_a_frame_even_with_opaque_rgba() {
    let (server, catalog) = setup();
    catalog.backend.0.model.lock().unwrap().layer_capture_masked = true;
    let result = exec(&server, "masked_capture", CAPTURE);
    let image = &result.data["value"]["view"]["image"];
    assert!(
        result.image.is_some() && !result.is_error,
        "{}",
        result.data
    );
    assert_eq!(image["masked"], true);
    assert_eq!(image["alignment"], "unknown");
    assert!(image.get("hit_regions").is_none() && image.get("frame").is_none());
}

#[test]
fn failed_refresh_new_image_and_failed_input_retire_a_valid_frame() {
    for source in [
        "await app.capture()",
        "await app.capture({boxes:true})",
        "await app.click('w9.e9')",
        "await app.look({limit:0})",
        "try { await app.click({x:1}) } catch {}",
        "try { await app.click({x:1,y:2,frame:undefined}) } catch {}",
        "try { await app.capture({boxes:undefined}) } catch {}",
    ] {
        let (server, catalog) = setup();
        let click = guarded(&published(&server));
        exec(&server, "refresh", source);
        assert_code(&exec(&server, "stale", &click), "stale_scene");
        assert_eq!(
            catalog.backend.0.actions.load(Ordering::SeqCst),
            0,
            "{source}"
        );
    }
}

#[test]
fn caught_vm_rejection_cannot_leave_a_frame_live_for_the_next_host_call() {
    for invalid in [
        "app.click({x:1})",
        "app.click({x:1,y:1,frame:undefined})",
        "app.click({x:NaN,y:1})",
        "app.click(1,2)",
        "app.getByRole('button').click({verify:undefined})",
        "app.getByRole('text_field').setValue('x',{timeout:undefined})",
        "app.capture({boxes:undefined})",
    ] {
        let (server, catalog) = setup();
        let token = published(&server);
        let source = format!("try {{ await {invalid} }} catch {{}}; {}", guarded(&token));
        assert_code(&exec(&server, "caught", &source), "stale_scene");
        assert_eq!(
            catalog.backend.0.actions.load(Ordering::SeqCst),
            0,
            "{invalid}"
        );
    }
}

#[test]
fn unguarded_match_only_checks_the_surface_and_opaque_destination() {
    let (server, catalog) = setup();
    let token = published(&server);
    catalog.backend.0.model.lock().unwrap().capture_png = Some(png([12, 23, 34, 255]));
    let click = exec(
        &server,
        "frame_only",
        &format!("await app.click({{x:40,y:40,frame:'{token}'}})"),
    );
    assert!(!click.is_error, "{}", click.data);
    assert_eq!(catalog.backend.0.actions.load(Ordering::SeqCst), 1);
}

#[test]
fn changed_semantic_geometry_or_unsupported_alignment_publishes_no_boxes_or_frame() {
    for alignment in ["unsupported", "unknown"] {
        let (server, catalog) = setup();
        {
            let mut model = catalog.backend.0.model.lock().unwrap();
            if alignment == "unsupported" {
                model.visual_samples.clear();
            } else {
                model.visual_samples[1].as_mut().unwrap().regions[0].1[0] += 1.;
            }
        }
        let result = exec(&server, "no_alignment", CAPTURE);
        assert!(
            !result.is_error && result.image.is_some(),
            "{}",
            result.data
        );
        let info = &result.data["value"]["view"]["image"];
        assert_eq!(info["alignment"], alignment);
        assert!(info.get("hit_regions").is_none() && info.get("frame").is_none());
    }
}

#[test]
fn no_projection_of_later_semantics_onto_an_earlier_png() {
    let (server, _) = setup();
    let result = exec(&server, "history", "await app.capture(); await app.look();");
    let info = &result.data["value"]["view"]["image"];
    assert_eq!(info["captured_at_call"], 1);
    assert!(info.get("hit_regions").is_none() && info.get("frame").is_none());
}
