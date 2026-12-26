//! Private worker entry; sequential native ownership and a parent-death watchdog.
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    ffi::{c_void, CStr, CString},
    io::{BufRead, Read, Write},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
#[path = "../../scene_lease.rs"]
pub(super) mod scene_lease;
unsafe extern "C" {
    fn dtw_desktop_state() -> i32;
    fn dtw_native_call(request: *const std::ffi::c_char) -> *mut std::ffi::c_char;
    fn dtw_native_free(reply: *mut std::ffi::c_char);
    fn dtw_set_pointer_presenter(callback: Option<extern "C" fn(f64, f64, i32)>);
    fn dtw_set_associated_surface_prover(
        callback: Option<extern "C" fn(*const std::ffi::c_char) -> *mut std::ffi::c_char>,
        free: Option<extern "C" fn(*mut std::ffi::c_char)>,
    );
    fn dtw_scene_call(request: *const std::ffi::c_char) -> *mut std::ffi::c_char;
    fn dtw_scene_free(reply: *mut std::ffi::c_char);
    fn dtw_input_quiesce(timeout_milliseconds: u32) -> bool;
    fn dtw_end_execution(timeout_milliseconds: u32) -> bool;
}

static TERMINATING: AtomicBool = AtomicBool::new(false);
static SHUTDOWN_STARTED: AtomicBool = AtomicBool::new(false);

pub(super) fn stopping() -> bool {
    TERMINATING.load(Ordering::Relaxed)
}

extern "C" fn request_termination(_: libc::c_int) {
    // A signal handler only touches a lock-free atomic. No Swift, locks, IO,
    // allocation, or AppKit calls are permitted here.
    TERMINATING.store(true, Ordering::Relaxed);
}

fn install_termination_handler() -> std::io::Result<()> {
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = request_termination as *const () as usize;
        libc::sigemptyset(&mut action.sa_mask);
        action.sa_flags = libc::SA_RESTART;
        if libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut()) == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
}

fn shutdown_worker() -> ! {
    TERMINATING.store(true, Ordering::Relaxed);
    if SHUTDOWN_STARTED.swap(true, Ordering::AcqRel) {
        // One owner drains paired input and clears focus monitors. AppKit on the
        // watchdog can wait for the main run loop; parking that thread deadlocks
        // teardown. Dispatch has returned and released its action leases here.
        // Service native callbacks only, without admitting requests or taking
        // cleanup ownership. The existing owner/parent deadlines still apply.
        let main_thread = unsafe { libc::pthread_main_np() } != 0;
        loop {
            if main_thread {
                core_foundation::runloop::CFRunLoop::run_in_mode(
                    unsafe { core_foundation::runloop::kCFRunLoopDefaultMode },
                    Duration::from_millis(10),
                    false,
                );
                // An empty or stopped run loop must not busy-spin.
                std::thread::park_timeout(Duration::from_millis(1));
            } else {
                std::thread::park_timeout(Duration::from_millis(10));
            }
        }
    }
    let until = Instant::now() + Duration::from_millis(400);
    let remaining = || until.saturating_duration_since(Instant::now()).as_millis() as u32;
    let background = super::cua_input::quiesce(remaining());
    let input = unsafe { dtw_input_quiesce(remaining()) };
    let focus = unsafe { dtw_end_execution(remaining()) };
    if !(background && input && focus) {
        eprintln!("dtw native input cleanup did not complete before shutdown");
    }
    std::process::exit(if background && input && focus {
        0
    } else {
        super::super::process::INPUT_QUIESCE_FAILED_EXIT_CODE
    });
}

fn desktop_read(operation: &str) -> bool {
    matches!(
        operation,
        "windows"
            | "bind_window"
            | "observe"
            | "observe_next"
            | "read_text"
            | "group_hints"
            | "visual_sample"
            | "probe_window_state"
            | "capture"
            | "prove_associated_surface"
    )
}

pub(super) fn passive_operation(request: &Value) -> bool {
    let op = request["operation"].as_str().unwrap_or("");
    if matches!(op, "release" | "end_input_scope" | "end_execution") {
        return true;
    }
    // A request to read the target is not authority to sample a different
    // window for attribution, even when only its alpha would be returned.
    if op == "prove_associated_surface" || request.get("_visual_probe").is_some() {
        return false;
    }
    // Input hints can acquire a display assertion, start presentation, or
    // prepare activation even before a payload arrives. Reject them on reads.
    (desktop_read(op)
        || matches!(
            op,
            "catalog" | "discover_apps" | "resolve_app" | "application_exited" | "validate"
        ))
        && [
            "_defer_foreground",
            "_execution_foreground",
            "_execution_guard",
            "_allow_activation",
            "_scroll_guard",
            "_semantic_presentation",
            "_cursor_endpoint",
        ]
        .iter()
        .all(|key| request.get(*key).is_none())
}

fn desktop_refusal(operation: &str, get_state: impl FnOnce() -> i32) -> Option<Value> {
    // Metadata discovery, owner checks for paired releases and teardown
    // must stay usable even when a lock occurs halfway through a gesture.
    if !(desktop_read(operation)
        || input_operation(operation)
        || matches!(
            operation,
            "launch_app"
                | "prepare_foreground"
                | "validate_background"
                | "validate_directed_point"
                | "try_native_point_press"
                | "try_sheet_cancel"
                | "try_native_window_move"
                | "resolve_scroll_anchor"
                | "validate_scroll_anchor"
        ))
    {
        return None;
    }
    let state = get_state();
    if state == 0 {
        return None;
    }
    let error = if state == 1 {
        json!({"error":"screen_locked","message":"macOS is locked. Wait for the user to unlock, then inspect the app before continuing. Do not replay input."})
    } else {
        json!({"error":"desktop_unavailable","message":"No active macOS console session. Inspect the app when the user session is active again."})
    };
    Some(rejected(error, operation))
}

pub(super) fn native(request: &Value, scene: bool) -> Value {
    let op = request["operation"].as_str().unwrap_or("");
    if let Some(error) = desktop_refusal(op, || unsafe { dtw_desktop_state() }) {
        return error;
    }
    let input = CString::new(request.to_string()).expect("JSON has no literal NUL");
    unsafe {
        let ptr = if scene {
            dtw_scene_call(input.as_ptr())
        } else {
            dtw_native_call(input.as_ptr())
        };
        if ptr.is_null() {
            return json!({"error":"invalid_response","message":"Empty native response","dispatch":"unknown","evidence":"unverified"});
        }
        let result = serde_json::from_slice(CStr::from_ptr(ptr).to_bytes()).unwrap_or_else(
            |_| json!({"error":"invalid_response","dispatch":"unknown","evidence":"unverified"}),
        );
        if scene {
            dtw_scene_free(ptr);
        } else {
            dtw_native_free(ptr);
        }
        // A lock during a slow read can look like a complete empty AX tree.
        // Never replace an input receipt once dispatch may have occurred.
        if desktop_read(op) {
            if let Some(error) = desktop_refusal(op, || dtw_desktop_state()) {
                return error;
            }
        }
        result
    }
}
fn input_operation(op: &str) -> bool {
    matches!(
        op,
        "press"
            | "set_value"
            | "invoke_menu"
            | "show_menu"
            | "select_option"
            | "focus"
            | "type_text"
            | "keypress"
            | "keypress_app"
            | "focus_app"
            | "scroll"
            | "click"
            | "move"
            | "drag"
            | "quit_app"
            | "close_window"
            | "begin_execution_focus"
    )
}
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn trace_now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
        * 1_000.0
}
fn route_trace(request: &Value, route: &str, reason: &str) -> Value {
    let mut record = json!({"at_unix_ms":trace_now_ms(),"pid":std::process::id(),
        "operation":request["operation"],"window":request["target"]["native_id"],"route":route,"reason":reason});
    if reason == "native_keyboard_semantics" {
        record["capability_detail"] = request["_keyboard_capability"].clone();
    }
    record
}
fn trace_route(request: &Value, route: &str, reason: &str) {
    if std::env::var("DTW_INPUT_TRACE").ok().as_deref() == Some("1") {
        emit_input_trace("dtw_input", &route_trace(request, route, reason));
    }
}
fn emit_input_trace(kind: &str, record: &Value) {
    let line = format!("{kind} {record}\n");
    eprint!("{line}");
    // Some hosts discard child stderr on failed tools. An opt-in private file
    // keeps the same bounded, payload-free records independently of the host.
    if let Some(path) = std::env::var_os("DTW_INPUT_TRACE_FILE") {
        use std::os::unix::fs::OpenOptionsExt;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            if file.metadata().is_ok_and(|metadata| metadata.is_file()) {
                let _ = file.write_all(line.as_bytes());
            }
        }
    }
}
pub(super) fn trace_execution_refusal(request: &Value) {
    if std::env::var("DTW_INPUT_TRACE").ok().as_deref() == Some("1") {
        let mut record = route_trace(request, "refused", "execution_scope_preflight");
        record["dispatch"] = json!("not_dispatched");
        emit_input_trace("dtw_input", &record);
    }
}
pub(super) fn remaining(request: &Value) -> Duration {
    Duration::from_millis(
        request["deadline_unix_ms"]
            .as_u64()
            .unwrap_or(0)
            .saturating_sub(now_ms()),
    )
}

