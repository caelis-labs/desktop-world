//! Native transport controls; these processes never call desktop APIs.
use super::*;

fn backend(code: &str) -> NativeBackend {
    NativeBackend {
        worker: Arc::new(
            Worker::spawn(std::path::Path::new("python3"), &["-u", "-c", code]).unwrap(),
        ),
        scene: SceneOwner::default(),
        stamp: ProviderStamp {
            id: "execution-focus-control".into(),
            generation: 1,
        },
        cleanup_failure: Mutex::new(None),
        script_input: Mutex::default(),
        foreground_active: AtomicBool::new(false),
        permissions: Mutex::new(None),
        cursor: Arc::new(CursorSession::default()),
        cursor_operation: AtomicU64::new(0),
    }
}

const CONTROL: &str = r#"import json,sys
active=False
lost=False
begins=0
payloads=0
background=0
ends=0
for line in sys.stdin:
 r=json.loads(line); op=r['operation']
 if op=='begin_execution_focus':
  assert not active
  active=True; begins+=1
  v={'dispatch':'dispatched','evidence':'unverified','scope_active':True}
 elif op=='validate_execution_focus':
  v={'error':'focus_changed','message':'User selected another app'} if lost else {'scope_active':active}
 elif op=='invalidate':
  lost=True; v={}
 elif op=='end_execution':
  ends+=1
  v={'ended':True}
  active=False; lost=False
 elif op=='stats':
  v={'begins':begins,'payloads':payloads,'background':background,'ends':ends}
 elif r.get('need_foreground') and not active:
  assert r.get('_defer_foreground') is True
  v={'dispatch':'not_dispatched','evidence':'unverified','foreground_plan':{'reason':'background_key_window_absent','visual':False}}
 else:
  assert r.get('_execution_foreground')==active
  payloads+=1; background+=int(not active)
  v={'dispatch':'dispatched','evidence':'unverified'}
 print(json.dumps({'request_id':r['request_id'],'result':v}),flush=True)
"#;

fn input(need_foreground: bool) -> Value {
    thread_local! { static GENERATION: u64 = unique_generation(); }
    json!({"operation":"keypress", "target":{"app":{"pid":std::process::id(),"generation":GENERATION.with(|v|*v)},"native_id":9},
        "need_foreground":need_foreground})
}

#[test]
fn passive_call_never_reserves_input_launches_or_prepares_focus() {
    let backend = backend(
        r#"import json,sys
for line in sys.stdin:
 r=json.loads(line)
 assert r['operation'] in ('catalog','end_execution')
 result={'ended':True} if r['operation']=='end_execution' else {'apps':[]}
 print(json.dumps({'request_id':r['request_id'],'result':result}),flush=True)
"#,
    );
    let _guard = PassiveCall::enter();
    let poll = || Ok(Duration::from_secs(3));
    let call = CallContext { poll: &poll };
    for mut request in [input(false), input(true)] {
        for op in ["focus_app", "keypress", "press", "set_value", "quit_app"] {
            request["operation"] = json!(op);
            let outcome = backend.action(request.clone(), &call);
            assert_eq!(outcome.dispatch, DispatchState::NotDispatched);
            assert_eq!(outcome.error, Some(passive_denial()));
        }
        request["operation"] = json!("click");
        assert_eq!(
            backend.scene_rpc(request, &call),
            Err((passive_denial(), false))
        );
    }
    let launch = backend.launch_application("example.app", &call);
    assert_eq!(launch.outcome.dispatch, DispatchState::NotDispatched);
    assert_eq!(launch.outcome.error, Some(passive_denial()));
    assert_eq!(
        backend.rpc(json!({"operation":"prepare_foreground"}), &call),
        Err((passive_denial(), false))
    );
    assert!(backend.script_input.lock().unwrap().leases.is_empty());
    assert!(!backend.foreground_active.load(Ordering::Acquire));
    assert_eq!(backend.cursor_operation.load(Ordering::Acquire), 0);
    assert!(backend.catalog(Duration::from_secs(3)).unwrap().is_empty());
    assert_eq!(backend.finish_execution(), Ok(()));
    backend.shutdown().unwrap();
}