struct BackgroundTarget {
    target: Value,
    surface_owner: Value,
    bounds: Value,
    keyboard: bool,
    native_modal: bool,
    foreground: bool,
    deadline: u64,
    failures: RefCell<BackgroundValidationFailures>,
}
#[derive(Default)]
struct BackgroundValidationFailures {
    action: Option<Value>,
    cleanup: Option<Value>,
}
impl BackgroundValidationFailures {
    fn record(&mut self, phase: i32, error: Value) {
        if phase == 0 {
            &mut self.action
        } else {
            &mut self.cleanup
        }
        .get_or_insert(error);
    }
    fn apply(&self, result: &mut Value) {
        // The C callback's integer result controls admission, but cannot carry
        // a native diagnosis. Keep the first action and cleanup causes distinct;
        // later cleanup must never replace the original uncertain action result.
        for (cause, field, detail) in [
            (&self.action, "error", "validation_error"),
            (&self.cleanup, "cleanup_error", "cleanup_validation_error"),
        ] {
            if let Some(cause) = cause {
                if result[field].is_object() {
                    // Focus loss has a stable public stop condition even when
                    // the addressed-event callback carries it through a C ABI.
                    if matches!(
                        cause["error"].as_str(),
                        Some(
                            "focus_changed"
                                | "stale_scene"
                                | "screen_locked"
                                | "desktop_unavailable"
                        )
                    ) {
                        result[field]["code"] = cause["error"].clone();
                    }
                    result[field]["message"] = json!(format!(
                        "{}: {}",
                        cause["error"].as_str().unwrap_or("validation_failed"),
                        cause["message"]
                            .as_str()
                            .unwrap_or("Target validation unavailable")
                    ));
                    result[detail] = cause.clone();
                }
            }
        }
    }
}
extern "C" fn validate_background(context: *mut c_void, phase: i32) -> i32 {
    let target = unsafe { &*(context.cast::<BackgroundTarget>()) };
    if phase == 0 && (TERMINATING.load(Ordering::Relaxed) || now_ms() >= target.deadline) {
        return -1;
    }
    if phase == 2 {
        // Only releases paired with an admitted down use this phase. A closing
        // window must not strand input in its app; a reused PID is never accepted.
        let reply = native(
            &json!({"operation":"validate_input_owner", "app":target.target["app"],
            "surface_owner":target.surface_owner,
            "deadline_unix_ms":now_ms()+150}),
            false,
        );
        if reply.get("error").is_none() && reply["app"] == target.target["app"] {
            return 1;
        }
        let error = if reply["error"].is_string() {
            reply
        } else {
            json!({"error":"app_changed","message":"Original input owner could not be proven"})
        };
        target.failures.borrow_mut().record(phase, error);
        return 0;
    }
    if !matches!(phase, 0 | 1) {
        return -1;
    }
    // Window-key restoration retains the original window proof.
    // Cleanup ignores normal cancellation, focus and geometry changes.
    let check = json!({"operation":if phase == 0 {"validate_background"} else {"validate"},
        "target":target.target,"keyboard":target.keyboard,"step":phase == 0,
        "_execution_foreground":phase == 0 && target.foreground,
        "deadline_unix_ms":if phase == 0 {target.deadline} else {now_ms()+150}});
    let reply = native(&check, false);
    match background_validation(&reply, target, phase) {
        Ok(()) => {
            if phase == 0 && !target.keyboard {
                let Some((x, y)) = super::cua_input::pointer_point() else {
                    return -1;
                };
                let point = native(
                    &json!({"operation":"validate_directed_point","target":target.target,
                    "pid":target.surface_owner["pid"],"surface_owner":target.surface_owner,
                    "window_id":target.target["native_id"],"bounds":target.bounds,
                    "screen_x":x,"screen_y":y,"deadline_unix_ms":target.deadline}),
                    true,
                );
                if point["valid"] != true {
                    target.failures.borrow_mut().record(phase, point);
                    return 0;
                }
            }
            1
        }
        Err(error) => {
            target.failures.borrow_mut().record(phase, error);
            0
        }
    }
}
fn background_validation(
    reply: &Value,
    target: &BackgroundTarget,
    phase: i32,
) -> Result<(), Value> {
    validate_reply(reply, &target.target)?;
    if reply["surface_owner"] != target.surface_owner {
        return Err(
            json!({"error":"target_changed","message":"Addressed surface owner incarnation changed"}),
        );
    }
    if phase == 0 && target.keyboard && native_modal_input(reply)? != target.native_modal {
        // The initial side-effect-free preflight has already selected a route.
        // A later modal transition stops this sequence; it cannot replay input
        // through the foreground route. Paired cleanup uses phases 1/2.
        return Err(json!({"error":"background_route_changed",
            "message":"The modal keyboard context changed during background input; inspect before new work"}));
    }
    if phase == 0 && !target.keyboard && reply["bounds"] != target.bounds {
        return Err(
            json!({"error":"stale_observation","message":"Input window geometry changed; capture again before pointer input"}),
        );
    }
    Ok(())
}

enum BackgroundAttempt {
    NotApplicable,
    Declined(String),
    Completed(Value),
}

fn delivery(route: Option<&str>, reason: Option<&str>) -> Value {
    let mut value = json!({"route":route});
    if let Some(reason) = reason {
        value["reason"] = json!(reason);
    }
    value
}

fn record_input_scope_cleanup(result: &mut Value, cleanup: Value) {
    if cleanup.get("error").is_some() {
        result["cleanup_error"] = cleanup;
    } else if cleanup["ended"] != true {
        result["cleanup_error"] =
            json!({"error":"invalid_response","message":"Input scope did not end"});
    }
}

fn click_can_follow_focus(result: &Value) -> bool {
    result["dispatch"] == "dispatched" && result.get("error").is_none()
}

pub(super) fn frame_focus_refusal() -> Value {
    rejected(
        json!({"error":"stale_scene","message":"The checked image cannot authorize a focus change. Inspect the target again before input"}),
        "click",
    )
}

/// A decline is an explicit, side-effect-free preflight result. An unknown or
/// dispatched result never selects another route, even with a malformed flag.
fn background_result(mut result: Value, allow_fallback: bool) -> BackgroundAttempt {
    if allow_fallback {
        if let Some(reason) = super::input_route::fallback_reason(&result) {
            return BackgroundAttempt::Declined(reason.code().into());
        }
    }
    if result["error"].is_object() {
        result["message"] = result["error"]["message"].clone();
        result["error"] = result["error"]["code"].clone();
    }
    result["evidence"] = json!("unverified");
    let menu = result["transport"] == "ax_menu_equivalent";
    result["route"] = json!(if menu {
        "cua_ax_menu"
    } else {
        "cua_pid_window"
    });
    result["delivery"] = delivery(
        Some("background"),
        Some(if menu {
            "native_menu_equivalent"
        } else {
            "background_supported"
        }),
    );
    BackgroundAttempt::Completed(result)
}

fn native_modal_input(validation: &Value) -> Result<bool, Value> {
    validation["background_requires_foreground"]
        .as_bool()
        .ok_or_else(
            || json!({"error":"invalid_response","message":"Missing native modal input preflight"}),
        )
        .map(|modal| modal || validation["native_open_panel"] == true)
}

fn native_point_press(
    request: &Value,
    x: f64,
    y: f64,
    send: impl FnOnce(&Value, bool) -> Value,
) -> Value {
    let mut press = request.clone();
    press["operation"] = json!("try_native_point_press");
    press["screen_x"] = json!(x);
    press["screen_y"] = json!(y);
    // NativeStore owns AX actions and this process's bound target. The scene
    // extension is a separate entry point for SCK and pointer presentation.
    send(&press, false)
}

fn middle_click_candidate(request: &Value) -> bool {
    request["operation"] == "click"
        && request["button"] == "middle"
        && request.get("count").is_none_or(|count| count == 1)
}