#[test]
fn predicate_and_fenced_reads_tighten_a_standard_worker_for_one_call() {
    let backend = backend(
        r#"import json,sys
for line in sys.stdin:
 r=json.loads(line)
 assert r['operation']=='windows'
 print(json.dumps({'request_id':r['request_id'],'result':{'passive':r.get('_passive_read',False)}}),flush=True)
"#,
    );
    let poll = || Ok(Duration::from_secs(3));
    let call = CallContext { poll: &poll };
    let read = || backend.rpc(json!({"operation":"windows"}), &call).unwrap()["passive"].clone();
    assert_eq!(read(), false);
    {
        let _guard = PassiveCall::enter();
        assert_eq!(read(), true);
        assert_eq!(
            backend.rpc(json!({"operation":"press"}), &call),
            Err((passive_denial(), false))
        );
        assert_eq!(
            backend.rpc(
                json!({"operation":"windows","_allow_activation":true}),
                &call
            ),
            Err((passive_denial(), false))
        );
    }
    assert_eq!(read(), false);
    backend.shutdown().unwrap();
}

#[test]
fn background_settlement_keeps_input_usable() {
    let backend = backend(CONTROL);
    let poll = || Ok(Duration::from_secs(3));
    let call = CallContext { poll: &poll };
    for _ in 0..2 {
        assert_eq!(
            backend.action(input(false), &call).dispatch,
            DispatchState::Dispatched
        );
        assert!(!backend.foreground_active.load(Ordering::Acquire));
        assert_eq!(backend.finish_execution(), Ok(()));
        assert_eq!(backend.cleanup_error(), None);
        assert!(backend.is_available());
    }
    backend.shutdown().unwrap();
}

#[test]
fn foreground_starts_only_at_capability_limit_and_survives_until_script_finish() {
    let backend = backend(CONTROL);
    let poll = || Ok(Duration::from_secs(3));
    let call = CallContext { poll: &poll };
    for _ in 0..3 {
        assert_eq!(
            backend.action(input(false), &call).dispatch,
            DispatchState::Dispatched
        );
        assert!(!backend.foreground_active.load(Ordering::Acquire));
    }
    for need in [true, false, true, false] {
        let outcome = backend.action(input(need), &call);
        assert_eq!(outcome.dispatch, DispatchState::Dispatched);
        assert_eq!(
            outcome.delivery.as_ref().unwrap().route,
            Some(InputRoute::Foreground)
        );
    }
    let stats = backend
        .read_rpc(json!({"operation":"stats"}), &call)
        .unwrap();
    assert_eq!(
        stats,
        json!({"begins":1,"payloads":7,"background":3,"ends":0})
    );
    assert_eq!(backend.finish_execution(), Ok(()));
    assert!(!backend.foreground_active.load(Ordering::Acquire));
    let stats = backend
        .read_rpc(json!({"operation":"stats"}), &call)
        .unwrap();
    assert_eq!(stats["ends"], 1);
    assert_eq!(backend.finish_execution(), Ok(()));
    backend.shutdown().unwrap();
}

#[test]
fn a_foreground_scope_preserves_each_actions_actual_delivery_route() {
    let backend = backend(CONTROL);
    let poll = || Ok(Duration::from_secs(3));
    let call = CallContext { poll: &poll };
    assert_eq!(
        backend.action(input(true), &call).dispatch,
        DispatchState::Dispatched
    );
    for route in ["background", "semantic", "foreground"] {
        let mut sends = 0;
        let reply = backend
            .execution_input_rpc(input(false), &call, |request| {
                assert_eq!(request["_execution_foreground"], true);
                sends += 1;
                Ok(json!({"dispatch":"dispatched","evidence":"unverified",
                "delivery":{"route":route,"reason":"actual_transport"}}))
            })
            .unwrap();
        assert_eq!(sends, 1);
        let outcome = action_reply(&reply);
        assert_eq!(outcome.dispatch, DispatchState::Dispatched);
        let delivery = outcome.delivery.unwrap();
        assert_eq!(delivery.route.unwrap().as_str(), route);
        assert_eq!(delivery.reason.as_deref(), Some("actual_transport"));
    }
    assert_eq!(
        backend
            .read_rpc(json!({"operation":"stats"}), &call)
            .unwrap()["begins"],
        1
    );
    assert_eq!(backend.finish_execution(), Ok(()));
    backend.shutdown().unwrap();
}