fn background(
    request: &mut Value,
    leased: &mut bool,
    scene_worker: bool,
    native: impl Fn(&Value, bool) -> Value,
) -> BackgroundAttempt {
    let op = request["operation"].as_str().unwrap_or("").to_owned();
    if !matches!(
        op.as_str(),
        "click" | "move" | "drag" | "scroll" | "type_text" | "keypress"
    ) {
        return BackgroundAttempt::NotApplicable;
    }
    let keyboard = matches!(op.as_str(), "type_text" | "keypress");
    let middle_click = middle_click_candidate(request);
    // Once a script owns foreground, keep its keyboard on the existing native
    // foreground route. PID events can still be ignored by remote/modal views
    // even while their app is active. This grants no activation or reacquisition.
    if super::input_route::owned_foreground_keyboard(&op, request["_execution_foreground"] == true)
    {
        return BackgroundAttempt::Declined("owned_foreground_keyboard".into());
    }
    let mut check = json!({"operation":"validate_background","target":request["target"],
        "keyboard":keyboard,"consume":true,"_execution_foreground":request["_execution_foreground"] == true,
        "pointer_operation":op,"pointer_button":request["button"],
        "pointer_point":if op == "drag" { json!([request["path"][0]["x"],request["path"][0]["y"]]) }
            else { json!([request["screen_x"],request["screen_y"]]) },
        "deadline_unix_ms":request["deadline_unix_ms"]});
    if request["_frame_check"] == true && !middle_click {
        check["_frame_check"] = json!(true);
    }
    if op == "type_text" && (request.get("binding").is_some() || request.get("element").is_some()) {
        check["binding"] = request["binding"].clone();
        check["element"] = request["element"].clone();
    }
    if keyboard && request["_use_confirmed_editor"] == true {
        check["_use_confirmed_editor"] = json!(true);
    }
    let before = native(&check, false);
    if let Err(error) = validate_reply(&before, &request["target"]) {
        return BackgroundAttempt::Completed(rejected(error, &op));
    }
    if request["_frame_check"] == true && before["pointer_key_window_required"] == true {
        return BackgroundAttempt::Completed(frame_focus_refusal());
    }
    request["surface_owner"] = before["surface_owner"].clone();
    if request.get("bounds").is_some() && request["bounds"] != before["bounds"] {
        return BackgroundAttempt::Completed(rejected(
            json!({"error":"stale_observation","message":"Window geometry changed; capture again before input"}),
            &op,
        ));
    }
    let bounds = before["bounds"].as_array().unwrap();
    let left = bounds[0].as_f64().unwrap();
    let top = bounds[1].as_f64().unwrap();
    let width = bounds[2].as_f64().unwrap();
    let height = bounds[3].as_f64().unwrap();
    let x = request["screen_x"].as_f64().unwrap_or(left + width / 2.0);
    let y = request["screen_y"].as_f64().unwrap_or(top + height / 2.0);
    if !x.is_finite()
        || !y.is_finite()
        || x < left
        || y < top
        || x >= left + width
        || y >= top + height
    {
        return BackgroundAttempt::Completed(rejected(
            json!({"error":"invalid_point","message":"Input point must be inside the current target window"}),
            &op,
        ));
    }
    if !keyboard {
        let point_press = op == "click"
            && request["button"].as_str().unwrap_or("left") == "left"
            && request["count"].as_u64().unwrap_or(1) == 1;
        let inset_sheet = before["inset_sheet"] == true;
        if inset_sheet && !point_press {
            return BackgroundAttempt::Completed(rejected(
                json!({"error":"unsupported_capability","message":"This sheet requires an unmodified single click on a verified button"}),
                &op,
            ));
        }
        if point_press && (inset_sheet || before["input_framework"] == "appkit") {
            if !scene_worker {
                return BackgroundAttempt::Completed(rejected(
                    json!({"error":"invalid_request","message":"Pointer input needs its scene owner"}),
                    &op,
                ));
            }
            if let Err(error) = admit_scene(request, leased) {
                return BackgroundAttempt::Completed(rejected(error, &op));
            }
            let mut selected = native_point_press(request, x, y, &native);
            if selected["native_point"] != false {
                let route = if inset_sheet || selected["point_kind"] == "sheet" {
                    "native_sheet_point"
                } else {
                    "native_menu_point"
                };
                trace_route(request, "native", route);
                selected["delivery"] = delivery(Some("semantic"), Some(route));
                return BackgroundAttempt::Completed(selected);
            }
            if inset_sheet {
                return BackgroundAttempt::Completed(rejected(
                    json!({"error":"semantic_window_unavailable","message":"No verified sheet button for this point"}),
                    &op,
                ));
            }
        }
        if op == "drag" && before["surface_owner"]["pid"] == request["target"]["app"]["pid"] {
            let mut movement = request.clone();
            movement["operation"] = json!("try_native_window_move");
            movement["pid"] = before["surface_owner"]["pid"].clone();
            movement["window_id"] = request["target"]["native_id"].clone();
            let mut moved = native(&movement, true);
            if moved["native_move"] != false {
                trace_route(request, "native", "window_position");
                moved["delivery"] = delivery(Some("semantic"), Some("native_window_position"));
                return BackgroundAttempt::Completed(moved);
            }
        }
        request["screen_x"] = json!(x);
        request["screen_y"] = json!(y);
        request["_pointer_bounds"] = before["bounds"].clone();
    }
    if keyboard && before["surface_owner"]["pid"] != request["target"]["app"]["pid"] {
        // Preserve the independently proven owner for foreground capture and
        // pointer presentation, without changing the logical app identity.
        // CUA cannot direct input to a different process on this app's behalf.
        return BackgroundAttempt::Declined("associated_process_keyboard".into());
    }
    let native_modal = if keyboard {
        match native_modal_input(&before) {
            Ok(modal) => modal,
            Err(error) => return BackgroundAttempt::Completed(rejected(error, &op)),
        }
    } else {
        false
    };
    if op == "keypress" && before["inset_sheet"] == true {
        let mut cancel = request.clone();
        cancel["operation"] = json!("try_sheet_cancel");
        let mut result = native(&cancel, false);
        if result["native_cancel"] != false {
            trace_route(request, "native", "native_sheet_cancel");
            result["delivery"] = delivery(Some("semantic"), Some("native_sheet_cancel"));
            return BackgroundAttempt::Completed(result);
        }
    }
    // Remote file panels consume session keyboard events. An inset sheet's CG
    // backing ID also cannot address its AX keyboard receiver. Use the exact
    // foreground focus route before priming a key window or posting a payload.
    if keyboard && (before["native_open_panel"] == true || before["inset_sheet"] == true) {
        return BackgroundAttempt::Declined("native_modal_keyboard".into());
    }
    let mut directed_chrome_hover = false;
    if !keyboard {
        let framework = before["input_framework"].as_str().unwrap_or("unknown");
        let button = request["button"].as_str().unwrap_or("left");
        let chrome_hover = (op == "move" && framework == "chromium")
            .then(|| before["chrome_web_hover"].as_str())
            .flatten();
        // Chrome's needs-focus rung revalidates as directed before posting,
        // so it has the same transport requirements as an already-ready hover.
        let pointer_available =
            super::cua_input::pointer_available(super::cua_input::pointer_needs_focus_record(
                &op,
                button,
                framework,
                matches!(chrome_hover, Some("directed" | "needs_focus")),
            ));
        if middle_click && (before["ordinary_appkit_middle_receiver"] != true || !pointer_available)
        {
            // No preparation or payload has run. Preserve the existing visible
            // middle-click path (which never grants activation).
            return BackgroundAttempt::Declined("exact_visible_click".into());
        }
        if op == "click"
            && before["native_open_panel"] == true
            && request["button"].as_str().unwrap_or("left") == "left"
            && request["count"].as_u64().unwrap_or(1) == 1
        {
            return BackgroundAttempt::Declined("native_open_panel_click".into());
        }
        if before["pointer_key_window_required"] == true && request["_execution_foreground"] != true
        {
            // Clean preflight only. Once the script owns its key window, retry
            // the original CUA addressed payload without a real-pointer warp.
            return BackgroundAttempt::Declined("native_pointer_key_window".into());
        }
        directed_chrome_hover = chrome_hover == Some("directed") && pointer_available;
        if request["_require_directed_chrome_hover"] == true && !directed_chrome_hover {
            return BackgroundAttempt::Completed(rejected(
                json!({"error":"target_changed","message":"Directed Chrome hover is no longer available after focus preparation"}),
                &op,
            ));
        }
        if !directed_chrome_hover {
            if chrome_hover == Some("needs_focus")
                && pointer_available
                && request["_defer_foreground"] == true
                && request["_execution_foreground"] != true
            {
                return BackgroundAttempt::Declined(super::input_route::CHROME_HOVER_FOCUS.into());
            }
            if let Some(reason) = super::input_route::pointer_reason(&op, framework) {
                return BackgroundAttempt::Declined(reason.code().into());
            }
        }
        if !pointer_available {
            return BackgroundAttempt::Declined(
                super::input_route::PhysicalReason::MissingAddressedApi
                    .code()
                    .into(),
            );
        }
        if !scene_worker {
            return BackgroundAttempt::Completed(rejected(
                json!({"error":"invalid_request","message":"Pointer input needs its scene owner"}),
                &op,
            ));
        }
        if let Err(error) = admit_scene(request, leased) {
            return BackgroundAttempt::Completed(rejected(error, &op));
        }
    }
    let mut input = json!({"operation":op,"pid":if keyboard {request["target"]["app"]["pid"].clone()} else {before["surface_owner"]["pid"].clone()},
        "window_id":request["target"]["native_id"],"deadline_unix_ms":request["deadline_unix_ms"],
        "input_framework":before["input_framework"].as_str().unwrap_or("unknown"),"native_modal":native_modal,
        "directed_chrome_hover":directed_chrome_hover,
        "screen_x":x,"screen_y":y,"window_x":x-left,"window_y":y-top});
    if request["_frame_check"] == true {
        input["frame_check"] = json!(true);
    }
    for key in ["count", "button", "delta_x", "delta_y", "text", "keys"] {
        if let Some(value) = request.get(key) {
            input[key] = value.clone();
        }
    }
    if let Some(path) = request.get("path").and_then(Value::as_array) {
        input["path"] = Value::Array(path.iter().map(|p| json!([p["x"], p["y"]])).collect());
    }
    let mut target = BackgroundTarget {
        target: request["target"].clone(),
        surface_owner: before["surface_owner"].clone(),
        bounds: before["bounds"].clone(),
        keyboard,
        native_modal,
        foreground: request["_execution_foreground"] == true,
        deadline: request["deadline_unix_ms"].as_u64().unwrap_or(0),
        failures: RefCell::default(),
    };
    let _presentation = (!keyboard).then(|| {
        super::pointer_presentation::Scope::new(
            request,
            &before["bounds"],
            super::overlay::PointerRoute::Background,
        )
    });
    trace_route(
        request,
        "addressed",
        if directed_chrome_hover {
            "focused_chrome_web_hover"
        } else {
            "pid_window_event"
        },
    );
    let mut result = super::cua_input::call(
        &input.to_string(),
        (&mut target as *mut BackgroundTarget).cast(),
        validate_background,
    );
    if result["transport"] == "ax_menu_equivalent" {
        trace_route(request, "native", "ax_menu_equivalent");
    }
    target.failures.borrow().apply(&mut result);
    if result["capability_evidence"] == "native_keyboard_semantics" {
        request["_keyboard_capability"] = result["capability_detail"].clone();
    }
    if let Some(error) = super::scroll_guard::failure() {
        if result["error"].is_object() {
            result["error"]["code"] = error["error"].clone();
            result["error"]["message"] = error["message"].clone();
            result["anchor_error"] = error;
        }
    }
    // An addressed middle attempt is terminal, even if its primer alone posted
    // or the addressed transport became unavailable after preflight.
    background_result(result, !directed_chrome_hover && !middle_click)
}

fn dispatch(request: Value, leased: &mut bool, scene_worker: bool) -> Value {
    let restricted = request["_passive_read"] == true;
    if restricted && !passive_operation(&request) {
        return json!({"error":"observation_only","message":super::PASSIVE_DENIAL,
            "dispatch":"not_dispatched","evidence":"unverified"});
    }
    let _execution = super::execution_guard::Scope::new(&request, remaining(&request), || {
        TERMINATING.load(Ordering::Relaxed)
    });
    let proofs = super::associated_proof::Scope::new(
        scene_worker && *leased,
        remaining(&request),
        restricted,
    );
    let mut result = dispatch_request(request, leased, scene_worker, |call, scene| {
        if restricted && call["_passive_read"] != true {
            // Include any helper reads synthesized inside this worker.
            let mut tightened = call.clone();
            tightened["_passive_read"] = json!(true);
            return native(&tightened, scene);
        }
        native(call, scene)
    });
    proofs.finish(&mut result);
    if let Some(error) = super::execution_guard::failure() {
        result["error"] = error["error"].clone();
        result["message"] = error["message"].clone();
    }
    result
}

fn dispatch_request(
    mut request: Value,
    leased: &mut bool,
    scene_worker: bool,
    native: impl Fn(&Value, bool) -> Value,
) -> Value {
    let _anchor = super::scroll_guard::Scope::new(&request, remaining(&request), || {
        TERMINATING.load(Ordering::Relaxed)
    });
    let op = request["operation"].as_str().unwrap_or("").to_owned();
    let op = op.as_str();
    if op == "launch_app" {
        let Some(key) = request["application_key"]
            .as_str()
            .filter(|key| key.starts_with('/'))
        else {
            return rejected(
                json!({"error":"invalid_request","message":"Missing canonical launch target"}),
                op,
            );
        };
        let _coordination = match scene_lease::lock_coordination(
            scene_lease::InputCoordination::Foreground,
            remaining(&request),
        ) {
            Ok(lease) => lease,
            Err(message) => {
                return rejected(json!({"error":"native_input_busy","message":message}), op)
            }
        };
        let _launch = match scene_lease::lock_application(key, remaining(&request)) {
            Ok(lease) => lease,
            Err(message) => {
                return rejected(json!({"error":"native_input_busy","message":message}), op)
            }
        };
        if TERMINATING.load(Ordering::Relaxed) || remaining(&request).is_zero() {
            return rejected(
                json!({"error":"native_stopping","message":"Launch admission is closed"}),
                op,
            );
        }
        return native(&request, false);
    }
    if matches!(op, "keypress_app" | "focus_app") {
        let (Some(pid), Some(birth)) = (
            request["target"]["app"]["pid"]
                .as_u64()
                .and_then(|p| u32::try_from(p).ok()),
            request["target"]["app"]["generation"].as_u64(),
        ) else {
            return rejected(
                json!({"error":"invalid_request","message":"Missing application shortcut identity"}),
                op,
            );
        };
        let _coordination = match scene_lease::lock_coordination(
            scene_lease::InputCoordination::Foreground,
            remaining(&request),
        ) {
            Ok(v) => v,
            Err(message) => {
                return rejected(json!({"error":"native_input_busy","message":message}), op)
            }
        };
        let _instance = match scene_lease::lock_instance(pid, birth, remaining(&request)) {
            Ok(v) => v,
            Err(message) => {
                return rejected(json!({"error":"native_input_busy","message":message}), op)
            }
        };
        let _input = match scene_lease::lock_input(remaining(&request)) {
            Ok(v) => v,
            Err(message) => {
                return rejected(json!({"error":"native_input_busy","message":message}), op)
            }
        };
        if TERMINATING.load(Ordering::Relaxed) || remaining(&request).is_zero() {
            return rejected(
                json!({"error":"native_stopping","message":"Application shortcut admission closed"}),
                op,
            );
        }
        return native(&request, false);
    }
    if op == "prove_associated_surface" {
        if !scene_worker {
            return json!({"error":"invalid_request","message":"Association pixels require a short-lived Scene owner"});
        }
        if let Err(error) = admit_scene(&request, leased) {
            return error;
        }
        // This private read uses exact request identity and geometry directly;
        // it never inventories windows or recursively starts another helper.
        return native(&request, true);
    }
    if matches!(op, "capture" | "click" | "move" | "drag" | "scroll") && !scene_worker {
        return rejected(
            json!({"error":"invalid_request","message":"Scene operations require a short-lived scene owner"}),
            op,
        );
    }
    if op == "click"
        && request
            .get("modifiers")
            .is_some_and(|modifiers| !modifiers.as_array().is_some_and(Vec::is_empty))
    {
        return rejected(
            json!({"error":"unsupported_capability","message":"Modified clicks can change macOS session modifier state"}),
            op,
        );
    }
    let instance = if input_operation(op) {
        let (Some(pid), Some(generation)) = (
            request["target"]["app"]["pid"]
                .as_u64()
                .and_then(|pid| u32::try_from(pid).ok()),
            request["target"]["app"]["generation"].as_u64(),
        ) else {
            return rejected(
                json!({"error":"invalid_request","message":"Missing native app identity"}),
                op,
            );
        };
        Some((pid, generation))
    } else {
        None
    };
    // A directed route first shares coordination with independent background
    // mutations. Known foreground routes enter exclusively from the start.
    let middle_click = op == "click" && request["button"] == "middle";
    let known_visible_click = middle_click && !middle_click_candidate(&request);
    let known_foreground = known_visible_click
        || matches!(
            op,
            "focus" | "begin_execution_focus" | "show_menu" | "select_option"
        );
    let mut coordination = if instance.is_some() {
        let mode = if known_foreground {
            scene_lease::InputCoordination::Foreground
        } else {
            scene_lease::InputCoordination::Background
        };
        match scene_lease::lock_coordination(mode, remaining(&request)) {
            Ok(lease) => Some(lease),
            Err(message) => {
                return rejected(json!({"error":"native_input_busy","message":message}), op)
            }
        }
    } else {
        None
    };
    let mut instance_lease = if let Some((pid, generation)) = instance {
        let left = remaining(&request);
        if left.is_zero() || TERMINATING.load(Ordering::Relaxed) {
            return rejected(
                json!({"error":"deadline_exceeded","message":"Input deadline elapsed before instance admission"}),
                op,
            );
        }
        match scene_lease::lock_instance(pid, generation, left) {
            Ok(lease) => Some(lease),
            Err(message) => {
                return rejected(json!({"error":"native_input_busy","message":message}), op)
            }
        }
    } else {
        None
    };
    if TERMINATING.load(Ordering::Relaxed) {
        return rejected(
            json!({"error":"native_stopping","message":"Input admission is closed"}),
            op,
        );
    }
    if op == "begin_execution_focus" {
        let _input = match scene_lease::lock_input(remaining(&request)) {
            Ok(lease) => lease,
            Err(message) => {
                return rejected(json!({"error":"native_input_busy","message":message}), op)
            }
        };
        return native(&request, false);
    }
    // Only a single unmodified middle click can try the narrow addressed route.
    let foreground_reason = if known_visible_click {
        Some("exact_visible_click".to_owned())
    } else {
        match background(&mut request, leased, scene_worker, &native) {
            BackgroundAttempt::Completed(result) => return result,
            BackgroundAttempt::Declined(reason) => Some(reason),
            BackgroundAttempt::NotApplicable if op == "focus" => Some("explicit_focus".to_owned()),
            BackgroundAttempt::NotApplicable => None,
        }
    };
    // Physical delivery can still use an already-focused window. It cannot
    // activate a window or request a second attempt after the frame comparison.
    let frame_check = op == "click" && request["_frame_check"] == true;
    if !frame_check
        && !middle_click
        && request["_defer_foreground"] == true
        && request["_execution_foreground"] != true
    {
        if let Some(reason) = &foreground_reason {
            return json!({"dispatch":"not_dispatched","evidence":"unverified",
                "foreground_plan":{"reason":reason,"visual":super::input_route::plan_visual(reason, op),
                    "capability_detail":request["_keyboard_capability"]}});
        }
    }
    let physical = matches!(
        op,
        "focus" | "type_text" | "keypress" | "scroll" | "click" | "move" | "drag"
    );
    if physical && !known_foreground {
        // A background preflight may have inspected an associated surface in
        // its proof child. Reap that Scene owner before waiting for exclusive
        // coordination: a peer can hold coordination while waiting for Scene.
        if let Err(error) = super::associated_proof::flush() {
            return rejected(error, op);
        }
        // background() declined before preparation/input. Never upgrade a shared
        // lease in place or wait for coordination while holding an instance lock:
        // a peer foreground transaction could be waiting for that same instance.
        drop(instance_lease.take());
        drop(coordination.take());
        coordination = match scene_lease::lock_coordination(
            scene_lease::InputCoordination::Foreground,
            remaining(&request),
        ) {
            Ok(lease) => Some(lease),
            Err(message) => {
                return rejected(json!({"error":"native_input_busy","message":message}), op)
            }
        };
        if let Some((pid, generation)) = instance {
            instance_lease = match scene_lease::lock_instance(pid, generation, remaining(&request))
            {
                Ok(lease) => Some(lease),
                Err(message) => {
                    return rejected(json!({"error":"native_input_busy","message":message}), op)
                }
            };
        }
    }
    if TERMINATING.load(Ordering::Relaxed) {
        return rejected(
            json!({"error":"native_stopping","message":"Input admission is closed"}),
            op,
        );
    }
    if physical && remaining(&request).is_zero() {
        return rejected(
            json!({"error":"deadline_exceeded","message":"Input deadline elapsed while waiting for native resources"}),
            op,
        );
    }
    // prepare_foreground / dispatch_owned revalidate the original native target
    // after the lock handover. Only an actual physical route takes the HID lease.
    let _input = if physical {
        match scene_lease::lock_input(remaining(&request)) {
            Ok(lease) => Some(lease),
            Err(message) => {
                return rejected(json!({"error":"native_input_busy","message":message}), op)
            }
        }
    } else {
        None
    };
    if physical {
        trace_route(
            &request,
            if matches!(op, "click" | "move" | "drag" | "scroll") {
                "foreground"
            } else {
                "activated"
            },
            foreground_reason.as_deref().unwrap_or("explicit_focus"),
        );
        // Physical pointer input alone never grants application activation. Native
        // preparation and the eventual focus check both enforce this flag, so
        // losing foreground after preflight cannot turn hover into activation.
        request["_allow_activation"] = json!(
            !frame_check
                && !middle_click
                && request["_execution_foreground"] != true
                && super::input_route::allows_activation(
                    foreground_reason.as_deref().unwrap_or("explicit_focus")
                )
        );
        // Coordinate input need not depend on AX. Keyboard and explicit focus
        // retain exact-window and editing-destination validation on every down.
        request["visual"] = json!(super::input_route::visual_focus(op));
        let mut prepare = request.clone();
        prepare["operation"] = json!("prepare_foreground");
        // Hover leaves the pointer on its target after the event sequence.
        if op == "move" {
            prepare.as_object_mut().unwrap().remove("screen_x");
            prepare.as_object_mut().unwrap().remove("screen_y");
        }
        let prepared = native(&prepare, false);
        if prepared.get("error").is_some() {
            let mut result = rejected(prepared, op);
            result["delivery"] = delivery(None, foreground_reason.as_deref());
            return result;
        }
        if matches!(op, "click" | "move" | "drag" | "scroll") {
            // Presentation uses the most recent native proof after focus/lease
            // handover. Input still performs its own target validation below.
            request["surface_owner"] = prepared["surface_owner"].clone();
            request["_pointer_bounds"] = prepared["bounds"].clone();
        }
    }
    let _presentation = matches!(op, "click" | "move" | "drag" | "scroll").then(|| {
        super::pointer_presentation::Scope::new(
            &request,
            &request["_pointer_bounds"],
            super::overlay::PointerRoute::Foreground,
        )
    });
    let semantic_action = matches!(
        op,
        "press" | "set_value" | "invoke_menu" | "show_menu" | "select_option"
    );
    if semantic_action {
        trace_route(&request, "native", "ax_action");
    }
    let mut result = dispatch_owned(request, leased, scene_worker, &native);
    if physical {
        result["delivery"] = delivery(Some("foreground"), foreground_reason.as_deref());
    } else if semantic_action {
        result["delivery"] = delivery(Some("semantic"), Some("native_semantic_action"));
    }
    if physical && op != "focus" {
        let cleanup = native(&json!({"operation":"end_input_scope"}), false);
        record_input_scope_cleanup(&mut result, cleanup);
    }
    drop(_input);
    drop(instance_lease);
    drop(coordination);
    result
}
fn dispatch_owned(
    mut request: Value,
    leased: &mut bool,
    scene_worker: bool,
    native: impl Fn(&Value, bool) -> Value,
) -> Value {
    let op = request["operation"].as_str().unwrap_or("").to_owned();
    if !matches!(
        op.as_str(),
        "capture" | "click" | "move" | "drag" | "scroll"
    ) {
        return native(&request, false);
    }
    if !scene_worker {
        return rejected(
            json!({"error":"invalid_request",
            "message":"Scene operations require a short-lived scene owner"}),
            &op,
        );
    }
    let check = json!({"operation":"validate","target":request["target"],"deadline_unix_ms":request["deadline_unix_ms"]});
    let before = native(&check, false);
    if let Err(error) = validate_reply(&before, &request["target"]) {
        return rejected(error, &op);
    }
    if let Err(error) = admit_scene(&request, leased) {
        return rejected(error, &op);
    }
    request["pid"] = before["surface_owner"]["pid"].clone();
    request["surface_owner"] = before["surface_owner"].clone();
    request["window_id"] = request["target"]["native_id"].clone();
    if request.get("_visual_probe").is_some() {
        request["_confirmed_bounds"] = before["bounds"].clone();
    }
    if matches!(op.as_str(), "click" | "move" | "drag") {
        let mut focus = request.clone();
        focus["operation"] = json!("focus");
        let raised = native(&focus, false);
        // This physical focus path proves process/CG ownership without needing
        // AX children. Failed or uncertain activation never becomes a click.
        if !click_can_follow_focus(&raised) {
            return raised;
        }
    }
    // Scroll establishes focus and posts its wheel event in the same input
    // transaction, but shares Scene.swift's SCK transparency proof. Keep SCK
    // in this short-lived owner and retain both scene/input leases until exit.
    let mut result = native(&request, op != "scroll");
    if matches!(op.as_str(), "click" | "move" | "drag" | "scroll") {
        return result;
    }
    if result.get("error").is_some() {
        return result;
    }
    let after = native(&check, false);
    if let Err(error) = validate_reply(&after, &request["target"]) {
        return error;
    }
    if let Some(error) = capture_snapshot_error(
        &before,
        &after,
        &result["bounds"],
        super::CaptureGeometryStage::Scene,
    ) {
        return error;
    }
    result["target"] = after["target"].clone();
    result
}