#[test]
fn external_focus_choice_stops_following_inputs_without_reactivation() {
    let backend = backend(CONTROL);
    let poll = || Ok(Duration::from_secs(3));
    let call = CallContext { poll: &poll };
    assert_eq!(
        backend.action(input(true), &call).dispatch,
        DispatchState::Dispatched
    );
    backend
        .read_rpc(json!({"operation":"invalidate"}), &call)
        .unwrap();
    for _ in 0..2 {
        let refused = backend.action(input(true), &call);
        assert_eq!(refused.dispatch, DispatchState::NotDispatched);
        assert!(
            matches!(refused.error, Some(Error::NativeFailure { ref code, .. }) if code=="focus_changed")
        );
    }
    let stats = backend
        .read_rpc(json!({"operation":"stats"}), &call)
        .unwrap();
    assert_eq!(stats["begins"], 1);
    assert_eq!(stats["payloads"], 1);
    assert_eq!(backend.finish_execution(), Ok(()));
    assert_eq!(
        backend
            .read_rpc(json!({"operation":"stats"}), &call)
            .unwrap()["ends"],
        1
    );
    backend.shutdown().unwrap();
}

#[test]
fn unknown_or_malformed_preflight_never_starts_foreground_or_resends_input() {
    for dispatch in ["unknown", "dispatched", "not_dispatched"] {
        let backend = backend(CONTROL);
        let poll = || Ok(Duration::from_secs(3));
        let call = CallContext { poll: &poll };
        let mut calls = 0;
        let result = backend.execution_input_rpc(input(true), &call, |_| {
            calls += 1;
            Ok(json!({"dispatch":dispatch,"evidence":"unverified",
                "foreground_plan":{"reason":"native_keyboard_semantics","visual":false}}))
        });
        assert!(matches!(result, Err((Error::InvalidObservation, true))));
        assert_eq!(calls, 1);
        assert!(!backend.foreground_active.load(Ordering::Acquire));
        assert_eq!(
            backend
                .read_rpc(json!({"operation":"stats"}), &call)
                .unwrap()["begins"],
            0
        );
        backend.shutdown().unwrap();
    }
}

#[test]
fn ordinary_unknown_action_is_not_an_unsupported_capability() {
    let backend = backend(CONTROL);
    let poll = || Ok(Duration::from_secs(3));
    let call = CallContext { poll: &poll };
    let mut calls = 0;
    let reply = backend.execution_input_rpc(input(true), &call, |_| {
        calls += 1;
        Ok(json!({"dispatch":"unknown","evidence":"unverified","error":"input_failed","message":"Original failure"}))
    }).unwrap();
    assert_eq!(action_reply(&reply).dispatch, DispatchState::Unknown);
    assert_eq!(calls, 1);
    assert!(!backend.foreground_active.load(Ordering::Acquire));
    backend.shutdown().unwrap();
}

#[test]
fn uncertain_focus_preparation_prevents_the_original_input_and_is_cleaned_once() {
    for explicit_focus in [false, true] {
        let backend = backend(
            r#"import json,sys
for line in sys.stdin:
 r=json.loads(line)
 if r['operation']=='end_execution': v={'ended':True}
 else: v={'dispatch':'unknown','evidence':'unverified','error':'focus_failed','message':'Activation did not settle','scope_active':True}
 print(json.dumps({'request_id':r['request_id'],'result':v}),flush=True)
"#,
        );
        let poll = || Ok(Duration::from_secs(3));
        let call = CallContext { poll: &poll };
        let mut calls = 0;
        let mut request = input(true);
        if explicit_focus {
            request["operation"] = json!("focus");
        }
        let reply = backend
        .execution_input_rpc(request, &call, |_| {
            calls += 1;
            Ok(json!({"dispatch":"not_dispatched","evidence":"unverified",
            "foreground_plan":{"reason":if explicit_focus {"explicit_focus"} else {"background_key_window_absent"},"visual":false}}))
        })
        .unwrap();
        let outcome = action_reply(&reply);
        assert_eq!(
            outcome.dispatch,
            if explicit_focus {
                DispatchState::Unknown
            } else {
                DispatchState::NotDispatched
            }
        );
        assert!(
            matches!(outcome.error, Some(Error::NativeFailure { ref code, .. }) if code == "focus_failed")
        );
        if !explicit_focus {
            assert!(reply["message"]
                .as_str()
                .unwrap()
                .contains("no payload was sent"));
            assert_eq!(
                outcome.delivery.unwrap().route,
                Some(InputRoute::Foreground)
            );
        }
        assert_eq!(calls, 1);
        assert!(backend.foreground_active.load(Ordering::Acquire));
        assert_eq!(backend.finish_execution(), Ok(()));
        backend.shutdown().unwrap();
    }
}