fn admit_scene(request: &Value, leased: &mut bool) -> Result<(), Value> {
    if !*leased {
        // Bootstrap/foreground preparation can prove an association before this
        // process has an SCK client. Its child must exit before taking this lock.
        super::associated_proof::flush()?;
        if stopping() {
            return Err(json!({"error":"native_stopping","message":"Scene admission is closed"}));
        }
        let left = remaining(request);
        if left.is_zero() {
            return Err(
                json!({"error":"deadline_exceeded","message":"Scene operation deadline expired before admission"}),
            );
        }
        let lease = scene_lease::lock_scene(left)
            .map_err(|message| json!({"error":"native_scene_busy","message":message}))?;
        // File ownership deliberately lasts until process exit/SCK teardown,
        // not merely until the asynchronous frame callback returns.
        std::mem::forget(lease);
        *leased = true;
    }
    if stopping() || remaining(request).is_zero() {
        return Err(
            json!({"error":if stopping() {"native_stopping"} else {"deadline_exceeded"},
            "message":"Scene admission ended before proof or input"}),
        );
    }
    super::associated_proof::use_local();
    Ok(())
}
fn rejected(mut result: Value, operation: &str) -> Value {
    if input_operation(operation)
        || matches!(
            operation,
            "launch_app" | "try_native_point_press" | "try_sheet_cancel" | "try_native_window_move"
        )
    {
        result["dispatch"] = json!("not_dispatched");
        result["evidence"] = json!("unverified");
    }
    result
}
fn valid_bounds(bounds: &Value) -> bool {
    bounds.as_array().is_some_and(|a| {
        a.len() == 4
            && a.iter().all(|n| n.as_f64().is_some_and(|f| f.is_finite()))
            && a[2].as_f64().unwrap() > 0.0
            && a[3].as_f64().unwrap() > 0.0
    })
}

// Both snapshots have already passed validate_reply. Identity takes precedence
// over geometry: a replaced owner must never become a capture retry hint.
pub(super) fn capture_snapshot_error(
    before: &Value,
    after: &Value,
    frame_bounds: &Value,
    stage: super::CaptureGeometryStage,
) -> Option<Value> {
    if before["target"] != after["target"] || before["surface_owner"] != after["surface_owner"] {
        return Some(json!({"error":"target_changed",
            "message":"Window identity or surface owner changed during capture validation"}));
    }
    if !valid_bounds(frame_bounds) {
        return Some(json!({"error":"invalid_response","message":"Invalid capture frame bounds"}));
    }
    if before["bounds"] != after["bounds"] || frame_bounds != &after["bounds"] {
        return Some(stage.reply());
    }
    None
}

pub(super) fn validate_reply(reply: &Value, target: &Value) -> Result<(), Value> {
    if reply["error"].is_string() {
        return Err(reply.clone());
    }
    if !reply.is_object()
        || reply.get("error").is_some()
        || &reply["target"] != target
        || !target.is_object()
        || !valid_bounds(&reply["bounds"])
        || !reply["surface_owner"]["pid"]
            .as_u64()
            .is_some_and(|pid| pid > 0 && pid <= i32::MAX as u64)
        || !reply["surface_owner"]["generation"]
            .as_u64()
            .is_some_and(|birth| birth > 0)
    {
        return Err(
            json!({"error":"invalid_response","message":"Incomplete native target validation"}),
        );
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passive_workers_refuse_effects_before_dispatch_and_keep_cleanup_available() {
        for op in [
            "catalog",
            "discover_apps",
            "resolve_app",
            "application_exited",
            "validate",
            "windows",
            "bind_window",
            "observe",
            "observe_next",
            "read_text",
            "group_hints",
            "visual_sample",
            "probe_window_state",
            "capture",
            "release",
            "end_input_scope",
            "end_execution",
        ] {
            assert!(passive_operation(&json!({"operation":op})), "{op}");
        }
        for op in [
            "prove_associated_surface",
            "launch_app",
            "quit_app",
            "close_window",
            "focus",
            "focus_app",
            "keypress",
            "keypress_app",
            "press",
            "type_text",
            "set_value",
            "show_menu",
            "invoke_menu",
            "select_option",
            "scroll",
            "click",
            "drag",
            "move",
            "prepare_foreground",
            "begin_execution_focus",
            "validate_background",
            "try_native_point_press",
            "try_sheet_cancel",
            "try_native_window_move",
            "future_operation",
        ] {
            assert!(!passive_operation(&json!({"operation":op})), "{op}");
            for scene in [false, true] {
                let mut leased = false;
                let result = dispatch(
                    json!({"operation":op,"_passive_read":true}),
                    &mut leased,
                    scene,
                );
                assert_eq!(result["error"], "observation_only");
                assert_eq!(result["dispatch"], "not_dispatched");
                assert!(!leased);
            }
        }
        for flag in [
            "_defer_foreground",
            "_execution_guard",
            "_cursor_endpoint",
            "_visual_probe",
        ] {
            assert!(!passive_operation(
                &json!({"operation":"capture",(flag):true})
            ));
        }
    }

    #[test]
    fn lock_blocks_new_work_without_stranding_cleanup_or_reporting_empty_views() {
        for op in [
            "windows",
            "observe",
            "observe_next",
            "read_text",
            "group_hints",
            "visual_sample",
            "capture",
            "launch_app",
            "focus",
            "press",
            "type_text",
            "click",
            "begin_execution_focus",
            "validate_background",
            "drag",
        ] {
            assert!(desktop_refusal(op, || 0).is_none());
            let refused = desktop_refusal(op, || 1).unwrap();
            assert_eq!(refused["error"], "screen_locked");
            if input_operation(op) || op == "launch_app" {
                assert_eq!(refused["dispatch"], "not_dispatched");
            }
            assert_eq!(
                desktop_refusal(op, || -1).unwrap()["error"],
                "desktop_unavailable"
            );
        }
        for op in [
            "validate_input_owner",
            "validate",
            "release",
            "end_input_scope",
            "end_execution",
            "catalog",
            "discover_apps",
        ] {
            assert!(desktop_refusal(op, || panic!("unnecessary session read for {op}")).is_none());
        }
    }

    #[test]
    fn automatic_editor_preflight_checks_select_all_and_typing_before_any_payload() {
        for operation in ["keypress", "type_text"] {
            let request = json!({"operation":operation,"_use_confirmed_editor":true,
                "target":{"app":{"pid":std::process::id(),"generation":700}},
                "deadline_unix_ms":now_ms()+3000});
            let result = dispatch_request(request, &mut false, false, |check, _| {
                assert_eq!(check["operation"], "validate_background");
                assert_eq!(check["_use_confirmed_editor"], true);
                assert!(check.get("binding").is_none());
                json!({"error":"focus_changed","message":"field changed"})
            });
            assert_eq!(result["dispatch"], "not_dispatched");
            assert_eq!(result["error"], "focus_changed");
        }
    }

    #[test]
    fn targeted_typing_passes_the_exact_binding_without_payload_to_preflight() {
        let request = json!({"operation":"type_text","binding":"bound","element":8,"text":"test",
            "target":{"app":{"pid":23,"generation":456}},"deadline_unix_ms":now_ms()+3000});
        let reply = dispatch_request(request, &mut false, false, |check, _| {
            assert_eq!(check["operation"], "validate_background");
            assert_eq!(check["binding"], "bound");
            assert_eq!(check["element"], 8);
            assert!(check.get("text").is_none());
            json!({"error":"focus_changed","message":"field changed"})
        });
        assert_eq!(reply["dispatch"], "not_dispatched");
        assert_eq!(reply["error"], "focus_changed");
    }

    #[test]
    fn middle_click_uses_exact_visible_input_or_stops_before_payload() {
        let target = json!({"app":{"pid":7,"generation":8},"native_id":9});
        let bounds = json!([10, 20, 100, 100]);
        let owner = json!({"pid":7,"generation":8});
        for modifiers in [None, Some(json!([]))] {
            for visible in [false, true] {
                let mut request = json!({"operation":"click","target":target,"bounds":bounds,
                    "screen_x":42.5,"screen_y":60.0,"button":"middle",
                    "count":2,"_defer_foreground":true,"deadline_unix_ms":now_ms() + 3000});
                if let Some(modifiers) = &modifiers {
                    request["modifiers"] = modifiers.clone();
                }
                let mut leased = true;
                let seen = RefCell::new(Vec::new());
                let reply = dispatch_request(request, &mut leased, true, |sent, scene| {
                    let op = sent["operation"].as_str().unwrap();
                    seen.borrow_mut().push(op.to_owned());
                    match op {
                        "prepare_foreground" => {
                            assert!(!scene);
                            assert_eq!(sent["_allow_activation"], false);
                            assert_eq!(sent["visual"], true);
                            if !visible {
                                return json!({"error":"focus_changed","message":"Foreground required"});
                            }
                            json!({"prepared":true,"bounds":bounds,"surface_owner":owner})
                        }
                        "validate" => {
                            json!({"target":target,"bounds":bounds,"surface_owner":owner})
                        }
                        "focus" => {
                            assert_eq!(sent["_allow_activation"], false);
                            json!({"dispatch":"dispatched","evidence":"confirmed","postcondition":"window_focused"})
                        }
                        "click" => {
                            assert!(scene);
                            assert_eq!(sent["button"], "middle");
                            assert_eq!(sent.get("modifiers"), modifiers.as_ref());
                            assert_eq!(sent["count"], 2);
                            assert_eq!(sent["target"], target);
                            assert_eq!(sent["screen_x"], 42.5);
                            assert_eq!(sent["screen_y"], 60.0);
                            json!({"dispatch":"dispatched","evidence":"unverified"})
                        }
                        "end_input_scope" => json!({"ended":true}),
                        _ => panic!("unexpected dispatch via {op}"),
                    }
                });
                assert!(reply.get("foreground_plan").is_none());
                if visible {
                    assert_eq!(reply["dispatch"], "dispatched");
                    assert_eq!(reply["delivery"]["reason"], "exact_visible_click");
                    assert_eq!(
                        *seen.borrow(),
                        [
                            "prepare_foreground",
                            "validate",
                            "focus",
                            "click",
                            "end_input_scope"
                        ]
                    );
                } else {
                    assert_eq!(reply["dispatch"], "not_dispatched");
                    assert_eq!(reply["error"], "focus_changed");
                    assert_eq!(*seen.borrow(), ["prepare_foreground"]);
                }
            }
        }
    }

    #[test]
    fn single_middle_without_ordinary_appkit_proof_keeps_nonactivating_visible_fallback() {
        let target = json!({"app":{"pid":7,"generation":8},"native_id":9});
        let bounds = json!([10, 20, 100, 100]);
        let owner = json!({"pid":7,"generation":8});
        let request = json!({"operation":"click","target":target,"bounds":bounds,
            "screen_x":42.5,"screen_y":60.0,"button":"middle","count":1,
            "_defer_foreground":true,"deadline_unix_ms":now_ms() + 3000});
        let mut leased = true;
        let seen = RefCell::new(Vec::new());
        let reply = dispatch_request(request, &mut leased, true, |sent, scene| {
            let op = sent["operation"].as_str().unwrap();
            seen.borrow_mut().push(op.to_owned());
            assert!(!scene);
            match op {
                "validate_background" => json!({"target":target,"bounds":bounds,
                    "surface_owner":owner,"input_framework":"appkit","native_open_panel":true}),
                "prepare_foreground" => {
                    assert_eq!(sent["_allow_activation"], false);
                    assert_eq!(sent["visual"], true);
                    json!({"error":"focus_changed","message":"Foreground required"})
                }
                _ => panic!("unexpected dispatch via {op}"),
            }
        });
        assert_eq!(reply["dispatch"], "not_dispatched");
        assert_eq!(reply["delivery"]["reason"], "exact_visible_click");
        assert_eq!(
            *seen.borrow(),
            ["validate_background", "prepare_foreground"]
        );
    }

    #[test]
    fn modified_click_refuses_before_any_native_call() {
        for button in ["left", "right", "middle"] {
            let request = json!({"operation":"click","button":button,
                "modifiers":["cmd","shift","option","ctrl"],"_defer_foreground":true});
            let mut leased = false;
            let reply = dispatch_request(request, &mut leased, true, |_, _| {
                panic!("modified click reached the native bridge")
            });
            assert_eq!(reply["error"], "unsupported_capability");
            assert_eq!(reply["dispatch"], "not_dispatched");
            assert_eq!(reply["evidence"], "unverified");
            assert!(reply.get("foreground_plan").is_none());
            assert!(!leased);
        }
    }

    #[test]
    fn ordinary_click_preserves_the_existing_background_probe() {
        for modifiers in [None, Some(json!([]))] {
            let mut request = json!({"operation":"click","button":"left"});
            if let Some(modifiers) = modifiers {
                request["modifiers"] = modifiers;
            }
            let mut leased = false;
            let calls = std::cell::Cell::new(0);
            let result = background(&mut request, &mut leased, true, |sent, scene| {
                assert!(!scene);
                assert_eq!(sent["operation"], "validate_background");
                calls.set(calls.get() + 1);
                json!({"error":"target_changed"})
            });
            assert!(matches!(result, BackgroundAttempt::Completed(_)));
            assert_eq!(calls.get(), 1);
        }
    }

    #[test]
    fn frame_checked_click_stops_before_changing_the_key_window() {
        use super::super::{CapturePolicy, ClickOptions, PixelBinding, PixelPoint};
        let target = json!({"app":{"pid":17,"generation":18},"native_id":19});
        for policy in [CapturePolicy::Fresh, CapturePolicy::FrameCheck] {
            let pixels = PixelBinding {
                bounds: json!([0, 0, 100, 100]),
                width: 100,
                height: 100,
                policy,
            };
            let mut request = pixels
                .click_request(
                    target.clone(),
                    PixelPoint { x: 40.5, y: 45.5 },
                    ClickOptions::default(),
                )
                .unwrap();
            request["_defer_foreground"] = json!(true);
            request["deadline_unix_ms"] = json!(now_ms() + 3000);
            let seen = RefCell::new(Vec::new());
            let reply = dispatch_request(request, &mut true, true, |sent, _| {
                let operation = sent["operation"].as_str().unwrap();
                seen.borrow_mut().push(operation.to_owned());
                assert_eq!(
                    sent["_frame_check"] == true,
                    policy == CapturePolicy::FrameCheck
                );
                match operation {
                    "validate_background" => json!({"target":target,"bounds":pixels.bounds,
                        "surface_owner":target["app"],"input_framework":"appkit",
                        "pointer_key_window_required":true}),
                    "try_native_point_press" => json!({"native_point":false}),
                    _ => panic!("unexpected focus change or payload via {operation}"),
                }
            });
            assert_eq!(reply["dispatch"], "not_dispatched");
            if policy == CapturePolicy::FrameCheck {
                assert_eq!(*seen.borrow(), ["validate_background"]);
                assert_eq!(reply["error"], "stale_scene");
                assert!(reply.get("foreground_plan").is_none());
            } else {
                assert_eq!(
                    *seen.borrow(),
                    ["validate_background", "try_native_point_press"]
                );
                assert_eq!(
                    reply["foreground_plan"]["reason"],
                    "native_pointer_key_window"
                );
            }
        }
    }

    #[test]
    fn frame_checked_physical_click_can_only_use_the_current_focus() {
        let target = json!({"app":{"pid":71,"generation":81},"native_id":91});
        let proof = json!({"target":target,"bounds":[0,0,100,100],"surface_owner":target["app"],
            "input_framework":"appkit","native_open_panel":true});
        for owned in [false, true] {
            for focused in [false, true] {
                let request = json!({"operation":"click","target":target,"bounds":proof["bounds"],
                    "screen_x":42.5,"screen_y":60.0,"button":"left","count":1,
                    "_frame_check":true,"_defer_foreground":true,"_execution_foreground":owned,
                    "deadline_unix_ms":now_ms() + 3000});
                let seen = RefCell::new(Vec::new());
                let reply = dispatch_request(request, &mut true, true, |sent, _| {
                    let op = sent["operation"].as_str().unwrap();
                    seen.borrow_mut().push(op.to_owned());
                    if matches!(op, "prepare_foreground" | "focus" | "click") {
                        assert_eq!(sent["_frame_check"], true);
                        assert_eq!(sent["_execution_foreground"], owned);
                        assert_eq!(sent["_allow_activation"], false);
                    }
                    match op {
                        "validate_background" | "validate" => proof.clone(),
                        "try_native_point_press" => json!({"native_point":false}),
                        "prepare_foreground" if !focused => json!({"error":"stale_scene"}),
                        "prepare_foreground" => proof.clone(),
                        "focus" => json!({"dispatch":"dispatched","evidence":"confirmed"}),
                        "click" => json!({"dispatch":"dispatched","evidence":"unverified"}),
                        "end_input_scope" => json!({"ended":true}),
                        _ => panic!("unexpected input via {op}"),
                    }
                });
                assert!(reply.get("foreground_plan").is_none());
                let mut expected = vec![
                    "validate_background",
                    "try_native_point_press",
                    "prepare_foreground",
                ];
                if focused {
                    assert_eq!(reply["dispatch"], "dispatched");
                    expected.extend(["validate", "focus", "click", "end_input_scope"]);
                } else {
                    assert_eq!(reply["dispatch"], "not_dispatched");
                    assert_eq!(reply["error"], "stale_scene");
                }
                assert_eq!(*seen.borrow(), expected);
            }
        }
    }

    #[test]
    fn point_presses_use_the_bound_native_action_bridge_once() {
        let request = json!({"operation":"click", "target":{"app":{"pid":7,"generation":8},"native_id":9},
            "deadline_unix_ms":123456,"screen_x":1,"screen_y":2});
        for reply in [
            json!({"native_point":false}),
            json!({"native_point":true,"point_kind":"sheet","dispatch":"dispatched","evidence":"unverified"}),
            json!({"native_point":true,"point_kind":"menu","dispatch":"unknown","evidence":"unverified","error":"ax_action_failed"}),
        ] {
            let calls = std::cell::Cell::new(0);
            let result = native_point_press(&request, 42.5, -71.25, |sent, scene| {
                calls.set(calls.get() + 1);
                assert!(
                    !scene,
                    "AX presses belong to NativeStore, not the SCK extension"
                );
                assert_eq!(sent["operation"], "try_native_point_press");
                assert_eq!(sent["target"], request["target"]);
                assert_eq!(sent["deadline_unix_ms"], request["deadline_unix_ms"]);
                assert_eq!(sent["screen_x"], 42.5);
                assert_eq!(sent["screen_y"], -71.25);
                reply.clone()
            });
            assert_eq!(
                result, reply,
                "No synthetic acknowledgement or replay after an AX result"
            );
            assert_eq!(calls.get(), 1);
        }
        assert_eq!(request["operation"], "click");
    }

    #[test]
    fn inset_sheet_without_a_verified_button_never_falls_back_to_addressed_click() {
        let target = json!({"app":{"pid":7,"generation":8},"native_id":9});
        let bounds = json!([10, 20, 100, 100]);
        let owner = json!({"pid":7,"generation":8});
        let mut request = json!({"operation":"click","target":target,"bounds":bounds,
            "screen_x":42.5,"screen_y":60.0,"deadline_unix_ms":now_ms() + 3000});
        let mut leased = true;
        let calls = RefCell::new(Vec::new());
        let result = background(&mut request, &mut leased, true, |sent, _| {
            let operation = sent["operation"].as_str().unwrap();
            calls.borrow_mut().push(operation.to_owned());
            match operation {
                "validate_background" => json!({"target":target,"bounds":bounds,
                    "surface_owner":owner,"inset_sheet":true}),
                "try_native_point_press" => json!({"native_point":false}),
                _ => panic!("unexpected sheet input via {operation}"),
            }
        });
        let BackgroundAttempt::Completed(reply) = result else {
            panic!("unproven sheet click fell through")
        };
        assert_eq!(reply["dispatch"], "not_dispatched");
        assert_eq!(reply["error"], "semantic_window_unavailable");
        assert_eq!(
            *calls.borrow(),
            ["validate_background", "try_native_point_press"]
        );
    }

    #[test]
    fn inset_sheet_escape_keeps_the_native_cancel_receipt() {
        let target = json!({"app":{"pid":7,"generation":8},"native_id":9});
        let mut request = json!({"operation":"keypress","target":target,"keys":["ESC"]});
        let mut leased = false;
        let calls = RefCell::new(Vec::new());
        let result = background(&mut request, &mut leased, false, |sent, _| {
            let operation = sent["operation"].as_str().unwrap();
            calls.borrow_mut().push(operation.to_owned());
            match operation {
                "validate_background" => json!({"target":target,"bounds":[10,20,100,100],
                    "surface_owner":{"pid":7,"generation":8},"inset_sheet":true,
                    "background_requires_foreground":true}),
                "try_sheet_cancel" => {
                    assert_eq!(sent["keys"], json!(["ESC"]));
                    json!({"dispatch":"dispatched","evidence":"unverified"})
                }
                _ => panic!("unexpected sheet input via {operation}"),
            }
        });
        let BackgroundAttempt::Completed(reply) = result else {
            panic!("native cancel fell through to keyboard input")
        };
        assert_eq!(reply["dispatch"], "dispatched");
        assert_eq!(reply["evidence"], "unverified");
        assert_eq!(reply["delivery"]["reason"], "native_sheet_cancel");
        assert_eq!(*calls.borrow(), ["validate_background", "try_sheet_cancel"]);
    }

    #[test]
    fn keyboard_trace_identifies_the_capability_without_text_or_key_payloads() {
        let request = json!({"operation":"keypress", "target":{"native_id":42},
            "_keyboard_capability":"appkit_multiline_text", "text":"private note", "keys":["META","W"]});
        let trace = route_trace(&request, "activated", "native_keyboard_semantics");
        assert_eq!(trace["capability_detail"], "appkit_multiline_text");
        assert_eq!(trace["operation"], "keypress");
        assert!(trace.get("text").is_none());
        assert!(trace.get("keys").is_none());
        assert!(route_trace(&request, "addressed", "pid_window_event")
            .get("capability_detail")
            .is_none());
    }

    #[test]
    fn association_pixels_require_scene_role_and_live_admission() {
        let mut leased = false;
        let request =
            json!({"operation":"prove_associated_surface", "deadline_unix_ms":now_ms()+1000});
        let result = dispatch(request, &mut leased, false);
        assert_eq!(result["error"], "invalid_request");
        assert!(!leased);
        let result = dispatch(
            json!({"operation":"prove_associated_surface", "deadline_unix_ms":0}),
            &mut leased,
            true,
        );
        assert_eq!(result["error"], "deadline_exceeded");
        assert!(!leased);
    }

    #[test]
    fn click_never_bypasses_focus_change_or_unknown_effect() {
        assert!(click_can_follow_focus(&json!({"dispatch":"dispatched"})));
        for result in [
            json!({"dispatch":"not_dispatched","error":"semantic_window_unavailable"}),
            json!({"dispatch":"not_dispatched","error":"focus_changed"}),
            json!({"dispatch":"not_dispatched","error":"target_changed"}),
            json!({"dispatch":"unknown","error":"semantic_window_unavailable"}),
            json!({"dispatch":"dispatched","error":"focus_changed"}),
            json!({"dispatch":"unknown"}),
            json!({"dispatch":"not_dispatched"}),
            json!({}),
        ] {
            assert!(!click_can_follow_focus(&result));
        }
    }

    #[test]
    fn ending_input_scope_preserves_input_outcome_and_primary_errors() {
        let mut result = json!({"dispatch":"dispatched","evidence":"unverified",
            "delivery":delivery(Some("foreground"), None)});
        record_input_scope_cleanup(&mut result, json!({"ended":true}));
        assert_eq!(result["dispatch"], "dispatched");
        assert!(result.get("error").is_none());
        assert!(result.get("cleanup_error").is_none());

        result["error"] = json!("input_failed");
        result["message"] = json!("original input error");
        result["dispatch"] = json!("unknown");
        record_input_scope_cleanup(
            &mut result,
            json!({"error":"scope_end_failed","message":"cleanup failed"}),
        );
        assert_eq!(result["error"], "input_failed");
        assert_eq!(result["message"], "original input error");
        assert_eq!(result["cleanup_error"]["error"], "scope_end_failed");
    }

    #[test]
    fn foreground_cleanup_failure_preserves_the_original_action_receipt() {
        let cleanup =
            json!({"error":"deadline_exceeded","message":"Scope cleanup deadline elapsed"});
        for mut result in [
            json!({"dispatch":"dispatched","evidence":"unverified"}),
            json!({"dispatch":"unknown","evidence":"unverified",
                "error":"input_failed","message":"Original uncertain input"}),
            json!({"dispatch":"not_dispatched","evidence":"unverified",
                "error":"focus_changed","message":"Original admission rejection"}),
        ] {
            result["delivery"] = delivery(Some("foreground"), None);
            let original = result.clone();
            let original_outcome = super::super::action_reply(&original);
            record_input_scope_cleanup(&mut result, cleanup.clone());

            assert_eq!(result["dispatch"], original["dispatch"]);
            assert_eq!(result.get("error"), original.get("error"));
            assert_eq!(result.get("message"), original.get("message"));
            assert_eq!(result["cleanup_error"], cleanup);
            let outcome = super::super::action_reply(&result);
            assert_eq!(outcome.dispatch, original_outcome.dispatch);
            assert_eq!(outcome.error, original_outcome.error);
            assert_eq!(outcome.evidence, original_outcome.evidence);
            assert!(matches!(
                super::super::native_cleanup_error(&result),
                Some(crate::computer::Error::NativeFailure { code, message })
                    if code == "deadline_exceeded" && message == "Scope cleanup deadline elapsed"
            ));
        }
    }

    #[test]
    fn modal_input_preflight_is_typed() {
        let modal = json!({"background_requires_foreground":true});
        assert_eq!(native_modal_input(&modal), Ok(true));
        assert_eq!(
            native_modal_input(&json!({"background_requires_foreground":false})),
            Ok(false)
        );
        for malformed in [
            json!({}),
            json!({"background_requires_foreground":1}),
            json!({"background_requires_foreground":null}),
            json!({"background_requires_foreground":"false"}),
        ] {
            assert_eq!(
                native_modal_input(&malformed).unwrap_err()["error"],
                "invalid_response"
            );
        }
    }

    #[test]
    fn directed_chrome_hover_never_switches_to_physical_input_after_admission() {
        let result = json!({"dispatch":"not_dispatched","fallback_allowed":true,
            "capability_evidence":"addressed_event_api_unavailable",
            "error":{"code":"background_unavailable","message":"Addressed input unavailable"}});
        let BackgroundAttempt::Completed(result) = background_result(result, false) else {
            panic!("an admitted directed hover selected a second route");
        };
        assert_eq!(result["dispatch"], "not_dispatched");
        assert_eq!(result["error"], "background_unavailable");
    }

    #[test]
    fn only_undispatched_preflight_declines_allow_another_route() {
        let reason = "native_keyboard_semantics";
        let declined = background_result(
            json!({"dispatch":"not_dispatched","fallback_allowed":true,
            "capability_evidence":reason,"capability_detail":"chromium_supplementary_unicode",
            "error":{"code":"background_unavailable","message":reason}}),
            true,
        );
        assert!(matches!(declined, BackgroundAttempt::Declined(value) if value == reason));
        for dispatch in ["dispatched", "unknown"] {
            let attempt =
                background_result(json!({"dispatch":dispatch,"fallback_allowed":true}), true);
            let BackgroundAttempt::Completed(result) = attempt else {
                panic!("uncertain input selected a second route")
            };
            assert_eq!(result["dispatch"], dispatch);
            assert_eq!(result["delivery"]["route"], "background");
        }
    }

    #[test]
    fn capture_snapshot_classification_requires_stable_identity_and_valid_geometry() {
        let target = json!({"app":{"pid":7,"generation":3},"native_id":1,"generation":2});
        let before = json!({"target":target,"bounds":[-100,2,300,400],
            "surface_owner":{"pid":7,"generation":3}});
        for stage in [
            super::super::CaptureGeometryStage::Scene,
            super::super::CaptureGeometryStage::Resident,
        ] {
            assert!(capture_snapshot_error(&before, &before, &before["bounds"], stage).is_none());
            let moved_frame = json!([-99, 2, 300, 400]);
            let changed = capture_snapshot_error(&before, &before, &moved_frame, stage).unwrap();
            assert_eq!(
                super::super::CaptureGeometryStage::from_reply(&changed),
                Some(stage)
            );
            for bounds in [json!([]), json!([1, 2, 0, 4]), json!([1, 2, null, 4])] {
                let bad = capture_snapshot_error(&before, &before, &bounds, stage).unwrap();
                assert_eq!(bad["error"], "invalid_response");
                assert_eq!(super::super::CaptureGeometryStage::from_reply(&bad), None);
            }
            let mut replaced = before.clone();
            replaced["target"]["generation"] = json!(99);
            replaced["bounds"] = moved_frame.clone();
            let changed = capture_snapshot_error(&before, &replaced, &moved_frame, stage).unwrap();
            assert_eq!(changed["error"], "target_changed");
            assert_eq!(
                super::super::CaptureGeometryStage::from_reply(&changed),
                None
            );
        }
    }

    #[test]
    fn malformed_validation_never_enters_capture_or_click() {
        let target = json!({"app":{"pid":7},"native_id":1,"generation":2});
        for reply in [
            json!({}),
            json!({"target":target}),
            json!({"target":{},"bounds":[1,2,3,4]}),
            json!({"target":target,"bounds":[1,2,0,4]}),
            json!({"target":target,"bounds":[1,2,null,4]}),
        ] {
            assert!(validate_reply(&reply, &target).is_err());
        }
        assert!(
            validate_reply(&json!({"target":target,"bounds":[-100,2,300,400],"surface_owner":{"pid":7,"generation":1}}), &target).is_ok()
        );
    }

    #[test]
    fn keyboard_target_survives_geometry_changes_but_pointer_binding_does_not() {
        let identity = json!({"app":{"pid":7},"native_id":1,"generation":2});
        let mut target = BackgroundTarget {
            target: identity.clone(),
            surface_owner: json!({"pid":7,"generation":1}),
            bounds: json!([10, 20, 300, 400]),
            keyboard: true,
            native_modal: false,
            foreground: false,
            deadline: 0,
            failures: RefCell::default(),
        };
        let moved = json!({"target":identity,"bounds":[100,200,500,600],"surface_owner":{"pid":7,"generation":1},
            "background_requires_foreground":false});
        assert!(background_validation(&moved, &target, 0).is_ok());
        target.keyboard = false;
        assert!(background_validation(&moved, &target, 0).is_err());
        assert!(background_validation(&moved, &target, 1).is_ok());
        let replaced = json!({"target":{"app":{"pid":8},"native_id":1,"generation":2},"bounds":[10,20,300,400]});
        for keyboard in [false, true] {
            target.keyboard = keyboard;
            assert!(background_validation(&replaced, &target, 0).is_err());
        }
    }

    #[test]
    fn modal_transition_stops_background_input_without_selecting_a_second_route() {
        let identity = json!({"app":{"pid":7},"native_id":1,"generation":2});
        let mut target = BackgroundTarget {
            target: identity.clone(),
            surface_owner: json!({"pid":7,"generation":1}),
            bounds: json!([0, 0, 100, 100]),
            keyboard: true,
            native_modal: false,
            foreground: false,
            deadline: 0,
            failures: RefCell::default(),
        };
        let modal = json!({"target":identity,"bounds":target.bounds,
            "surface_owner":{"pid":7,"generation":1},"background_requires_foreground":true});
        for initially_modal in [false, true] {
            target.native_modal = initially_modal;
            let mut initial = modal.clone();
            initial["background_requires_foreground"] = json!(initially_modal);
            assert!(background_validation(&initial, &target, 0).is_ok());
            let mut changed = initial.clone();
            changed["background_requires_foreground"] = json!(!initially_modal);
            let error = background_validation(&changed, &target, 0).unwrap_err();
            assert_eq!(error["error"], "background_route_changed");
            assert!(background_validation(&changed, &target, 1).is_ok());
            let mut clear = initial.clone();
            assert!(background_validation(&clear, &target, 0).is_ok());
            clear
                .as_object_mut()
                .unwrap()
                .remove("background_requires_foreground");
            assert_eq!(
                background_validation(&clear, &target, 0).unwrap_err()["error"],
                "invalid_response"
            );
            assert!(background_validation(&clear, &target, 1).is_ok());
            target.keyboard = false;
            assert!(background_validation(&clear, &target, 0).is_ok());
            target.keyboard = true;
            for dispatch in ["not_dispatched", "unknown"] {
                let attempt = background_result(
                    json!({"error":error, "dispatch":dispatch,
                    "fallback_allowed":false}),
                    true,
                );
                let BackgroundAttempt::Completed(result) = attempt else {
                    panic!(
                        "a modal transition after route selection must not select a second route"
                    );
                };
                assert_eq!(result["dispatch"], dispatch);
            }
        }
    }

    #[test]
    fn native_validation_cause_survives_callback_and_cleanup() {
        let first = json!({"error":"ax_unavailable","message":"AX attribute AXModal failed: -25204",
            "details":{"attribute":"AXModal","ax_error":-25204}});
        let later = json!({"error":"target_changed","message":"Window disappeared"});
        let mut failures = BackgroundValidationFailures::default();
        failures.record(0, first.clone());
        failures.record(0, later.clone());
        failures.record(2, later.clone());
        let mut reply = json!({"ok":false,"dispatch":"unknown","fallback_allowed":false,
            "error":{"code":"background_input_failed","message":"input target changed"},
            "cleanup_error":{"code":"cleanup_failed","message":"release failed"}});
        failures.apply(&mut reply);
        assert_eq!(reply["dispatch"], "unknown");
        assert_eq!(reply["fallback_allowed"], false);
        assert_eq!(reply["error"]["code"], "background_input_failed");
        assert_eq!(
            reply["error"]["message"],
            "ax_unavailable: AX attribute AXModal failed: -25204"
        );
        assert_eq!(reply["validation_error"], first);
        assert_eq!(reply["cleanup_validation_error"], later);
        assert_eq!(
            reply["cleanup_error"]["message"],
            "target_changed: Window disappeared"
        );
    }

    #[test]
    fn focus_loss_keeps_its_code_without_changing_partial_dispatch() {
        let mut failures = BackgroundValidationFailures::default();
        failures.record(
            0,
            json!({"error":"focus_changed","message":"Execution scope invalidated"}),
        );
        let mut reply = json!({"dispatch":"unknown","fallback_allowed":false,
            "error":{"code":"background_input_failed","message":"callback denied"}});
        failures.apply(&mut reply);
        assert_eq!(reply["error"]["code"], "focus_changed");
        assert_eq!(reply["dispatch"], "unknown");
        assert_eq!(reply["fallback_allowed"], false);
    }

    #[test]
    fn resident_ax_worker_never_acquires_a_scene_or_dispatches_pixel_input() {
        for operation in ["capture", "click", "scroll"] {
            let mut leased = false;
            let reply = dispatch(json!({"operation":operation}), &mut leased, false);
            assert_eq!(reply["error"], "invalid_request");
            assert!(!leased);
            if input_operation(operation) {
                assert_eq!(reply["dispatch"], "not_dispatched");
            }
        }
    }
}
// Keep blocking pipe reads off the Cocoa main thread. Otherwise an activation
// notification can sit behind stdin and invalidate a later execution epoch.
fn read_requests(input: &mut impl BufRead, mut publish: impl FnMut(Vec<u8>) -> bool) {
    loop {
        let mut bytes = Vec::new();
        let size = (&mut *input)
            .take(64 * 1024 + 2)
            .read_until(b'\n', &mut bytes)
            .unwrap_or(0);
        if size == 0 || size > 64 * 1024 + 1 || bytes.last() != Some(&b'\n') || !publish(bytes) {
            break;
        }
    }
}
fn next_request(
    requests: &std::sync::mpsc::Receiver<Vec<u8>>,
    mut pump: impl FnMut(),
    stopped: impl Fn() -> bool,
) -> Option<Vec<u8>> {
    loop {
        if stopped() {
            return None;
        }
        pump();
        match requests.recv_timeout(Duration::from_millis(20)) {
            Ok(bytes) => {
                // Drain already queued workspace history before arming or
                // validating an execution, even when another frame is ready.
                pump();
                return Some(bytes);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return None,
        }
    }
}
fn pump_workspace_notifications() {
    core_foundation::runloop::CFRunLoop::run_in_mode(
        unsafe { core_foundation::runloop::kCFRunLoopDefaultMode },
        Duration::from_millis(1),
        false,
    );
}

/// Called at executable startup on its main thread for private worker processes.
pub fn worker_entry() -> bool {
    let scene_worker = match std::env::args()
        .nth(1)
        .as_deref()
        .and_then(crate::backends::worker_image::admitted_role)
    {
        Some("--dtw-native-worker") => false,
        Some("--dtw-scene-worker") => true,
        _ => return false,
    };
    unsafe {
        dtw_set_pointer_presenter(Some(super::pointer_presentation::native_posted));
        dtw_set_associated_surface_prover(
            Some(super::associated_proof::callback),
            Some(super::associated_proof::free),
        );
    }
    if install_termination_handler().is_err() {
        std::process::exit(1);
    }
    let parent = unsafe { libc::getppid() };
    if parent <= 1 {
        std::process::exit(1);
    }
    std::thread::spawn(move || loop {
        if TERMINATING.load(Ordering::Relaxed) || unsafe { libc::getppid() } != parent {
            shutdown_worker();
        }
        std::thread::sleep(Duration::from_millis(10));
    });
    let (publish, requests) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        read_requests(&mut stdin.lock(), |bytes| publish.send(bytes).is_ok());
    });
    let mut output = std::io::stdout().lock();
    let mut leased = false;
    while let Some(bytes) = next_request(&requests, pump_workspace_notifications, stopping) {
        let request: Value = match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(_) => break,
        };
        let request_id = request["request_id"].clone();
        if TERMINATING.load(Ordering::Relaxed) {
            break;
        }
        let result = json!({"request_id":request_id,
            "result":dispatch(request,&mut leased,scene_worker)});
        if writeln!(output, "{result}")
            .and_then(|_| output.flush())
            .is_err()
        {
            break;
        }
    }
    // EOF, malformed input and broken output use the same closed admission and
    // input drain as SIGTERM and parent death.
    shutdown_worker()
}