#[test]
fn losing_the_preparation_reply_does_not_claim_a_key_payload_was_sent() {
    for explicit_focus in [false, true] {
        let backend = backend("import sys,os\nsys.stdin.readline()\nos._exit(17)\n");
        let poll = || Ok(Duration::from_secs(3));
        let call = CallContext { poll: &poll };
        let mut request = input(true);
        if explicit_focus {
            request["operation"] = json!("focus");
        }
        let mut calls = 0;
        let error = backend.execution_input_rpc(request, &call, |_| {
            calls += 1;
            Ok(json!({"dispatch":"not_dispatched","evidence":"unverified",
                "foreground_plan":{"reason":if explicit_focus {"explicit_focus"} else {"background_key_window_absent"},"visual":false}}))
        }).unwrap_err();
        assert_eq!(error.1, explicit_focus);
        assert_eq!(calls, 1);
        assert!(backend.shutdown().is_err());
    }
}

#[test]
fn frame_checked_click_never_accepts_a_new_foreground_plan() {
    let backend = backend(CONTROL);
    let poll = || Ok(Duration::from_secs(3));
    let call = CallContext { poll: &poll };
    let pixels = PixelBinding {
        bounds: json!([0, 0, 100, 100]),
        width: 200,
        height: 200,
        policy: CapturePolicy::FrameCheck,
    };
    let request = pixels
        .click_request(
            input(false)["target"].clone(),
            PixelPoint { x: 80.5, y: 90.5 },
            ClickOptions::default(),
        )
        .unwrap();
    for dispatch in ["not_dispatched", "unknown", "dispatched"] {
        let mut attempts = 0;
        let result = backend.execution_input_rpc(request.clone(), &call, |sent| {
            attempts += 1;
            assert_eq!(sent["_frame_check"], true);
            Ok(json!({"dispatch":dispatch,"evidence":"unverified",
                "foreground_plan":{"reason":"native_pointer_key_window","visual":false}}))
        });
        assert_eq!(attempts, 1);
        if dispatch == "not_dispatched" {
            let reply = result.unwrap();
            assert_eq!(reply["error"], "stale_scene");
            assert_eq!(action_reply(&reply).dispatch, DispatchState::NotDispatched);
        } else {
            assert_eq!(result, Err((Error::InvalidObservation, true)));
        }
    }
    assert!(!backend.foreground_active.load(Ordering::Acquire));
    let stats = backend
        .read_rpc(json!({"operation":"stats"}), &call)
        .unwrap();
    assert_eq!(stats["begins"], 0);
    assert_eq!(stats["payloads"], 0);
    backend.finish_execution().unwrap();
    backend.shutdown().unwrap();
}

#[test]
fn native_pointer_receiver_preparation_keeps_the_real_cursor_out_of_foreground_preparation() {
    let code = CONTROL
        .replace("background_key_window_absent", "native_pointer_key_window")
        .replace(
            "active=True; begins+=1",
            "assert r['visual'] is False\n  active=True; begins+=1",
        );
    let backend = backend(&code);
    let poll = || Ok(Duration::from_secs(3));
    let call = CallContext { poll: &poll };
    let mut request = input(true);
    request["operation"] = json!("drag");
    let reply = backend.execution_input_rpc(request, &call, |request| backend.rpc(request, &call));
    assert_eq!(reply.unwrap()["dispatch"], "dispatched");
    let stats = backend
        .read_rpc(json!({"operation":"stats"}), &call)
        .unwrap();
    assert_eq!(stats["begins"], 1);
    assert_eq!(stats["payloads"], 1);
    assert_eq!(stats["background"], 0);
    assert_eq!(backend.finish_execution(), Ok(()));
    assert_eq!(backend.cleanup_error(), None);
    backend.shutdown().unwrap();
}