#[cfg(test)]
mod workspace_dispatch_tests {
    use super::*;
    #[test]
    fn idle_notifications_are_serviced_before_the_next_request() {
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        let mut pumps = 0;
        let until = Instant::now() + Duration::from_secs(1);
        let frame = next_request(
            &receive,
            || {
                pumps += 1;
                if pumps == 3 {
                    send.send(b"ready\n".to_vec()).unwrap();
                }
            },
            || Instant::now() > until,
        );
        assert_eq!(frame, Some(b"ready\n".to_vec()));
        assert!(
            pumps >= 3,
            "No new request may be needed to deliver pending history"
        );
    }
    #[test]
    fn request_reader_preserves_frame_bounds_eof_and_backpressure() {
        for (input, expected) in [
            (b"one\ntwo\n".to_vec(), 2),
            (b"incomplete".to_vec(), 0),
            ([vec![b'x'; 64 * 1024 + 1], vec![b'\n']].concat(), 0),
        ] {
            let mut frames = Vec::new();
            read_requests(&mut std::io::Cursor::new(input), |frame| {
                frames.push(frame);
                true
            });
            assert_eq!(frames.len(), expected);
        }
        let mut count = 0;
        read_requests(&mut std::io::Cursor::new(b"one\ntwo\n"), |_| {
            count += 1;
            false
        });
        assert_eq!(count, 1);
    }
    #[test]
    fn stopped_request_wait_never_admits_a_ready_frame() {
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        send.send(vec![1]).unwrap();
        assert!(next_request(
            &receive,
            || panic!("stopping does not dispatch callbacks"),
            || true
        )
        .is_none());
    }
}