#[test]
fn native_hover_prepares_focus_without_receiving_pointer_coordinates() {
    let code = CONTROL
        .replace("background_key_window_absent", "native_hover_tracking")
        .replace("'visual':False", "'visual':True")
        .replace(
            "active=True; begins+=1",
            "assert r['visual'] is True and not {'hover_point','screen_x','screen_y','path'}.intersection(r)\n  active=True; begins+=1",
        );
    let backend = backend(&code);
    let poll = || Ok(Duration::from_secs(3));
    let call = CallContext { poll: &poll };
    let mut request = input(true);
    request["operation"] = json!("move");
    request["screen_x"] = json!(-56.0);
    request["screen_y"] = json!(72.0);
    request["path"] = json!([{"x":-56.0,"y":72.0}]);
    let reply = backend.execution_input_rpc(request, &call, |request| backend.rpc(request, &call));
    assert_eq!(reply.unwrap()["dispatch"], "dispatched");
    let stats = backend
        .read_rpc(json!({"operation":"stats"}), &call)
        .unwrap();
    assert_eq!(stats["begins"], 1);
    assert_eq!(stats["payloads"], 1);
    assert_eq!(backend.finish_execution(), Ok(()));
    backend.shutdown().unwrap();
}

#[test]
fn chrome_hover_focus_preparation_resubmits_only_on_the_directed_route() {
    let code = CONTROL
        .replace(
            "background_key_window_absent",
            input_route::CHROME_HOVER_FOCUS,
        )
        .replace(
            "active=True; begins+=1",
            "assert r['visual'] is False and 'screen_x' not in r\n  active=True; begins+=1",
        );
    let backend = backend(&code);
    let poll = || Ok(Duration::from_secs(3));
    let call = CallContext { poll: &poll };
    let mut request = input(true);
    request["operation"] = json!("move");
    request["screen_x"] = json!(56.0);
    let mut attempts = 0;
    let reply = backend.execution_input_rpc(request, &call, |request| {
        assert_eq!(
            request["_require_directed_chrome_hover"] == true,
            attempts == 1
        );
        attempts += 1;
        backend.rpc(request, &call)
    });
    assert_eq!(reply.unwrap()["dispatch"], "dispatched");
    assert_eq!(attempts, 2);
    let stats = backend
        .read_rpc(json!({"operation":"stats"}), &call)
        .unwrap();
    assert_eq!(
        stats,
        json!({"begins":1,"payloads":1,"background":0,"ends":0})
    );
    assert_eq!(backend.finish_execution(), Ok(()));
    backend.shutdown().unwrap();
}

#[test]
fn press_accepts_only_selected_or_focused_confirmation() {
    for postcondition in [
        "element_selected",
        "element_focused",
        "element_value_set",
        "window_focused",
        "other",
    ] {
        let backend = backend(&format!(
            r#"import json,sys
for line in sys.stdin:
 r=json.loads(line)
 assert r['operation']=='press'
 v={{'dispatch':'dispatched','evidence':'confirmed','postcondition':{}}}
 print(json.dumps({{'request_id':r['request_id'],'result':v}}),flush=True)
"#,
            json!(postcondition)
        ));
        let poll = || Ok(Duration::from_secs(3));
        let outcome = backend.action(
            json!({"operation":"press","target":input(false)["target"]}),
            &CallContext { poll: &poll },
        );
        if ["element_selected", "element_focused"].contains(&postcondition) {
            assert_eq!(outcome.dispatch, DispatchState::Dispatched);
            assert_eq!(
                outcome.evidence,
                EffectEvidence::Confirmed(postcondition.into())
            );
            assert_eq!(
                backend.script_input.lock().unwrap().editor_confirmed,
                postcondition == "element_focused"
            );
        } else {
            assert_eq!(outcome.dispatch, DispatchState::Unknown);
            assert_eq!(outcome.error, Some(Error::InvalidObservation));
        }
    }
}

#[test]
fn only_contiguous_editor_input_uses_the_confirmed_receiver() {
    let mut script = ScriptInput::default();
    for mut request in [
        json!({"operation":"click"}),
        json!({"operation":"keypress","keys":["TAB"]}),
        json!({"operation":"keypress","keys":["META","L"]}),
        json!({"operation":"type_text","binding":"explicit","element":1}),
        json!({"operation":"set_value"}),
    ] {
        script.editor_confirmed = true;
        script.prepare(&mut request);
        assert!(request.get("_use_confirmed_editor").is_none());
        assert!(!script.editor_confirmed);
    }
    for keys in [json!(["META", "A"]), json!(["cmd", "a"])] {
        script.editor_confirmed = true;
        let mut chord = json!({"operation":"keypress","keys":keys});
        script.prepare(&mut chord);
        assert_eq!(chord["_use_confirmed_editor"], true);
        let mut text = json!({"operation":"type_text","text":"test"});
        script.prepare(&mut text);
        assert_eq!(text["_use_confirmed_editor"], true);
        assert!(!script.editor_confirmed);
    }
}

#[test]
fn ending_execution_requires_an_explicit_ended_acknowledgement() {
    for response in [
        json!({}),
        json!({"ended":false}),
        json!({"ended":"true"}),
        json!({"ended":true}),
    ] {
        let backend = backend(&format!(
            r#"import json,sys
for line in sys.stdin:
 r=json.loads(line)
 assert r['operation']=='end_execution'
 assert 'target' not in r
 print(json.dumps({{'request_id':r['request_id'],'result':json.loads({})}}),flush=True)
"#,
            json!(response.to_string())
        ));
        backend.foreground_active.store(true, Ordering::Release);
        let app = (std::process::id(), unique_generation());
        let reserve = || worker::scene_lease::reserve_script(app.0, app.1);
        {
            let mut script = backend.script_input.lock().unwrap();
            script.editor_confirmed = true;
            script.leases.insert(app, reserve().unwrap());
        }
        let result = backend.finish_execution();
        assert_eq!(reserve().is_ok(), result.is_ok());
        if result.is_ok() {
            assert!(!backend.script_input.lock().unwrap().editor_confirmed);
        }
        assert_eq!(
            result,
            if response["ended"] == true {
                Ok(())
            } else {
                Err(Error::InvalidObservation)
            }
        );
        assert_eq!(
            backend.foreground_active.load(Ordering::Acquire),
            result.is_err()
        );
    }
}

#[test]
fn concurrent_sessions_cannot_insert_a_mutation_between_script_steps() {
    let first = backend(CONTROL);
    let peer = backend(CONTROL);
    let poll = || Ok(Duration::from_secs(3));
    let call = CallContext { poll: &poll };
    assert_eq!(
        first.action(input(false), &call).dispatch,
        DispatchState::Dispatched
    );
    let blocked = peer.action(input(false), &call);
    assert_eq!(blocked.dispatch, DispatchState::NotDispatched);
    assert!(
        matches!(blocked.error, Some(Error::NativeFailure{code,..}) if code == "native_input_busy")
    );
    assert_eq!(
        peer.read_rpc(json!({"operation":"stats"}), &call).unwrap()["payloads"],
        0
    );
    let mut other = input(false);
    other["target"]["app"]["generation"] = json!(unique_generation());
    assert_eq!(
        peer.action(other, &call).dispatch,
        DispatchState::Dispatched
    );
    peer.finish_execution().unwrap();
    assert_eq!(
        first.action(input(false), &call).dispatch,
        DispatchState::Dispatched
    );
    // A parallel fork inherits the open file description until exec. Keep
    // that description alive across the acknowledged handoff deterministically.
    let inherited = first
        .script_input
        .lock()
        .unwrap()
        .leases
        .values()
        .next()
        .unwrap()
        .try_clone()
        .unwrap();
    first.finish_execution().unwrap();
    let next = peer.action(input(false), &call);
    assert_eq!(next.dispatch, DispatchState::Dispatched, "{next:?}");
    drop(inherited);
    peer.finish_execution().unwrap();
    first.shutdown().unwrap();
    peer.shutdown().unwrap();
}
