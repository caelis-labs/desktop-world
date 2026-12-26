//! Adapted Win32 identity, UIA patterns and SendInput primitives from pinned
//! CUA 0.38.0. DTW owns window incarnation markers, lazy pages and receipts.
use super::input;
mod gestures;
mod lifecycle;
#[cfg(feature = "next-windows-uia")]
mod locator;
use crate::backends::input_sequence::{self, Step};
use crate::image_wire::{foreground_frame, foreground_json};
use crate::{
    backends::native_client::{error_reply as windows_error_reply, *},
    computer::*,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    time::{Duration, Instant},
};
use windows::{
    core::{w, Interface, BSTR, HRESULT, PWSTR},
    Win32::{
        Foundation::{
            CloseHandle, E_ACCESSDENIED, E_NOINTERFACE, FILETIME, HANDLE, HWND, LPARAM, POINT,
            RECT, WAIT_OBJECT_0, WPARAM,
        },
        Graphics::{
            Dwm::{DwmFlush, DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
            Gdi::*,
        },
        System::{
            Com::{
                CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                COINIT_MULTITHREADED,
            },
            Ole::*,
            Threading::{
                GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject,
                PROCESS_ACCESS_RIGHTS, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
            },
            Variant::VT_I4,
        },
        UI::{
            Accessibility::*,
            HiDpi::{
                GetDpiForWindow, GetWindowDpiAwarenessContext, SetProcessDpiAwarenessContext,
                SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT,
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            },
            Input::KeyboardAndMouse::*,
            WindowsAndMessaging::*,
        },
    },
};

fn uia_read_failure(error: windows::core::Error) -> Error {
    Error::NativeFailure {
        code: if error.code() == E_ACCESSDENIED {
            "permission_required"
        } else {
            "semantic_window_unavailable"
        }
        .into(),
        message: format!("UIA root read failed: {error}"),
    }
}

const MARKER: windows::core::PCWSTR = w!("DesktopWorld.WindowIncarnation.v1");
struct ProcessHandle(HANDLE);
impl Drop for ProcessHandle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}
impl ProcessHandle {
    fn open(pid: u32, synchronize: bool) -> Result<Self, Error> {
        unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION
                    | PROCESS_ACCESS_RIGHTS(if synchronize { 0x100000 } else { 0 }),
                false,
                pid,
            )
        }
        .map(Self)
        .map_err(|error| failed(format!("process_stamp/OpenProcess: {error}")))
    }
    fn exited(&self) -> Result<bool, Error> {
        match unsafe { WaitForSingleObject(self.0, 0) } {
            WAIT_OBJECT_0 => Ok(true),
            windows::Win32::Foundation::WAIT_TIMEOUT => Ok(false),
            _ => Err(failed(format!(
                "process_stamp/WaitForSingleObject: {}",
                std::io::Error::last_os_error()
            ))),
        }
    }
    fn stamp(&self, pid: u32) -> Result<AppInstance, Error> {
        unsafe {
            let handle = self.0;
            let (mut birth, mut exit, mut kernel, mut user) = (
                FILETIME::default(),
                FILETIME::default(),
                FILETIME::default(),
                FILETIME::default(),
            );
            GetProcessTimes(handle, &mut birth, &mut exit, &mut kernel, &mut user)
                .map_err(|error| failed(format!("process_stamp/GetProcessTimes: {error}")))?;
            let mut path = vec![0u16; 32768];
            let mut len = path.len() as u32;
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_FORMAT(0),
                PWSTR(path.as_mut_ptr()),
                &mut len,
            )
            .map_err(|error| {
                failed(format!("process_stamp/QueryFullProcessImageNameW: {error}"))
            })?;
            let identity = String::from_utf16_lossy(&path[..len as usize]).to_lowercase();
            Ok(AppInstance {
                identity: AppIdentity(identity),
                pid,
                generation: ((birth.dwHighDateTime as u64) << 32) | birth.dwLowDateTime as u64,
            })
        }
    }
}
pub fn process_stamp(pid: u32) -> Result<AppInstance, Error> {
    ProcessHandle::open(pid, false)?.stamp(pid)
}

// One retained handle per exact quit instance, never per request. Save-dialog
// cancellation retains its identity proof; the bounded Store owns all cleanup.
const MAX_PENDING_QUITS: usize = 512;
struct PendingQuit {
    app: AppInstance,
    process: ProcessHandle,
}
impl PendingQuit {
    fn open(app: &AppInstance) -> Result<Self, Error> {
        let process = ProcessHandle::open(app.pid, true)?;
        // Birth AND image must come from this handle, not a second PID lookup.
        if process.stamp(app.pid)? != *app {
            return Err(Error::TargetChanged);
        }
        Ok(Self {
            app: app.clone(),
            process,
        })
    }
}
fn decorative_window_class(class: &str) -> bool {
    // Exact standard Win32 decorations only. Tool windows, NOACTIVATE windows,
    // menus (#32768) and custom popup classes can still be interactive.
    class.eq_ignore_ascii_case("tooltips_class32") || class.eq_ignore_ascii_case("SysShadow")
}
fn shell_auxiliary_surface(app: &AppInstance, class: &str) -> bool {
    app.identity
        .0
        .to_ascii_lowercase()
        .ends_with("\\explorer.exe")
        && matches!(
            class,
            "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "Progman"
                | "WorkerW"
                | "ThumbnailDeviceHelperWnd"
        )
}
fn keyboard_window(window: HWND, pid: u32) -> Result<HWND, Error> {
    let mut class = [0u16; 256];
    let len = unsafe { GetClassNameW(window, &mut class) };
    if String::from_utf16_lossy(&class[..len.max(0) as usize]) != "#32768" {
        return Ok(window);
    }
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    let thread = unsafe { GetWindowThreadProcessId(window, None) };
    unsafe { GetGUIThreadInfo(thread, &mut info) }.map_err(failed)?;
    let mut owner_pid = 0;
    unsafe {
        GetWindowThreadProcessId(info.hwndMenuOwner, Some(&mut owner_pid));
    }
    if owner_pid != pid || info.hwndMenuOwner.0.is_null() {
        return Err(Error::TargetChanged);
    }
    Ok(unsafe { GetAncestor(info.hwndMenuOwner, GA_ROOT) })
}
fn keyboard_modal(window: HWND, pid: u32) -> bool {
    if !visible(window) || !unsafe { IsWindowEnabled(window) }.as_bool() {
        return false;
    }
    let mut owner = window;
    for _ in 0..128 {
        let Ok(parent) = (unsafe { GetWindow(owner, GW_OWNER) }) else {
            return false;
        };
        let mut parent_pid = 0;
        unsafe {
            GetWindowThreadProcessId(parent, Some(&mut parent_pid));
        }
        if parent == owner || parent_pid != pid {
            return false;
        }
        if !unsafe { IsWindowEnabled(parent) }.as_bool() {
            return true;
        }
        owner = parent;
    }
    false
}
pub(super) fn user_application_window(window: HWND) -> bool {
    if !visible(window) || super::cursor::proven_overlay(window) {
        return false;
    }
    let style = unsafe { GetWindowLongW(window, GWL_EXSTYLE) } as u32;
    if style & WS_EX_APPWINDOW.0 != 0 {
        return true;
    }
    if style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 {
        return false;
    }
    let mut class = [0u16; 256];
    let count = unsafe { GetClassNameW(window, &mut class) };
    !matches!(
        String::from_utf16_lossy(&class[..count.max(0) as usize]).as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "#32768"
    )
}
fn running_apps(until: Instant, gaps: &mut Vec<String>) -> Result<Vec<Value>, Error> {
    super::cursor::begin_proof_cycle();
    let mut apps = BTreeMap::new();
    for window in all_windows()? {
        check(until)?;
        if !user_application_window(window) {
            continue;
        }
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(window, Some(&mut pid));
        }
        if apps.contains_key(&pid) {
            continue;
        }
        if let Ok(app) = process_stamp(pid) {
            let app_id = super::applications::process_application_id(pid)
                .unwrap_or_else(|| app.identity.0.clone());
            if process_stamp(pid).ok().as_ref() != Some(&app) {
                gaps.push("running_application_changed".into());
                continue;
            }
            let name = app
                .identity
                .0
                .rsplit('\\')
                .next()
                .unwrap_or(&app.identity.0);
            apps.insert(
                pid,
                json!({"app_id":app_id,"app":app_json(&app),"name":name}),
            );
        } else {
            gaps.push("running_application_unreadable".into());
        }
        if apps.len() >= 512 {
            return Err(failed("App inventory exceeds 512 instances"));
        }
    }
    Ok(apps.into_values().collect())
}
fn hwnd(id: u64) -> HWND {
    HWND(id as usize as *mut _)
}
fn id(window: HWND) -> u64 {
    window.0 as usize as u64
}
pub(super) fn rect(window: HWND) -> Result<RECT, Error> {
    let mut result = RECT::default();
    unsafe { GetWindowRect(window, &mut result) }.map_err(failed)?;
    {
        // DWM's visible frame excludes invisible resize borders for restored
        // windows as well as maximized ones. Keep scene geometry, rendering and
        // retained input coordinates in that same physical frame.
        let mut frame = RECT::default();
        let read = unsafe {
            DwmGetWindowAttribute(
                window,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                &mut frame as *mut _ as *mut _,
                std::mem::size_of::<RECT>() as u32,
            )
        };
        result = maximized_frame(result, read.ok().map(|()| frame));
    }
    Ok(result)
}
fn maximized_frame(window: RECT, frame: Option<RECT>) -> RECT {
    frame
        .filter(|frame| {
            frame.left < frame.right
                && frame.top < frame.bottom
                && frame.left >= window.left
                && frame.top >= window.top
                && frame.right <= window.right
                && frame.bottom <= window.bottom
        })
        .unwrap_or(window)
}
fn equal_rect(a: RECT, b: RECT) -> bool {
    a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom
}
fn intersects(a: RECT, b: RECT) -> bool {
    a.left < a.right
        && a.top < a.bottom
        && b.left < b.right
        && b.top < b.bottom
        && a.left < b.right
        && a.right > b.left
        && a.top < b.bottom
        && a.bottom > b.top
}
fn discovery_matches<E>(
    row: &Value,
    role: Option<&str>,
    text: Option<&str>,
    region: Option<RECT>,
    read_bounds: impl FnOnce() -> Result<RECT, E>,
) -> Result<bool, E> {
    if role.is_some_and(|role| row["role"].as_str() != Some(role))
        || text.is_some_and(|text| {
            !super::super::text_page::matches_fields(
                row["label"].as_str().unwrap_or(""),
                row["name"].as_str().unwrap_or(""),
                row["value"].as_str().unwrap_or(""),
                text,
            )
        })
    {
        return Ok(false);
    }
    // Geometry is required only for a matching candidate. Irrelevant nodes
    // with unavailable rectangles must not make a filtered query partial.
    match region {
        Some(region) => Ok(intersects(region, read_bounds()?)),
        None => Ok(true),
    }
}
pub(super) fn visible(window: HWND) -> bool {
    shown(window) && cloaked(window) == Some(false)
}
fn shown(window: HWND) -> bool {
    unsafe { IsWindowVisible(window).as_bool() && !IsIconic(window).as_bool() }
}
fn cloaked(window: HWND) -> Option<bool> {
    unsafe {
        let mut cloaked = 0u32;
        DwmGetWindowAttribute(window, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4)
            .ok()
            .map(|()| cloaked != 0)
    }
}
pub(super) fn all_windows() -> Result<Vec<HWND>, Error> {
    let inventory = super::desktop::windows()?;
    let mut ranks = HashMap::new();
    let mut current = unsafe { GetTopWindow(None) }.unwrap_or_default();
    while !current.0.is_null() {
        let rank = ranks.len();
        if rank >= 4096 || ranks.insert(id(current), rank).is_some() {
            return Err(failed("Window z-order changed or exceeded its scan budget"));
        }
        current = unsafe { GetWindow(current, GW_HWNDNEXT) }.unwrap_or_default();
    }
    if inventory
        .iter()
        .any(|window| !ranks.contains_key(&id(*window)))
    {
        return Err(Error::TargetChanged);
    }
    let mut inventory = inventory;
    inventory.sort_by_key(|window| ranks[&id(*window)]);
    Ok(inventory)
}
fn title(window: HWND) -> String {
    let mut text = [0u16; 1024];
    let len = unsafe { GetWindowTextW(window, &mut text) }.max(0) as usize;
    String::from_utf16_lossy(&text[..len])
}
pub(super) fn marker(window: HWND, create: bool) -> Result<u64, Error> {
    unsafe {
        let mut value = GetPropW(window, MARKER).0 as usize as u64;
        if value == 0 && create {
            value = nonce();
            SetPropW(window, MARKER, HANDLE(value as usize as *mut _)).map_err(failed)?;
        }
        if value == 0 {
            return Err(Error::TargetChanged);
        }
        Ok(value)
    }
}

// Only an element that owns a real child HWND can be renewed this way.
// Virtual provider nodes may share a host HWND or reuse a UIA Runtime ID.
fn child_element_incarnation(
    uia: &IUIAutomation,
    element: &IUIAutomationElement,
    window: HWND,
    pid: u32,
) -> Option<(HWND, u64)> {
    unsafe {
        let child = HWND(element.CurrentNativeWindowHandle().ok()?.0);
        if child.0.is_null() || child == window || GetAncestor(child, GA_ROOT) != window {
            return None;
        }
        let mut owner = 0;
        GetWindowThreadProcessId(child, Some(&mut owner));
        if owner != pid {
            return None;
        }
        let root = uia.ElementFromHandle(child).ok()?;
        if !uia.CompareElements(element, &root).ok()?.as_bool() {
            return None;
        }
        let generation = marker(child, true).ok()?;
        (GetAncestor(child, GA_ROOT) == window
            && element.CurrentNativeWindowHandle().ok()?.0 == child.0)
            .then_some((child, generation))
    }
}

#[derive(Clone)]
struct ObservedElement {
    element: IUIAutomationElement,
    incarnation: Option<(HWND, u64)>,
    #[cfg(feature = "next-windows-uia")]
    locator_name: Option<String>,
}
impl ObservedElement {
    fn validate(&self, window: HWND) -> Result<(), Error> {
        if let Some((child, generation)) = self.incarnation {
            if marker(child, false) != Ok(generation)
                || unsafe { GetAncestor(child, GA_ROOT) } != window
            {
                return Err(Error::TargetChanged);
            }
        }
        Ok(())
    }
}

struct Query {
    target: WindowTarget,
    root: IUIAutomationElement,
    scope_root: IUIAutomationElement,
    #[cfg(feature = "next-windows-uia")]
    parent: Option<ObservedElement>,
    menu_scope: bool,
    frontier: Vec<(IUIAutomationElement, u32)>,
    visited: HashSet<Vec<i32>>,
    scanned: usize,
    elements: HashMap<u64, ObservedElement>,
    pending: Option<Value>,
    role: Option<String>,
    text: Option<String>,
    limit: usize,
    expires: Instant,
    gap: Option<String>,
    region: Option<RECT>,
    capture_bounds: Option<(RECT, u32)>,
    render_size: Option<(i32, i32)>,
    texts: HashMap<u64, String>,
}
impl Query {
    fn element(&self, id: u64, window: HWND) -> Result<&ObservedElement, Error> {
        let element = self.elements.get(&id).ok_or(Error::ElementNotFound)?;
        element.validate(window)?;
        Ok(element)
    }
}
// Region membership is scoped to the source capture, not just the HWND. Read
// element bounds first: a blocking UIA getter must not hide a concurrent window
// move or DPI change from the final capture-geometry check.
fn validate_region_geometry(
    capture_bounds: Option<(RECT, u32)>,
    region: Option<RECT>,
    read_element: impl FnOnce() -> Result<RECT, Error>,
    read_window: impl FnOnce() -> Result<(RECT, u32), Error>,
) -> Result<(), Error> {
    if let Some(region) = region {
        if !intersects(region, read_element()?) {
            return Err(Error::StaleObservation);
        }
    }
    if let Some((bounds, dpi)) = capture_bounds {
        let (current, current_dpi) = read_window()?;
        if !equal_rect(bounds, current) || dpi != current_dpi {
            return Err(Error::TargetChanged);
        }
    }
    Ok(())
}
impl Query {
    fn validate_region(
        &self,
        window: HWND,
        element: &IUIAutomationElement,
        until: Instant,
    ) -> Result<(), Error> {
        validate_region_geometry(
            self.capture_bounds,
            self.region,
            || unsafe { element.CurrentBoundingRectangle() }.map_err(failed),
            || Ok((rect(window)?, unsafe { GetDpiForWindow(window) })),
        )?;
        if self
            .render_size
            .is_some_and(|saved| render_size(window).map_or(true, |now| now != saved))
        {
            return Err(Error::TargetChanged);
        }
        check(until)
    }
}
struct Pixels {
    target: WindowTarget,
    bounds: RECT,
    dpi: u32,
    render_size: (i32, i32),
    image: ImageTransform,
    expires: Instant,
}
impl Pixels {
    fn validate_geometry(&self, window: HWND) -> Result<(), Error> {
        if self.expires <= Instant::now()
            || self.dpi != unsafe { GetDpiForWindow(window) }
            || self.render_size != render_size(window)?
            || !equal_rect(self.bounds, capture_bounds(window)?)
        {
            return Err(Error::StaleObservation);
        }
        Ok(())
    }

    fn point(&self, args: &Value) -> Result<POINT, Error> {
        let [x, y] = self
            .image
            .pixel(
                args["x"].as_f64().ok_or(Error::InvalidPoint)?,
                args["y"].as_f64().ok_or(Error::InvalidPoint)?,
                false,
            )
            .ok_or(Error::InvalidPoint)?;
        Ok(POINT {
            x: self.image.sample_axis(0, x).floor() as i32,
            y: self.image.sample_axis(1, y).floor() as i32,
        })
    }
}
type PointerPoint = (RECT, POINT, u32, Option<Instant>, Option<(i32, i32)>);
pub struct Store {
    _foreground_monitor: Option<super::execution_scope::Monitor>,
    last_caption: Option<(u64, POINT, Instant)>,
    uia: Option<IUIAutomation>,
    windows: HashMap<u64, WindowTarget>,
    queries: HashMap<String, Query>,
    pixels: HashMap<String, Pixels>,
    pending_quits: Vec<PendingQuit>,
}
impl Drop for Store {
    fn drop(&mut self) {
        self.queries.clear();
        self.pending_quits.clear();
        self.uia.take();
        unsafe {
            CoUninitialize();
        }
    }
}
impl Store {
    pub fn new() -> Result<Self, Error> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .map_err(failed)?;
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
                .map_err(failed)?;
        }
        Ok(Self {
            last_caption: None,
            _foreground_monitor: super::execution_scope::Monitor::start()
                .map_err(|error| {
                    eprintln!("DTW Windows foreground monitor: {error:?}");
                    error
                })
                .ok(),
            uia: None,
            windows: HashMap::new(),
            queries: HashMap::new(),
            pixels: HashMap::new(),
            pending_quits: Vec::new(),
        })
    }
    fn uia(&mut self) -> Result<IUIAutomation, Error> {
        if self.uia.is_none() {
            self.uia = Some(
                unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }.map_err(
                    |error: windows::core::Error| {
                        if error.code() == E_ACCESSDENIED {
                            Error::NativeFailure {
                                code: "permission_required".into(),
                                message: error.to_string(),
                            }
                        } else {
                            failed(error)
                        }
                    },
                )?,
            );
        }
        Ok(self.uia.as_ref().unwrap().clone())
    }
    fn pending_quit(&self, app: &AppInstance) -> Option<&PendingQuit> {
        self.pending_quits
            .iter()
            .find(|pending| pending.app == *app)
    }
    fn retain_quit(&mut self, app: &AppInstance) -> Result<bool, Error> {
        if self.pending_quit(app).is_some() {
            return Ok(false);
        }
        if self.pending_quits.len() >= MAX_PENDING_QUITS {
            // Only budget pressure retires old exit proofs. Keep them through
            // ordinary after-readbacks, and never evict a live/unknown process.
            // Collect first so WAIT_FAILED preserves the entire existing set.
            let exited = self
                .pending_quits
                .iter()
                .map(|pending| pending.process.exited())
                .collect::<Result<Vec<_>, _>>()?;
            let mut index = 0;
            self.pending_quits.retain(|_| {
                let keep = !exited[index];
                index += 1;
                keep
            });
        }
        if self.pending_quits.len() >= MAX_PENDING_QUITS {
            return Err(failed("Pending quit identity budget exhausted"));
        }
        self.pending_quits.push(PendingQuit::open(app)?);
        Ok(true)
    }
    fn instance_exited(&self, app: &AppInstance) -> Result<bool, Error> {
        if let Some(pending) = self.pending_quit(app) {
            return pending.process.exited();
        }
        if process_stamp(app.pid)? != *app {
            return Err(Error::TargetChanged);
        }
        Ok(false)
    }
    fn validate(&self, target: &WindowTarget) -> Result<HWND, Error> {
        let window = hwnd(target.native_id);
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(window, Some(&mut pid));
        }
        if self.windows.get(&target.native_id) != Some(target)
            || pid != target.app.pid
            || self.instance_exited(&target.app)?
            || marker(window, false)? != target.generation
            || unsafe { GetAncestor(window, GA_ROOT) } != window
        {
            return Err(Error::TargetChanged);
        }
        Ok(window)
    }
    fn consume(&mut self, target: &WindowTarget) {
        self.queries.retain(|_, q| q.target != *target);
        self.pixels.retain(|_, p| p.target != *target);
    }
    pub fn dispatch(&mut self, request: &Value) -> Value {
        let trace = std::env::var("DTW_INPUT_TRACE").ok().as_deref() == Some("1");
        // Log only bounded protocol metadata, never targets, paths or UI text.
        let op = match request["operation"].as_str().unwrap_or("") {
            op @ ("release"
            | "prepare_cursor"
            | "catalog"
            | "discover_apps"
            | "resolve_app"
            | "launch_app"
            | "quit_app"
            | "close_window"
            | "windows"
            | "observe"
            | "observe_next"
            | "probe_window_state"
            | "read_text"
            | "capture"
            | "bind_foreground_pixels"
            | "press"
            | "setValue"
            | "click"
            | "focus"
            | "typeText"
            | "keypress"
            | "scroll"
            | "move"
            | "drag"
            | "finish_execution") => op,
            _ => "unknown",
        };
        if trace {
            eprintln!("DTW_NATIVE begin op={op}");
        }
        let reply = self.dispatch_inner(request);
        if trace {
            let code: String = reply["error"]
                .as_str()
                .unwrap_or("none")
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .take(64)
                .collect();
            eprintln!("DTW_NATIVE end op={op} error={code}");
        }
        reply
    }
    fn dispatch_inner(&mut self, request: &Value) -> Value {
        let op = request["operation"].as_str().unwrap_or("");
        let action = matches!(
            op,
            "press"
                | "setValue"
                | "click"
                | "focus"
                | "typeText"
                | "keypress"
                | "scroll"
                | "move"
                | "drag"
                | "launch_app"
                | "quit_app"
                | "close_window"
        );
        self.queries.retain(|_, q| q.expires > Instant::now());
        self.pixels.retain(|_, p| p.expires > Instant::now());
        if op == "release" {
            let token = request["binding"].as_str().unwrap_or("");
            let released =
                self.queries.remove(token).is_some() | self.pixels.remove(token).is_some();
            return json!({"released":released});
        }
        let result = (|| {
            let until = deadline(request)?;
            check(until)?;
            match op {
                "finish_execution" => {
                    super::execution_scope::finish();
                    Ok(json!({}))
                }
                "prepare_cursor" => {
                    let target = parse_target(&request["target"])?;
                    let window = self.validate(&target)?;
                    if request["only_for_activation"] == true
                        && unsafe { GetForegroundWindow() }
                            == keyboard_window(window, target.app.pid)?
                    {
                        return Ok(json!({}));
                    }
                    let proof =
                        super::cursor::prepare(target).ok_or(Error::UnsupportedCapability)?;
                    Ok(json!({"cursor_target":proof}))
                }
                "catalog" => {
                    let mut gaps = Vec::new();
                    let apps = running_apps(until, &mut gaps)?;
                    Ok(json!({"apps":apps,"read_error_codes":gaps}))
                }
                "discover_apps" => self.discover_apps(until),
                "resolve_app" => {
                    let target =
                        super::applications::resolve(string(request, "app_id")?, &|| check(until))?;
                    Ok(
                        json!({"app_id":target.app_id,"name":target.name,"apps":target.instances.iter().map(|app|json!({"app":app_json(app)})).collect::<Vec<_>>()}),
                    )
                }
                "launch_app" => Ok(self.launch_app(request, until)),
                "quit_app" | "close_window" => Ok(self.close_application(request, until)),
                "windows" => {
                    let app = parse_app(&request["app"])?;
                    if self.instance_exited(&app)? {
                        return Ok(json!({"windows":[]}));
                    }
                    let mut result = Vec::new();
                    for (rank, window) in all_windows()?.into_iter().enumerate() {
                        check(until)?;
                        let mut pid = 0;
                        unsafe {
                            GetWindowThreadProcessId(window, Some(&mut pid));
                        }
                        if pid != app.pid || !unsafe { IsWindowVisible(window) }.as_bool() {
                            continue;
                        }
                        let mut class = [0u16; 256];
                        let count = unsafe { GetClassNameW(window, &mut class) };
                        let class = String::from_utf16_lossy(&class[..count.max(0) as usize]);
                        // Explorer shares its executable with the taskbar and
                        // desktop. These system surfaces are not file-manager
                        // content and must not become the default input root.
                        if shell_auxiliary_surface(&app, &class) {
                            continue;
                        }
                        let target = WindowTarget {
                            app: app.clone(),
                            native_id: id(window),
                            generation: marker(window, true)?,
                        };
                        self.windows.insert(id(window), target.clone());
                        self.validate(&target)?;
                        let rect = visible(window).then(|| rect(window)).transpose()?;
                        let scene = rect.filter(|b| intersects(*b, virtual_screen())).map(|b| {
                            let mut layout = json!({"bounds":[b.left,b.top,b.right-b.left,b.bottom-b.top],"rank":rank,"keyboard_focused":unsafe { GetForegroundWindow() } == window});
                            layout["keyboard_modal"] = json!(keyboard_modal(window, app.pid));
                            if decorative_window_class(&class) {
                                layout["semantic_candidate"] = json!(false);
                            }
                            layout
                        });
                        result.push(json!({"target":target_json(&target),"title":title(window),"visible":scene.is_some(),"scene":scene}));
                        if result.len() > 256 || self.windows.len() > 512 {
                            return Err(failed(
                                "Window inventory exceeds retained identity budget",
                            ));
                        }
                    }
                    self.windows
                        .retain(|_, target| unsafe { IsWindow(hwnd(target.native_id)) }.as_bool());
                    Ok(json!({"windows":result}))
                }
                "observe" | "observe_next" => self.observe(request, until, op == "observe_next"),
                "probe_window_state" => self.probe_window_state(request, until),
                "read_text" => self.read_text(request, until),
                "capture" => {
                    self.capture(&parse_target(&request["target"])?, &request["crop"], until)
                }
                "bind_foreground_pixels" => self.bind_foreground_pixels(
                    &parse_target(&request["target"])?,
                    foreground_frame(&request["frame"])?,
                    until,
                ),
                _ if action => Ok(self.action(request, until)),
                _ => Err(Error::UnsupportedCapability),
            }
        })();
        result.unwrap_or_else(|error| windows_error_reply(error, action))
    }
    fn probe_window_state(&mut self, r: &Value, until: Instant) -> Result<Value, Error> {
        let target = parse_target(&r["target"])?;
        let desired = string(r, "state")?;
        if !["dialog", "unblocked", "closed"].contains(&desired) {
            return Err(Error::UnsupportedCapability);
        }
        let anchor = hwnd(target.native_id);
        if desired == "closed" && !unsafe { IsWindow(anchor) }.as_bool() {
            return Ok(json!({"status":"closed"}));
        }
        self.validate(&target)?;
        if desired == "closed" {
            return Ok(json!({"status":"pending","reason":"window_present"}));
        }
        if !visible(anchor) {
            return Ok(json!({"status":"pending","reason":"window_not_visible"}));
        }
        let enabled = unsafe { IsWindowEnabled(anchor) }.as_bool();
        if desired == "unblocked" {
            return if enabled {
                Ok(
                    json!({"status":"matched","kind":"window","relation":"same_window",
                "window":{"target":target_json(&target),"title":title(anchor),"visible":true}}),
                )
            } else {
                Ok(json!({"status":"pending","reason":"blocked_by_modal"}))
            };
        }
        if enabled {
            return Ok(json!({"status":"pending","reason":"dialog_not_present"}));
        }
        let mut candidates = Vec::new();
        let mut not_ready = false;
        for window in all_windows()? {
            check(until)?;
            if window == anchor
                || !visible(window)
                || !unsafe { IsWindowEnabled(window) }.as_bool()
                || !owned_window_chain(window, anchor, target.app.pid, until)?
            {
                continue;
            }
            let uia = self.uia()?;
            let element = unsafe { uia.ElementFromHandle(window) }.map_err(failed)?;
            let modal = unsafe {
                optional_pattern::<IUIAutomationWindowPattern>(&element, UIA_WindowPatternId)
            }?;
            let is_modal = match modal {
                Some(pattern) => unsafe { pattern.CurrentIsModal() }
                    .map_err(failed)?
                    .as_bool(),
                None => false,
            };
            if is_modal {
                candidates.push(window);
            } else {
                not_ready = true;
            }
        }
        self.validate(&target)?;
        if unsafe { IsWindowEnabled(anchor) }.as_bool() {
            return Ok(json!({"status":"pending","reason":"dialog_not_present"}));
        }
        if candidates.len() != 1 {
            return Ok(
                json!({"status":"pending","reason":if candidates.len()>1{"ambiguous_dialog"}else if not_ready{"dialog_not_ready"}else{"dialog_not_present"}}),
            );
        }
        let window = candidates[0];
        if !visible(window)
            || !owned_window_chain(window, anchor, target.app.pid, until)?
            || !unsafe { IsWindowEnabled(window) }.as_bool()
        {
            return Ok(json!({"status":"pending","reason":"dialog_not_ready"}));
        }
        let found = WindowTarget {
            app: target.app.clone(),
            native_id: id(window),
            generation: marker(window, true)?,
        };
        if self.windows.len() >= 512 && !self.windows.contains_key(&found.native_id) {
            return Err(failed("Window identity budget exhausted"));
        }
        self.windows.insert(found.native_id, found.clone());
        self.validate(&found)?;
        Ok(
            json!({"status":"matched","kind":"dialog","relation":"child_modal","window":{"target":target_json(&found),"title":title(window),"visible":true}}),
        )
    }
    fn observe(&mut self, r: &Value, until: Instant, next: bool) -> Result<Value, Error> {
        let target = parse_target(&r["target"])?;
        let window = self.validate(&target)?;
        let uia = self.uia().map_err(|error| match error {
            Error::BackendFailed(message) => Error::NativeFailure {
                code: "semantic_window_unavailable".into(),
                message,
            },
            other => other,
        })?;
        let token = if next {
            string(r, "binding")?.to_owned()
        } else {
            if self.queries.len() >= 8 {
                if !self.queries.values().any(|q| q.target == target) {
                    return Err(failed("Eight active semantic query limit"));
                }
            }
            uuid::Uuid::new_v4().to_string()
        };
        let mut q = if next {
            self.queries.remove(&token).ok_or(Error::StaleObservation)?
        } else {
            let limit = r["query"]["limit"].as_u64().unwrap_or(40) as usize;
            let role = r["query"]["role"].as_str().map(str::to_owned);
            let text = r["query"]["text"].as_str().map(str::to_lowercase);
            if !(1..=100).contains(&limit) || text.as_ref().is_some_and(String::is_empty) {
                return Err(failed("Invalid semantic query"));
            }
            let root = unsafe { uia.ElementFromHandle(window) }.map_err(uia_read_failure)?;
            let scope = &r["query"]["scope"];
            let mut first = root.clone();
            #[cfg(feature = "next-windows-uia")]
            let mut parent = None;
            let mut region = None;
            let mut capture_bounds = None;
            let mut source_render_size = None;
            match scope["kind"].as_str().unwrap_or("window") {
                "window" => (),
                "menu" => (),
                #[cfg(feature = "next-windows-uia")]
                "descendants" => {
                    let old = self
                        .queries
                        .get(string(scope, "binding")?)
                        .ok_or(Error::StaleObservation)?;
                    if old.target != target
                        || old.expires <= Instant::now()
                        || old.role.as_deref() != Some("group")
                        || old.menu_scope
                        || old.region.is_some()
                        || old.parent.is_some()
                        || old.gap.is_some()
                        || !old.frontier.is_empty()
                        || old.pending.is_some()
                        || role.as_deref() != Some("button")
                        || !unsafe { uia.CompareElements(&old.root, &old.scope_root) }
                            .map_err(failed)?
                            .as_bool()
                    {
                        return Err(Error::StaleObservation);
                    }
                    let selected = old.element(number(scope, "element")?, window)?;
                    locator::group(&uia, selected, window, target.app.pid, &root, until)?;
                    first = selected.element.clone();
                    parent = Some(selected.clone());
                }
                "subtree" => {
                    let old = self
                        .queries
                        .get(string(scope, "binding")?)
                        .ok_or(Error::StaleObservation)?;
                    if old.target != target || old.expires <= Instant::now() {
                        return Err(Error::StaleObservation);
                    }
                    first = old
                        .element(number(scope, "element")?, window)?
                        .element
                        .clone();
                    owned(&uia, &first, &old.root, until).map_err(retained_error)?;
                    owned(&uia, &first, &root, until).map_err(retained_error)?;
                    old.validate_region(window, &first, until)?;
                }
                "region" => {
                    let pixels = self
                        .pixels
                        .get(string(scope, "binding")?)
                        .ok_or(Error::StaleObservation)?;
                    if pixels.target != target || pixels.expires <= Instant::now() {
                        return Err(Error::StaleObservation);
                    }
                    if !equal_rect(pixels.bounds, rect(window)?)
                        || pixels.dpi != unsafe { GetDpiForWindow(window) }
                        || pixels.render_size != render_size(window)?
                    {
                        return Err(Error::TargetChanged);
                    }
                    let values = scope["rect"]
                        .as_array()
                        .filter(|r| r.len() == 4)
                        .ok_or(Error::InvalidPoint)?;
                    let coords = values
                        .iter()
                        .map(|v| {
                            v.as_f64()
                                .filter(|x| x.is_finite())
                                .ok_or(Error::InvalidPoint)
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    let (x, y, w, h) = (coords[0], coords[1], coords[2], coords[3]);
                    if x < 0.
                        || y < 0.
                        || w <= 0.
                        || h <= 0.
                        || x + w > f64::from(pixels.image.size[0])
                        || y + h > f64::from(pixels.image.size[1])
                    {
                        return Err(Error::InvalidPoint);
                    }
                    let edge = |axis: usize, coord: f64| {
                        pixels.image.source[axis]
                            + coord * pixels.image.source[axis + 2]
                                / f64::from(pixels.image.size[axis])
                    };
                    region = Some(RECT {
                        left: edge(0, x).floor() as i32,
                        top: edge(1, y).floor() as i32,
                        right: edge(0, x + w).ceil() as i32,
                        bottom: edge(1, y + h).ceil() as i32,
                    });
                    capture_bounds = Some((pixels.bounds, pixels.dpi));
                    source_render_size = Some(pixels.render_size);
                }
                _ => return Err(Error::UnsupportedCapability),
            }
            self.queries.retain(|_, q| q.target != target);
            Query {
                target: target.clone(),
                frontier: vec![(first.clone(), 0)],
                scope_root: first,
                #[cfg(feature = "next-windows-uia")]
                parent,
                menu_scope: scope["kind"] == "menu",
                root,
                visited: HashSet::new(),
                scanned: 0,
                elements: HashMap::new(),
                pending: None,
                role,
                text,
                limit,
                expires: Instant::now() + Duration::from_secs(15),
                gap: None,
                region,
                capture_bounds,
                render_size: source_render_size,
                texts: HashMap::new(),
            }
        };
        if q.target != target || q.expires <= Instant::now() {
            return Err(Error::StaleObservation);
        }
        if q.capture_bounds.is_some_and(|(bounds, dpi)| {
            rect(window).map_or(true, |now| !equal_rect(bounds, now))
                || dpi != unsafe { GetDpiForWindow(window) }
        }) {
            return Err(Error::TargetChanged);
        }
        if q.render_size
            .is_some_and(|saved| render_size(window).map_or(true, |now| now != saved))
        {
            return Err(Error::TargetChanged);
        }
        owned(&uia, &q.scope_root, &q.root, until).map_err(retained_error)?;
        let current_root = unsafe { uia.ElementFromHandle(window) }.map_err(failed)?;
        owned(&uia, &q.scope_root, &current_root, until).map_err(retained_error)?;
        #[cfg(feature = "next-windows-uia")]
        if let Some(parent) = &q.parent {
            locator::group(&uia, parent, window, target.app.pid, &current_root, until)?;
        }
        let walker = unsafe { uia.RawViewWalker() }.map_err(failed)?;
        let metadata_cache = super::discovery_cache::Cache::new(&uia);
        let page_started = Instant::now();
        let page_until = until.min(Instant::now() + Duration::from_millis(750));
        let mut output = Vec::new();
        let mut bytes = 0;
        let mut steps = 0;
        let (mut cached_nodes, mut live_metadata_nodes) = (0, 0);
        if let Some(row) = q.pending.take() {
            bytes = row.to_string().len();
            output.push(row);
        }
        while output.len() < q.limit
            && !q.frontier.is_empty()
            && Instant::now() < page_until
            && steps < 256
        {
            check(until)?;
            if q.scanned >= 8192 || q.elements.len() >= 4096 {
                q.frontier.clear();
                q.gap = Some("scan_limit".into());
                break;
            }
            let (element, depth) = q.frontier.pop().unwrap();
            q.scanned += 1;
            steps += 1;
            // UIA may attach a newly opened owned top-level dialog beneath its
            // disabled owner. It is a different semantic receiver, not content
            // of this query's HWND. Keep independent siblings, but prune that
            // dialog so app-selector read polling can select its own fresh root.
            let separate_window = if !q.menu_scope && depth > 0 {
                match unsafe { element.CurrentControlType() } {
                    Ok(control) if control == UIA_WindowControlTypeId => {
                        match unsafe { element.CurrentNativeWindowHandle() } {
                            Ok(handle) => {
                                let native = HWND(handle.0);
                                !native.0.is_null()
                                    && native != window
                                    && unsafe { GetAncestor(native, GA_ROOT) } == native
                            }
                            Err(_) => {
                                q.gap.get_or_insert("native_read_gap".into());
                                false
                            }
                        }
                    }
                    Ok(_) => false,
                    Err(_) => {
                        q.gap.get_or_insert("native_read_gap".into());
                        false
                    }
                }
            } else {
                false
            };
            if !(super::discovery::Branches {
                frontier: &mut q.frontier,
                visited: &mut q.visited,
                gap: &mut q.gap,
            })
            .admit(
                depth,
                || optional(unsafe { walker.GetNextSiblingElement(&element) }),
                || {
                    if separate_window {
                        Ok(None)
                    } else {
                        optional(unsafe { walker.GetFirstChildElement(&element) })
                    }
                },
                || owned_with_walker(&uia, &walker, &element, &q.scope_root, until),
                || runtime_id(&element),
            )? {
                continue;
            }
            if separate_window {
                continue;
            }
            if q.menu_scope {
                match in_menu_scope(&uia, &walker, &element, &q.root, until) {
                    Ok(true) => (),
                    Ok(false) => continue,
                    Err(Error::TimedOut) => return Err(Error::TimedOut),
                    Err(_) => {
                        q.gap.get_or_insert("native_read_gap".into());
                        continue;
                    }
                }
            }
            if let Some(expected) = q.role.as_deref() {
                match unsafe { element.CurrentControlType() } {
                    Ok(control) if role(control) != expected => continue,
                    Ok(_) => (),
                    Err(_) => {
                        q.gap.get_or_insert("native_read_gap".into());
                        continue;
                    }
                }
            }
            // Every branch was already queued: an irrelevant role must not
            // prune descendants. It does avoid names/pattern probes which are
            // unnecessary to prove that this exact node cannot match the role.
            let cached = metadata_cache.read(&element);
            if cached.is_some() {
                cached_nodes += 1;
            } else {
                live_metadata_nodes += 1;
            }
            let mut row = match element_row(&element, (q.elements.len() + 1) as u64, cached, window)
            {
                Ok(row) => row,
                Err(_) => {
                    q.gap.get_or_insert("native_read_gap".into());
                    continue;
                }
            };
            match discovery_matches(
                &row,
                q.role.as_deref(),
                q.text.as_deref(),
                q.region,
                || unsafe { element.CurrentBoundingRectangle() },
            ) {
                Ok(true) => (),
                Ok(false) => continue,
                Err(_) => {
                    q.gap.get_or_insert("native_read_gap".into());
                    continue;
                }
            }
            // Match complete native fields first. Only the published discovery
            // preview is shortened; read_text has a separate full-text contract.
            for (field, incomplete) in [("name", "name_incomplete"), ("value", "value_truncated")] {
                if let Some(value) = row[field].as_str() {
                    let mut chars = value.chars();
                    let preview = chars.by_ref().take(512).collect::<String>();
                    if chars.next().is_some() {
                        row[incomplete] = json!(true);
                    }
                    row[field] = json!(preview);
                }
            }
            row["label"] = json!(format!(
                "{} {}",
                row["role"].as_str().unwrap_or(""),
                row["name"].as_str().unwrap_or("")
            ));
            let incarnation = child_element_incarnation(&uia, &element, window, target.app.pid);
            if let Some((child, generation)) = incarnation {
                row["rebind_identity"] = json!(format!("hwnd:{}:{generation}", id(child)));
            }
            q.elements.insert(
                (q.elements.len() + 1) as u64,
                ObservedElement {
                    element,
                    incarnation,
                    #[cfg(feature = "next-windows-uia")]
                    locator_name: if matches!(row["role"].as_str(), Some("group" | "button"))
                        && row["name_incomplete"] != true
                    {
                        row["name"]
                            .as_str()
                            .filter(|s| !s.trim().is_empty() && s.chars().count() <= 256)
                            .map(str::to_owned)
                    } else {
                        None
                    },
                },
            );
            let size = row.to_string().len();
            if bytes + size > 12 * 1024 {
                q.pending = Some(row);
                break;
            }
            bytes += size;
            output.push(row);
        }
        self.validate(&target)?;
        // HWND identity alone cannot prove that a retained semantic subtree
        // still belongs to this window after UIA calls yielded to the app.
        let current_root = unsafe { uia.ElementFromHandle(window) }.map_err(failed)?;
        owned(&uia, &q.scope_root, &q.root, until).map_err(retained_error)?;
        owned(&uia, &q.scope_root, &current_root, until).map_err(retained_error)?;
        if q.capture_bounds.is_some_and(|(bounds, dpi)| {
            rect(window).map_or(true, |now| !equal_rect(bounds, now))
                || dpi != unsafe { GetDpiForWindow(window) }
        }) {
            return Err(Error::TargetChanged);
        }
        if q.render_size
            .is_some_and(|saved| render_size(window).map_or(true, |now| now != saved))
        {
            return Err(Error::TargetChanged);
        }
        let more = !q.frontier.is_empty() || q.pending.is_some();
        let reason = q.gap.clone().or_else(|| {
            more.then(|| {
                // A zero-match page is not proof that the provider has no such
                // controls or has not loaded yet. Report the actual page bound.
                if q.pending.is_some() {
                    "page_byte_limit"
                } else if output.len() >= q.limit {
                    "page_element_limit"
                } else if steps >= 256 {
                    "page_node_limit"
                } else {
                    "page_time_limit"
                }
                .into()
            })
        });
        if std::env::var("DTW_AX_READINESS_TRACE").ok().as_deref() == Some("1") {
            eprintln!(
                "DTW Windows discovery: {}",
                json!({"pid":std::process::id(),"page_scanned":steps,
                    "visited":q.visited.len(),"matched":output.len(),
                    "cached_nodes":cached_nodes,"live_metadata_nodes":live_metadata_nodes,
                    "elapsed_ms":page_started.elapsed().as_millis(),"has_more":more,"reason":reason})
            );
        }
        let reply = json!({"target":target_json(&target),"binding":token,"elements":output,"discovery":{"has_more":more,"complete":!more&&q.gap.is_none(),"reason":reason,"visited":q.visited.len()}});
        self.queries.insert(token, q);
        Ok(reply)
    }
    fn read_text(&mut self, r: &Value, until: Instant) -> Result<Value, Error> {
        let target = parse_target(&r["target"])?;
        let window = self.validate(&target)?;
        let token = string(r, "binding")?.to_owned();
        let mut q = self.queries.remove(&token).ok_or(Error::StaleObservation)?;
        let result = (|| {
            if q.target != target || q.expires <= Instant::now() {
                return Err(Error::StaleObservation);
            }
            let id = number(r, "element")?;
            let observed = q.element(id, window)?;
            let element = observed.element.clone();
            let uia = self.uia()?;
            let current_root = unsafe { uia.ElementFromHandle(window) }.map_err(failed)?;
            owned(&uia, &element, &q.root, until).map_err(retained_error)?;
            owned(&uia, &element, &current_root, until).map_err(retained_error)?;
            q.validate_region(window, &element, until)?;
            let current = element_text(&element, window)?;
            check(until)?;
            self.validate(&target)?;
            let current_root = unsafe { uia.ElementFromHandle(window) }.map_err(failed)?;
            owned(&uia, &element, &q.root, until).map_err(retained_error)?;
            owned(&uia, &element, &current_root, until).map_err(retained_error)?;
            q.validate_region(window, &element, until)?;
            observed.validate(window)?;
            if let Some(previous) = q.texts.get(&id) {
                if previous != &current {
                    return Err(Error::StaleObservation);
                }
            } else {
                if q.texts.values().map(String::len).sum::<usize>() + current.len()
                    > 8 * 1024 * 1024
                {
                    return Err(failed("Retained native text budget exhausted"));
                }
                q.texts.insert(id, current.clone());
            }
            let offset = u32::try_from(number(r, "offset")?).map_err(failed)?;
            let limit = u32::try_from(number(r, "limit")?).map_err(failed)?;
            let page = super::super::text_page::page(&current, offset, limit)?;
            let reply = json!({"target":target_json(&target),"text":page.text,"offset":page.offset,"next_offset":page.next_offset,"total_length":page.total_length,"unit":"utf16"});
            Ok(reply)
        })();
        if result.is_ok()
            || matches!(&result, Err(Error::UnsupportedCapability))
            || matches!(&result,Err(Error::NativeFailure{code,..}) if code=="invalid_text_range")
        {
            self.queries.insert(token, q);
        }
        result
    }
    fn capture(
        &mut self,
        target: &WindowTarget,
        crop: &Value,
        until: Instant,
    ) -> Result<Value, Error> {
        let window = self.validate(target)?;
        unsafe { DwmFlush() }.map_err(failed)?;
        let bounds = capture_bounds(window)?;
        let dpi = unsafe { GetDpiForWindow(window) };
        let rendered_size = render_size(window)?;
        let foreground = capture_foreground(window, target.app.pid)?;
        let source = capture_source(bounds, crop)?;
        let visible = screen_intersection(source)?;
        let displays =
            super::desktop::display_rects().ok_or_else(|| failed("Cannot read display bounds"))?;
        let covering = foreign_covering_rects(window, target.app.pid, visible, until)?;
        check(until)?;
        let mut rgba = capture_desktop(source, visible, &displays)?;
        self.validate(target)?;
        if !equal_rect(bounds, capture_bounds(window)?)
            || !equal_rect(visible, screen_intersection(source)?)
            || rendered_size != render_size(window)?
            || dpi == 0
            || dpi != unsafe { GetDpiForWindow(window) }
            || foreground != unsafe { GetForegroundWindow() }
            || super::desktop::display_rects().as_ref() != Some(&displays)
            || covering != foreign_covering_rects(window, target.app.pid, visible, until)?
        {
            return Err(Error::TargetChanged);
        }
        let masked = !covering.is_empty();
        for [left, top, right, bottom] in covering {
            clear_capture_rect(
                &mut rgba,
                source,
                RECT {
                    left,
                    top,
                    right,
                    bottom,
                },
            );
        }
        let dimensions = rect_geometry(source);
        let (size, pixels) = super::capture_scale::scale(
            rgba,
            dimensions[2] as u32,
            dimensions[3] as u32,
            !equal_rect(source, bounds),
        )
        .ok_or_else(capture_occluded)?;
        check(until)?;
        let frame = ForegroundFrame {
            bounds: rect_geometry(bounds),
            dpi,
            render_size: [rendered_size.0, rendered_size.1],
            source: dimensions,
            size,
        };
        let mut image = encode_png_rgba(size[0], size[1], &pixels)?;
        if masked {
            image["masked"] = json!(true);
        }
        image["foreground"] = foreground_json(frame);
        let mut binding = self.pixel_binding(target, bounds, frame)?;
        binding["image"] = image;
        Ok(binding)
    }
    fn bind_foreground_pixels(
        &mut self,
        target: &WindowTarget,
        expected: ForegroundFrame,
        until: Instant,
    ) -> Result<Value, Error> {
        let window = self.validate(target)?;
        capture_foreground(window, target.app.pid)?;
        let bounds = capture_bounds(window)?;
        let dpi = unsafe { GetDpiForWindow(window) };
        let (width, height) = render_size(window)?;
        if !expected.matches_geometry(rect_geometry(bounds), dpi, [width, height]) {
            return Err(Error::StaleObservation);
        }
        check(until)?;
        self.pixel_binding(target, bounds, expected)
    }
    fn pixel_binding(
        &mut self,
        target: &WindowTarget,
        bounds: RECT,
        frame: ForegroundFrame,
    ) -> Result<Value, Error> {
        self.pixels.retain(|_, p| p.target != *target);
        if self.pixels.len() >= 32 {
            return Err(failed("Pixel binding budget exhausted"));
        }
        let token = uuid::Uuid::new_v4().to_string();
        self.pixels.insert(
            token.clone(),
            Pixels {
                target: target.clone(),
                bounds,
                dpi: frame.dpi,
                render_size: (frame.render_size[0], frame.render_size[1]),
                image: frame.transform(),
                expires: Instant::now() + Duration::from_secs(15),
            },
        );
        Ok(json!({"target":target_json(target),"binding":token,"elements":[]}))
    }
    fn input_boundary(
        &self,
        target: &WindowTarget,
        window: HWND,
        until: Instant,
    ) -> Result<(), Error> {
        check(until)?;
        if input::closing() {
            return Err(Error::Closed);
        }
        self.validate(target)?;
        if !unsafe { IsWindowEnabled(window) }.as_bool()
            || unsafe { GetForegroundWindow() } != keyboard_window(window, target.app.pid)?
        {
            return Err(failed("Exact target is no longer enabled and foreground"));
        }
        Ok(())
    }
    fn window_input(
        &mut self,
        target: &WindowTarget,
        window: HWND,
        r: &Value,
        until: Instant,
        dispatched: &mut bool,
        route: &mut Option<&'static str>,
        preparation: &mut bool,
        confirmed: &mut Option<&str>,
        all_text_dispatched: &mut bool,
    ) -> Result<(), Error> {
        input::no_held_keys()?;
        let op = string(r, "operation")?;
        let pixel_anchored = op == "click" || (op == "scroll" && r["anchor"]["kind"] == "pixels");
        let mut segments: Vec<Vec<INPUT>> = Vec::new();
        let mut point: Option<PointerPoint> = None;
        let mut scroll = None;
        let mut text_target = None;
        let mut semantic_anchor: Option<(
            IUIAutomation,
            IUIAutomationElement,
            IUIAutomationElement,
            RECT,
            Option<RECT>,
        )> = None;
        match op {
            "typeText" => {
                segments = input::keyboard_segments(Some(string(r, "text")?), None)?;
                if r.get("binding").is_some() {
                    let query = self
                        .queries
                        .remove(string(r, "binding")?)
                        .ok_or(Error::StaleObservation)?;
                    if query.target != *target || query.expires <= Instant::now() {
                        return Err(Error::StaleObservation);
                    }
                    let element = query.element(number(r, "element")?, window)?;
                    let uia = self.uia()?;
                    owned(&uia, &element.element, &query.root, until)?;
                    query.validate_region(window, &element.element, until)?;
                    text_target = Some(element.clone());
                }
            }
            "keypress" => {
                let keys = r["keys"]
                    .as_array()
                    .ok_or(Error::InvalidObservation)?
                    .iter()
                    .map(|v| {
                        v.as_str()
                            .map(str::to_owned)
                            .ok_or(Error::InvalidObservation)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                segments = input::keyboard_segments(None, Some(&keys))?;
            }
            "scroll" => {
                let x = r["delta_x"].as_i64().ok_or(Error::InvalidObservation)?;
                let y = r["delta_y"].as_i64().ok_or(Error::InvalidObservation)?;
                if x.unsigned_abs() > 100 || y.unsigned_abs() > 100 || (x == 0 && y == 0) {
                    return Err(failed("Scroll needs nonzero wheel steps within -100..100"));
                }
                scroll = Some((x, y));
                match r["anchor"]["kind"].as_str() {
                    Some("pixels") => {
                        point = Some(self.pixel_point(
                            target,
                            window,
                            string(r, "binding")?,
                            &r["anchor"],
                        )?);
                    }
                    Some("element") => {
                        let q = self
                            .queries
                            .remove(string(r, "binding")?)
                            .ok_or(Error::StaleObservation)?;
                        if q.target != *target || q.expires <= Instant::now() {
                            return Err(Error::StaleObservation);
                        }
                        let element = q
                            .element(number(&r["anchor"], "element")?, window)?
                            .element
                            .clone();
                        let uia = self.uia()?;
                        owned(&uia, &element, &q.root, until)?;
                        q.validate_region(window, &element, until)?;
                        let bounds = capture_bounds(window)?;
                        let clipped =
                            scroll_element_rect(&uia, &element, &q.root, bounds, q.region, until)?;
                        point = Some((
                            bounds,
                            POINT {
                                x: clipped.left + (clipped.right - clipped.left) / 2,
                                y: clipped.top + (clipped.bottom - clipped.top) / 2,
                            },
                            unsafe { GetDpiForWindow(window) },
                            Some(q.expires),
                            q.render_size,
                        ));
                        semantic_anchor = Some((uia, element, q.root.clone(), clipped, q.region));
                    }
                    None => (),
                    _ => return Err(Error::InvalidObservation),
                }
            }
            "click" => {
                if r.get("modifiers").is_some() || r["button"] == "middle" {
                    return Err(Error::UnsupportedCapability);
                }
                point = Some(self.pixel_point(target, window, string(r, "binding")?, r)?);
                let (down, up) = match r["button"].as_str() {
                    Some("left") => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
                    Some("right") => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
                    _ => return Err(Error::InvalidObservation),
                };
                let count = number(r, "count")?;
                if !(1..=2).contains(&count) {
                    return Err(Error::InvalidObservation);
                }
                for _ in 0..count {
                    segments.push(vec![input::mouse(down, 0, 0, 0), input::mouse(up, 0, 0, 0)]);
                }
            }
            "focus" => (),
            _ => return Err(Error::UnsupportedCapability),
        }
        self.consume(target);
        self.validate(target)?;
        check(until)?;
        *route = Some("foreground");
        let mut cursor = super::cursor::Emitter::new(&r["cursor_feedback"], target);
        let focus_receiver = keyboard_window(window, target.app.pid)?;
        if op == "focus" {
            let focused =
                self.focus_window(target, focus_receiver, until, preparation, cursor.as_mut());
            *dispatched = *preparation;
            if focused? {
                self.input_boundary(target, window, until)?;
                *confirmed = Some("window_focused");
            } else if *dispatched {
                return Err(Error::NativeFailure {
                    code: "focus_unconfirmed".into(),
                    message: "Foreground activation was attempted but the requested window was not confirmed focused".into(),
                });
            }
            return Ok(());
        } else if !pixel_anchored {
            self.prepare_receiver(target, focus_receiver, until, preparation, cursor.as_mut())?;
        }
        self.input_boundary(target, window, until)?;
        if op == "scroll" && !pixel_anchored {
            self.prepare_pointer_surface(target, window, until)?;
        }
        let expected_hit = point
            .as_ref()
            .filter(|_| pixel_anchored)
            .map(|(_, point, _, _, _)| foreground_hit(window, target.app.pid, *point, until))
            .transpose()?;
        let text_scalars: Vec<char> = if op == "typeText" {
            input_sequence::normalized_text(string(r, "text")?)
                .chars()
                .collect()
        } else {
            Vec::new()
        };
        let mut delivery = if text_scalars.is_empty() {
            None
        } else {
            let must_verify = text_scalars.iter().any(|scalar| scalar.len_utf16() > 1);
            let guard = (|| {
                let uia = self.uia()?;
                let root = unsafe { uia.ElementFromHandle(window) }.map_err(failed)?;
                let focused = unsafe { uia.GetFocusedElement() }.map_err(failed)?;
                owned(&uia, &focused, &root, until)?;
                if let Some(expected) = &text_target {
                    expected.validate(window)?;
                    super::text_delivery::require_focus(&uia, &expected.element, &focused)?;
                }
                let guard =
                    super::text_delivery::TextDelivery::new(uia.clone(), focused.clone(), window)?;
                owned(&uia, &focused, &root, until)?;
                guard.focused()?;
                Ok(guard)
            })();
            self.input_boundary(target, window, until)?;
            match guard {
                Ok(guard) => Some(guard),
                Err(Error::UnsupportedCapability) if !must_verify && text_target.is_none() => None,
                Err(error) => return Err(error),
            }
        };
        // Scroll centers are computed after activation, which may move a window.
        if let Some((x, y)) = scroll {
            if point.is_none() {
                let bounds = unobstructed(window)?;
                let hit = POINT {
                    x: bounds.left + (bounds.right - bounds.left) / 2,
                    y: bounds.top + (bounds.bottom - bounds.top) / 2,
                };
                point = Some((bounds, hit, unsafe { GetDpiForWindow(window) }, None, None));
            }
            for (delta, flags, sign) in [(y, MOUSEEVENTF_WHEEL, -1i32), (x, MOUSEEVENTF_HWHEEL, 1)]
            {
                for _ in 0..delta.unsigned_abs() {
                    segments.push(vec![input::mouse(
                        flags,
                        (delta.signum() as i32 * sign * 120) as u32,
                        0,
                        0,
                    )]);
                }
            }
        }
        if let Some((_, hit, _, _, _)) = &point {
            segments.insert(0, vec![absolute_move(*hit)?]);
        }
        let mut placed = false;
        let mut sent_segments = 0;
        let mut wheel_admitted = false;
        let mut text_index = 0;
        let named_keypress = op == "keypress" && segments.len() == 1;
        let mut terminal_keypress_complete = false;
        let result = input_sequence::run(&segments, |step| match step {
            Step::Verify => {
                if terminal_keypress_complete
                    || (point.is_some() && sent_segments == segments.len())
                {
                    // A completed chord or pointer gesture may open a new
                    // surface. Retain stop/release checks without making an
                    // app transition a failure of the completed dispatch.
                    return input::terminal_keypress_boundary(until);
                }
                if placed && !*dispatched && !pixel_anchored {
                    self.prepare_pointer_surface(target, window, until)?;
                }
                self.input_boundary(target, window, until)?;
                input::no_held_keys()?;
                if let Some((uia, element, root, before, region)) =
                    semantic_anchor.as_ref().filter(|_| !wheel_admitted)
                {
                    let bounds = unobstructed(window)?;
                    let current = scroll_element_rect(uia, element, root, bounds, *region, until)?;
                    if !equal_rect(current, *before) {
                        return Err(Error::StaleObservation);
                    }
                    self.input_boundary(target, window, until)?;
                    input::no_held_keys()?;
                }
                if let Some((bounds, hit, dpi, expiry, rendered_size)) = &point {
                    let current_bounds = if pixel_anchored {
                        capture_bounds(window)?
                    } else {
                        unobstructed(window)?
                    };
                    if expiry.is_some_and(|expiry| expiry <= Instant::now())
                        || *dpi != unsafe { GetDpiForWindow(window) }
                        || !equal_rect(*bounds, current_bounds)
                        || rendered_size.is_some_and(|saved| {
                            render_size(window).map_or(true, |now| now != saved)
                        })
                    {
                        return Err(Error::StaleObservation);
                    }
                    let check_hit = |point| {
                        if let Some(expected) = expected_hit {
                            if foreground_hit(window, target.app.pid, point, until)? != expected {
                                return Err(Error::StaleObservation);
                            }
                            Ok(())
                        } else {
                            verify_point(window, target.app.pid, point)
                        }
                    };
                    check_hit(*hit)?;
                    if placed {
                        let mut current = POINT::default();
                        unsafe { GetCursorPos(&mut current) }.map_err(failed)?;
                        let tolerance = i32::from(!pixel_anchored);
                        if (current.x - hit.x).abs() > tolerance
                            || (current.y - hit.y).abs() > tolerance
                        {
                            return Err(failed("Pointer moved after placement"));
                        }
                        check_hit(current)?;
                    }
                }
                Ok(())
            }
            Step::Dispatch(segment) => {
                self.validate(target)?;
                if let Some(expected) = &text_target {
                    expected.validate(window)?;
                }
                if let Some(delivery) = &delivery {
                    delivery.focused()?;
                }
                let positioning = point.is_some() && !placed;
                let mut placement_attempted = false;
                let mut accepted = 0;
                let sent = input::send(
                    segment,
                    window,
                    until,
                    if positioning {
                        &mut placement_attempted
                    } else {
                        dispatched
                    },
                    &mut accepted,
                    named_keypress,
                );
                if let Some(delivery) = delivery.as_mut() {
                    let scalar = text_scalars[text_index];
                    delivery.inserted(scalar, accepted, segment.len());
                    text_index += 1;
                    terminal_keypress_complete = sent?.terminal_keypress();
                    *all_text_dispatched = text_index == text_scalars.len();
                    finish_delivery_read(Ok(()), input::cleanup_failed(), || {
                        if scalar.len_utf16() > 1 {
                            delivery.settle(|| self.input_boundary(target, window, until))?;
                        }
                        Ok(())
                    })?;
                } else {
                    terminal_keypress_complete = sent?.terminal_keypress();
                }
                if segment.iter().any(|event| unsafe {
                    event.r#type == INPUT_MOUSE
                        && event.Anonymous.mi.dwFlags.0 & (MOUSEEVENTF_WHEEL | MOUSEEVENTF_HWHEEL).0
                            != 0
                }) {
                    // The initial element admitted this fixed hit. Its content may
                    // now move; exact HWND, receiver, bounds, DPI and hit checks remain.
                    wheel_admitted = true;
                }
                if let (Some(cursor), Some((_, hit, _, _, _))) = (cursor.as_mut(), point.as_ref()) {
                    // Emit only after the entire native mouse segment was
                    // inserted. Partial/cleanup and keyboard events emit none.
                    let down = segment.iter().any(|event| unsafe {
                        event.r#type == INPUT_MOUSE
                            && event.Anonymous.mi.dwFlags.0
                                & (MOUSEEVENTF_LEFTDOWN | MOUSEEVENTF_RIGHTDOWN).0
                                != 0
                    });
                    cursor.system_pointer(hit.x, hit.y, down);
                }
                sent_segments += 1;
                if point.is_some() {
                    placed = true;
                }
                // Let normal event processing expose close/focus/overlay changes
                // before validating the next complete segment. This is no proof of effect.
                std::thread::sleep(Duration::from_millis(if point.is_some() { 25 } else { 3 }));
                Ok(())
            }
        });
        finish_delivery_read(result, input::cleanup_failed(), || {
            if let Some(delivery) = delivery.as_mut() {
                delivery.settle(|| self.input_boundary(target, window, until))?;
                if *all_text_dispatched {
                    *confirmed = Some("text_present_in_focused_control");
                }
            }
            Ok(())
        })
    }
    fn pixel_point(
        &mut self,
        target: &WindowTarget,
        window: HWND,
        token: &str,
        coordinates: &Value,
    ) -> Result<PointerPoint, Error> {
        let pixels = self.pixels.remove(token).ok_or(Error::StaleObservation)?;
        if pixels.target != *target {
            return Err(Error::StaleObservation);
        }
        pixels.validate_geometry(window)?;
        let hit = pixels.point(coordinates)?;
        Ok((
            pixels.bounds,
            hit,
            pixels.dpi,
            Some(pixels.expires),
            Some(pixels.render_size),
        ))
    }
    fn prepare_pointer_surface(
        &mut self,
        target: &WindowTarget,
        window: HWND,
        until: Instant,
    ) -> Result<(), Error> {
        let ready = (Instant::now() + Duration::from_millis(250)).min(until);
        loop {
            self.input_boundary(target, window, until)?;
            match unobstructed(window) {
                Ok(_) => return Ok(()),
                Err(Error::NativeFailure { code, .. }) if code == "windows_capture_occluded" => {
                    if Instant::now() >= ready {
                        return Err(Error::NativeFailure {
                            code,
                            message: "The target is still covered after foreground preparation. Uncover the window before taking a fresh capture and trying again.".into(),
                        });
                    }
                    std::thread::sleep(Duration::from_millis(15));
                }
                Err(error) => return Err(error),
            }
        }
    }
    fn prepare_receiver(
        &mut self,
        target: &WindowTarget,
        window: HWND,
        until: Instant,
        preparation: &mut bool,
        cursor: Option<&mut super::cursor::Emitter>,
    ) -> Result<(), Error> {
        if self.focus_window(target, window, until, preparation, cursor)? {
            Ok(())
        } else {
            Err(Error::NativeFailure {
                code: "target_unavailable".into(),
                message: "The selected window could not receive this action. Observe the app before continuing.".into(),
            })
        }
    }
    fn focus_window(
        &mut self,
        target: &WindowTarget,
        window: HWND,
        until: Instant,
        dispatched: &mut bool,
        cursor: Option<&mut super::cursor::Emitter>,
    ) -> Result<bool, Error> {
        match input::focus(window, until, dispatched) {
            Ok(()) => return Ok(true),
            Err(Error::NativeFailure { code, .. }) if code == "foreground_unavailable" => {}
            Err(error) => return Err(error),
        }
        // A keyboard payload is still forbidden. Use CUA's coordinate-routed
        // pointer primitive only on a proven native caption, with no client
        // control activation or synthetic business shortcut.
        if target.native_id != id(window)
            || unsafe { GetWindowLongW(window, GWL_STYLE) } as u32 & WS_CAPTION.0 != WS_CAPTION.0
        {
            return Ok(false);
        }
        self.validate(target)?;
        let bounds = capture_bounds(window)?;
        let mut client = POINT::default();
        unsafe { ClientToScreen(window, &mut client) }
            .ok()
            .map_err(failed)?;
        let preferred_y = bounds.top + (client.y - bounds.top) / 3;
        let last = self.last_caption.as_ref().filter(|(previous, _, when)| {
            *previous == target.native_id
                && when.elapsed() < Duration::from_millis(unsafe { GetDoubleClickTime() } as u64)
        });
        // A caption hit must already be exposed on the desktop.
        let mut candidate = None;
        'caption: for y in [
            preferred_y,
            bounds.top + 16,
            bounds.top + 24,
            bounds.top + 32,
            bounds.top + 40,
            bounds.top + 48,
        ] {
            for numerator in [2, 1, 3] {
                let point = POINT {
                    x: bounds.left + (bounds.right - bounds.left) * numerator / 4,
                    y,
                };
                if point.x <= bounds.left
                    || point.x >= bounds.right
                    || point.y <= bounds.top
                    || point.y >= bounds.bottom
                {
                    continue;
                }
                if last.is_some_and(|(_, last, _)| {
                    (point.x - last.x).abs() < 16 && (point.y - last.y).abs() < 16
                }) {
                    continue;
                }
                if verify_point(window, target.app.pid, point).is_err() {
                    continue;
                }
                match gestures::caption_activation_hit(window, point, until) {
                    Ok(true) => {
                        candidate = Some(point);
                        break 'caption;
                    }
                    Ok(false) => {}
                    Err(Error::BackendFailed(_)) => {
                        check(until)?;
                        return Ok(false);
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        let Some(point) = candidate else {
            return Ok(false);
        };
        self.validate(target)?;
        if !equal_rect(bounds, capture_bounds(window)?)
            || !gestures::caption_activation_hit(window, point, until)?
        {
            return Err(Error::StaleObservation);
        }
        verify_point(window, target.app.pid, point)?;
        self.last_caption = Some((target.native_id, point, Instant::now()));
        super::pointer::pen_tap(point, until, dispatched)?;
        if let Some(cursor) = cursor {
            cursor.system_pointer(point.x, point.y, true);
        }
        let settle = until.min(Instant::now() + Duration::from_millis(200));
        while unsafe { GetForegroundWindow() } != window && Instant::now() < settle {
            check(until)?;
            super::execution_scope::check()?;
            std::thread::sleep(Duration::from_millis(5));
        }
        self.validate(target)?;
        if unsafe { GetForegroundWindow() } != window {
            return Ok(false);
        }
        // Foreground activation alone does not settle synthetic pen-up. Its
        // delayed promoted move must not follow the business mouse placement.
        // Reuse CUA's exact receiver queue tail, then acknowledge its real point.
        if !equal_rect(bounds, capture_bounds(window)?)
            || !gestures::caption_activation_hit(window, point, until)?
        {
            return Err(Error::StaleObservation);
        }
        verify_point(window, target.app.pid, point)?;
        input::drain_caption(window, absolute_move(point)?, until)?;
        let end = until.min(Instant::now() + Duration::from_millis(200));
        loop {
            check(until)?;
            super::execution_scope::check()?;
            self.validate(target)?;
            if unsafe { GetForegroundWindow() } != window {
                return Err(failed("Caption receiver changed before pointer settlement"));
            }
            let mut actual = POINT::default();
            unsafe { GetCursorPos(&mut actual) }.map_err(failed)?;
            if (actual.x - point.x).abs() <= 1 && (actual.y - point.y).abs() <= 1 {
                if std::env::var("DTW_INPUT_TRACE").ok().as_deref() == Some("1") {
                    eprintln!(
                        "DTW_WINDOWS_CAPTION_SETTLED expected={},{} actual={},{} queue_tail=read",
                        point.x, point.y, actual.x, actual.y
                    );
                }
                break;
            }
            if Instant::now() >= end {
                return Err(failed(
                    "Caption pointer preparation delivery is unconfirmed",
                ));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        input::no_held_keys()?;
        super::execution_scope::after_focus(window)?;
        Ok(true)
    }
    fn semantic_admission(
        &self,
        target: &WindowTarget,
        window: HWND,
        uia: &IUIAutomation,
        element: &IUIAutomationElement,
        query: &Query,
        until: Instant,
    ) -> Result<input_sequence::Mutation<'static>, Error> {
        self.semantic_checks(target, window, uia, element, query, until)?;
        self.input_boundary(target, window, until)?;
        input::mutation(until)
    }
    fn semantic_checks(
        &self,
        target: &WindowTarget,
        window: HWND,
        uia: &IUIAutomation,
        element: &IUIAutomationElement,
        query: &Query,
        until: Instant,
    ) -> Result<(), Error> {
        // Pattern and property getters can block. Re-prove membership after
        // those reads, while still outside the active mutation/cleanup interval.
        if !unsafe { element.CurrentIsEnabled() }
            .map_err(failed)?
            .as_bool()
        {
            return Err(Error::ElementNotPressable);
        }
        owned(uia, element, &query.root, until)?;
        query.validate_region(window, element, until)?;
        self.validate(target)?;
        if !unsafe { IsWindowEnabled(window) }.as_bool() {
            return Err(failed("Target is disabled by a modal window"));
        }
        Ok(())
    }
    fn action(&mut self, r: &Value, until: Instant) -> Value {
        let mut dispatched = false;
        let mut preparation = false;
        let mut route = None;
        let mut confirmed = None;
        let mut text_payload_dispatched = false;
        let result = (|| {
            let target = parse_target(&r["target"])?;
            let window = self.validate(&target)?;
            let op = string(r, "operation")?;
            let _lease = input::Lease::acquire(until)?;
            self.validate(&target)?;
            super::execution_scope::admit(&target.app, window)?;
            // Disabled top-level parents cannot receive input through an open modal.
            if !unsafe { IsWindowEnabled(window) }.as_bool() {
                return Err(failed("Target is disabled by a modal window"));
            }
            if matches!(op, "move" | "drag") {
                route = Some("foreground");
                self.pointer_input(&target, window, r, until, &mut dispatched)?;
            } else if op == "press" || op == "setValue" {
                let token = string(r, "binding")?;
                let q = self.queries.remove(token).ok_or(Error::StaleObservation)?;
                if q.target != target || q.expires <= Instant::now() {
                    return Err(Error::StaleObservation);
                }
                let observed = q.element(number(r, "element")?, window)?;
                let element = observed.element.clone();
                let uia = self.uia()?;
                #[cfg(feature = "next-windows-uia")]
                let strict = q.parent.is_some() || r.get("_locator_before_us").is_some();
                #[cfg(not(feature = "next-windows-uia"))]
                let strict = false;
                #[cfg(feature = "next-windows-uia")]
                let preparation_scope = if strict {
                    let scope = locator::prove(&uia, &q, observed, window, r, until)?;
                    unsafe {
                        element
                            .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    }
                    .map_err(|_| Error::UnsupportedCapability)?;
                    locator::deadline(r)?;
                    Some(scope)
                } else {
                    None
                };
                owned(&uia, &element, &q.root, until)?;
                if !unsafe { element.CurrentIsEnabled() }
                    .map_err(failed)?
                    .as_bool()
                {
                    return Err(Error::ElementNotPressable);
                }
                self.consume(&target);
                self.validate(&target)?;
                check(until)?;
                let receiver = keyboard_window(window, target.app.pid)?;
                let mut cursor = super::cursor::Emitter::new(&r["cursor_feedback"], &target);
                #[cfg(feature = "next-windows-uia")]
                if let Some(scope) = preparation_scope {
                    scope.confirm(r, until)?;
                }
                self.prepare_receiver(&target, receiver, until, &mut preparation, cursor.as_mut())?;
                observed.validate(window)?;
                route = Some("foreground");
                let feedback = if op == "press" && cursor.is_some() {
                    semantic_click_point(&uia, &element, window, target.app.pid)
                } else {
                    None
                };
                let mut menu_expansion = None;
                if !strict
                    && op == "press"
                    && unsafe { element.CurrentControlType() }.map_err(failed)?
                        == UIA_MenuItemControlTypeId
                {
                    if let Some(pattern) = unsafe {
                        optional_pattern::<IUIAutomationExpandCollapsePattern>(
                            &element,
                            UIA_ExpandCollapsePatternId,
                        )
                    }? {
                        let state =
                            unsafe { pattern.CurrentExpandCollapseState() }.map_err(failed)?;
                        if state != ExpandCollapseState_LeafNode {
                            menu_expansion = Some((pattern, state));
                        }
                    }
                }
                if let Some((pattern, state)) = menu_expansion {
                    // Menu headers expand; leaf commands invoke. Some providers
                    // advertise both patterns but reject or block header Invoke.
                    // Select the operation before dispatch, never after failure.
                    let _mutation =
                        self.semantic_admission(&target, window, &uia, &element, &q, until)?;
                    dispatched = true;
                    if state == ExpandCollapseState_Expanded {
                        unsafe { pattern.Collapse() }.map_err(failed)?;
                    } else {
                        unsafe { pattern.Expand() }.map_err(failed)?;
                    }
                } else if op == "setValue" {
                    let pattern = unsafe {
                        element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    }
                    .map_err(failed)?;
                    if unsafe { pattern.CurrentIsReadOnly() }
                        .map_err(failed)?
                        .as_bool()
                    {
                        return Err(Error::UnsupportedCapability);
                    }
                    let value = string(r, "value")?;
                    if !input_sequence::valid_text(value, true) {
                        return Err(failed("Value exceeds the UTF-8/encoded input contract"));
                    }
                    let value = if value.contains('\n') {
                        super::edit_delivery::setter_value(
                            unsafe { element.CurrentNativeWindowHandle() }.map_err(failed)?,
                            window,
                            value,
                        )?
                    } else {
                        value.to_owned()
                    };
                    if !input_sequence::valid_text(&value, true) {
                        return Err(failed("Native value exceeds the encoded input contract"));
                    }
                    let native_value = BSTR::from(value.as_str());
                    let _mutation =
                        self.semantic_admission(&target, window, &uia, &element, &q, until)?;
                    dispatched = true;
                    unsafe { pattern.SetValue(&native_value) }.map_err(failed)?;
                    text_payload_dispatched = true;
                    drop(_mutation);
                    let matches = (|| {
                        check(until).ok()?;
                        if unsafe { element.CurrentIsPassword() }.ok()?.as_bool() {
                            return None;
                        }
                        let matches = match native_edit_text(&element, window).ok()? {
                            Some(actual) => actual == value,
                            None => unsafe { pattern.CurrentValue() }.ok()? == native_value,
                        };
                        owned(&uia, &element, &q.root, until).ok()?;
                        self.validate(&target).ok()?;
                        observed.validate(window).ok()?;
                        check(until).ok()?;
                        Some(matches)
                    })();
                    confirmed = crate::backends::error_wire::value_postcondition(matches)?;
                } else if let Ok(pattern) = unsafe {
                    element.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                } {
                    self.semantic_checks(&target, window, &uia, &element, &q, until)?;
                    // Scope proof calls into the provider. Complete it before
                    // acquiring the mutation guard needed by input cleanup.
                    #[cfg(feature = "next-windows-uia")]
                    let invoke_scope = if strict {
                        Some(locator::prove(&uia, &q, observed, window, r, until)?)
                    } else {
                        None
                    };
                    self.input_boundary(&target, window, until)?;
                    let _mutation = input::mutation(until)?;
                    #[cfg(feature = "next-windows-uia")]
                    if let Some(scope) = invoke_scope {
                        scope.before_invoke(r, until)?;
                    }
                    dispatched = true;
                    unsafe { pattern.Invoke() }.map_err(failed)?;
                } else if strict {
                    return Err(Error::UnsupportedCapability);
                } else if let Ok(pattern) = unsafe {
                    element.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                } {
                    let _mutation =
                        self.semantic_admission(&target, window, &uia, &element, &q, until)?;
                    dispatched = true;
                    unsafe { pattern.Toggle() }.map_err(failed)?;
                } else if let Ok(pattern) = unsafe {
                    element.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                        UIA_SelectionItemPatternId,
                    )
                } {
                    let _mutation =
                        self.semantic_admission(&target, window, &uia, &element, &q, until)?;
                    dispatched = true;
                    unsafe { pattern.Select() }.map_err(failed)?;
                } else if let Some(pattern) = unsafe {
                    optional_pattern::<IUIAutomationExpandCollapsePattern>(
                        &element,
                        UIA_ExpandCollapsePatternId,
                    )
                }? {
                    let state = unsafe { pattern.CurrentExpandCollapseState() }.map_err(failed)?;
                    let _mutation =
                        self.semantic_admission(&target, window, &uia, &element, &q, until)?;
                    dispatched = true;
                    if state == ExpandCollapseState_Expanded {
                        unsafe { pattern.Collapse() }.map_err(failed)?;
                    } else {
                        unsafe { pattern.Expand() }.map_err(failed)?;
                    }
                } else {
                    return Err(Error::ElementNotPressable);
                }
                if let (Some(cursor), Some(point)) = (cursor.as_mut(), feedback) {
                    cursor.virtual_pointer(point.x, point.y, true);
                }
            } else {
                self.window_input(
                    &target,
                    window,
                    r,
                    until,
                    &mut dispatched,
                    &mut route,
                    &mut preparation,
                    &mut confirmed,
                    &mut text_payload_dispatched,
                )?;
            }
            Ok(())
        })();
        let mut reply = match result {
            Ok(()) if r["operation"] == "focus" && !dispatched => {
                json!({"dispatch":"not_dispatched","postcondition":confirmed})
            }
            Ok(()) => json!({"dispatch":"dispatched","postcondition":confirmed}),
            Err(error) => {
                let mut result = windows_error_reply(error, true);
                if text_payload_dispatched {
                    result["dispatch"] = json!("dispatched");
                } else if dispatched {
                    result["dispatch"] = json!("unknown");
                }
                result
            }
        };
        reply["input_route"] = json!(route);
        reply["focus_preparation"] =
            json!({"attempted":preparation,"target_payload_issued":dispatched});
        if input::cleanup_failed() {
            reply["shutdown_error"] = json!({"code":"input_cleanup_failed","message":"Paired input, accepted text delivery or transaction lease cleanup is unconfirmed"});
        }
        reply
    }
}
fn finish_delivery_read(
    result: Result<(), Error>,
    cleanup_failed: bool,
    settle: impl FnOnce() -> Result<(), Error>,
) -> Result<(), Error> {
    if cleanup_failed {
        return result.and(Err(Error::NativeFailure {
            code: "input_cleanup_unconfirmed".into(),
            message:
                "Input or queue cleanup is unconfirmed; further UIA delivery reads were skipped"
                    .into(),
        }));
    }
    settle()?;
    result
}
fn optional(
    result: windows::core::Result<IUIAutomationElement>,
) -> Result<Option<IUIAutomationElement>, Error> {
    match result {
        Ok(e) => Ok(Some(e)),
        // windows-rs 0.58 represents S_OK + a null interface as Error::empty
        // (code 0). E_POINTER and all real failures are not normal tree ends.
        Err(e) if e.code().0 == 0 => Ok(None),
        Err(e) => Err(failed(e)),
    }
}
fn runtime_id(element: &IUIAutomationElement) -> Result<Vec<i32>, Error> {
    unsafe {
        let array = element.GetRuntimeId().map_err(failed)?;
        let result = runtime_id_array(array);
        if !array.is_null() {
            let _ = SafeArrayDestroy(array);
        }
        result
    }
}
// UIA client arrays are one-dimensional, zero-based VT_I4. Validate before
// reading; a provider's empty/malformed array is never an element identity.
unsafe fn runtime_id_array(
    array: *const windows::Win32::System::Com::SAFEARRAY,
) -> Result<Vec<i32>, Error> {
    if array.is_null()
        || SafeArrayGetDim(array) != 1
        || SafeArrayGetElemsize(array) != 4
        || SafeArrayGetVartype(array).map_err(failed)? != VT_I4
    {
        return Err(failed("Invalid UIA runtime ID array shape"));
    }
    let lo = SafeArrayGetLBound(array, 1).map_err(failed)?;
    let hi = SafeArrayGetUBound(array, 1).map_err(failed)?;
    let count = hi
        .checked_add(1)
        .filter(|n| lo == 0 && *n > 0 && *n <= 64)
        .ok_or_else(|| failed(format!("Invalid UIA runtime ID bounds: {lo}..{hi}")))?;
    let mut values = Vec::with_capacity(count as usize);
    for index in 0..count {
        let mut value = 0i32;
        SafeArrayGetElement(array, &index, (&mut value as *mut i32).cast()).map_err(failed)?;
        values.push(value);
    }
    Ok(values)
}
pub(super) fn role(id: UIA_CONTROLTYPE_ID) -> &'static str {
    match id.0 {
        50000 => "button",
        50002 => "checkbox",
        50003 => "combo_box",
        50004 => "text_field",
        50005 => "link",
        50007 => "list_item",
        50008 => "list",
        50011 => "menu_item",
        50013 => "radio_button",
        50018 => "tab",
        50019 => "tab_item",
        50020 => "text",
        50023 => "tree",
        50024 => "tree_item",
        50025 => "custom",
        #[cfg(feature = "next-windows-uia")]
        50026 => "group",
        50028 => "data_grid",
        50029 => "data_item",
        50030 => "document",
        50032 => "window",
        50033 => "pane",
        50036 => "table",
        _ => "unknown",
    }
}
// Preserve native failure versus a genuinely unavailable pattern. The typed
// GetCurrentPatternAs wrapper turns S_OK + null into Err(Error::empty()),
// so retain the HRESULT and nullable out pointer at this boundary.
fn pattern_present(status: HRESULT, is_null: bool) -> windows::core::Result<bool> {
    if status == E_NOINTERFACE || status.0 as u32 == UIA_E_NOTSUPPORTED {
        return Ok(false);
    }
    status.ok()?;
    Ok(!is_null)
}
unsafe fn toggle_pattern(
    element: &IUIAutomationElement,
) -> Result<Option<IUIAutomationTogglePattern>, Error> {
    optional_pattern(element, UIA_TogglePatternId)
}
pub(super) unsafe fn optional_pattern<P: Interface>(
    element: &IUIAutomationElement,
    id: UIA_PATTERN_ID,
) -> Result<Option<P>, Error> {
    let mut pointer = std::ptr::null_mut();
    let status = (Interface::vtable(element).GetCurrentPatternAs)(
        Interface::as_raw(element),
        id,
        &P::IID,
        &mut pointer,
    );
    if !pattern_present(status, pointer.is_null()).map_err(failed)? {
        return Ok(None);
    }
    Ok(Some(P::from_raw(pointer)))
}
fn toggle_value(
    state: windows::core::Result<ToggleState>,
) -> windows::core::Result<Option<String>> {
    state.map(|state| match state.0 {
        0 => Some("0".into()),
        1 => Some("1".into()),
        2 => Some("2".into()),
        _ => None, // Unknown provider values are not evidence that a control is off.
    })
}
fn in_menu_scope(
    uia: &IUIAutomation,
    walker: &IUIAutomationTreeWalker,
    element: &IUIAutomationElement,
    root: &IUIAutomationElement,
    until: Instant,
) -> Result<bool, Error> {
    let mut current = element.clone();
    for _ in 0..65 {
        check(until)?;
        let control = unsafe { current.CurrentControlType() }.map_err(failed)?;
        if control == UIA_MenuControlTypeId || control == UIA_MenuBarControlTypeId {
            return Ok(true);
        }
        if unsafe { uia.CompareElements(&current, root) }
            .map_err(failed)?
            .as_bool()
        {
            return Ok(false);
        }
        current =
            optional(unsafe { walker.GetParentElement(&current) })?.ok_or(Error::TargetChanged)?;
    }
    Err(Error::TargetChanged)
}
fn element_row(
    e: &IUIAutomationElement,
    id: u64,
    cached: Option<super::discovery_cache::Metadata>,
    window: HWND,
) -> Result<Value, Error> {
    unsafe {
        let metadata = super::discovery_cache::metadata_or_live(cached, || {
            Ok(super::discovery_cache::Metadata {
                control: e.CurrentControlType().map_err(failed)?,
                name: e.CurrentName().map_err(failed)?.to_string(),
                enabled: e.CurrentIsEnabled().map_err(failed)?.as_bool(),
                patterns: None,
            })
        })?;
        let role = role(metadata.control);
        let (name, enabled) = (metadata.name, metadata.enabled);
        let patterns = metadata.patterns;
        let mut actions = Vec::new();
        let toggle = if patterns.as_ref().is_some_and(|patterns| !patterns.toggle) {
            None
        } else {
            toggle_pattern(e)?
        };
        let can_press = if let Some(patterns) = &patterns {
            patterns.invoke || patterns.toggle || patterns.selection
        } else {
            optional_pattern::<IUIAutomationInvokePattern>(e, UIA_InvokePatternId)?.is_some()
                || toggle.is_some()
                || optional_pattern::<IUIAutomationSelectionItemPattern>(
                    e,
                    UIA_SelectionItemPatternId,
                )?
                .is_some()
        };
        let can_press = can_press
            || (role == "menu_item"
                && optional_pattern::<IUIAutomationExpandCollapsePattern>(
                    e,
                    UIA_ExpandCollapsePatternId,
                )?
                .is_some());
        if can_press {
            actions.push("press");
        }
        let value = if let Some(pattern) = toggle {
            toggle_value(pattern.CurrentToggleState()).map_err(failed)?
        } else if let Some(pattern) = if patterns.as_ref().is_some_and(|patterns| !patterns.value) {
            None
        } else {
            optional_pattern::<IUIAutomationValuePattern>(e, UIA_ValuePatternId)?
        } {
            if !pattern.CurrentIsReadOnly().map_err(failed)?.as_bool() {
                actions.push("setValue");
            }
            if e.CurrentIsPassword().map_err(failed)?.as_bool() {
                None
            } else {
                Some(pattern.CurrentValue().map_err(failed)?.to_string())
            }
        } else {
            None
        };
        let focused = matches!(role, "text_field" | "text_area" | "combo_box")
            && GetForegroundWindow() == window
            && e.CurrentHasKeyboardFocus()
                .is_ok_and(|value| value.as_bool())
            && GetForegroundWindow() == window;
        // Runtime IDs may be reused over time. They support view comparison,
        // never cross-observation action renewal; no rebind credential is issued.
        Ok(
            json!({"id":id,"identity":runtime_id(e).ok().map(|id| format!("uia:{id:?}")).filter(|id|id.len()<=256),"label":format!("{role} {name}"),"role":role,"name":name,"value":value,"enabled":enabled,"actions":actions,"focused":focused}),
        )
    }
}
fn native_edit_text(element: &IUIAutomationElement, window: HWND) -> Result<Option<String>, Error> {
    let native = unsafe { element.CurrentNativeWindowHandle() }.map_err(failed)?;
    let text = super::edit_delivery::read_control(native, window)?;
    if text.is_some() && unsafe { element.CurrentNativeWindowHandle() }.map_err(failed)? != native {
        return Err(Error::StaleObservation);
    }
    Ok(text)
}
fn element_text(element: &IUIAutomationElement, window: HWND) -> Result<String, Error> {
    unsafe {
        if element.CurrentIsPassword().map_err(failed)?.as_bool() {
            return Err(Error::UnsupportedCapability);
        }
        if let Some(text) = native_edit_text(element, window)? {
            return Ok(text);
        }
        let text = if let Some(pattern) =
            optional_pattern::<IUIAutomationTextPattern>(element, UIA_TextPatternId)?
        {
            pattern
                .DocumentRange()
                .map_err(failed)?
                .GetText(1_048_577)
                .map_err(failed)?
                .to_string()
        } else if let Some(pattern) =
            optional_pattern::<IUIAutomationValuePattern>(element, UIA_ValuePatternId)?
        {
            pattern.CurrentValue().map_err(failed)?.to_string()
        } else if element.CurrentControlType().map_err(failed)? == UIA_TextControlTypeId {
            element.CurrentName().map_err(failed)?.to_string()
        } else {
            return Err(Error::UnsupportedCapability);
        };
        if text.encode_utf16().count() > 1_048_576 {
            return Err(failed("Native text exceeds retained full-text budget"));
        }
        Ok(text)
    }
}
fn retained_error(error: Error) -> Error {
    match error {
        Error::TargetChanged => Error::StaleObservation,
        other => other,
    }
}
fn owned(
    uia: &IUIAutomation,
    element: &IUIAutomationElement,
    root: &IUIAutomationElement,
    until: Instant,
) -> Result<(), Error> {
    let walker = unsafe { uia.RawViewWalker() }.map_err(failed)?;
    owned_with_walker(uia, &walker, element, root, until)
}
fn owned_with_walker(
    uia: &IUIAutomation,
    walker: &IUIAutomationTreeWalker,
    element: &IUIAutomationElement,
    root: &IUIAutomationElement,
    until: Instant,
) -> Result<(), Error> {
    // One page already owns this same raw-view walker. Reuse it for each
    // ancestry proof rather than requesting another COM walker per node; all
    // parent/CompareElements reads and the original deadline remain fresh.
    let mut cursor = element.clone();
    for _ in 0..128 {
        check(until)?;
        if unsafe { uia.CompareElements(&cursor, root) }
            .map_err(failed)?
            .as_bool()
        {
            return Ok(());
        }
        cursor = unsafe { walker.GetParentElement(&cursor) }.map_err(failed)?;
    }
    Err(Error::TargetChanged)
}
fn owned_window_chain(
    mut window: HWND,
    anchor: HWND,
    pid: u32,
    until: Instant,
) -> Result<bool, Error> {
    let mut visited = HashSet::new();
    for _ in 0..128 {
        check(until)?;
        if window == anchor {
            return Ok(true);
        }
        if window.0.is_null() || !visited.insert(id(window)) {
            return Ok(false);
        }
        let mut actual = 0;
        unsafe {
            GetWindowThreadProcessId(window, Some(&mut actual));
        }
        if actual != pid || unsafe { GetAncestor(window, GA_ROOT) } != window {
            return Ok(false);
        }
        window = unsafe { GetWindow(window, GW_OWNER) }.unwrap_or_default();
    }
    Ok(false)
}
fn clipped_rect(a: RECT, b: RECT) -> Result<RECT, Error> {
    let result = RECT {
        left: a.left.max(b.left),
        top: a.top.max(b.top),
        right: a.right.min(b.right),
        bottom: a.bottom.min(b.bottom),
    };
    if result.left >= result.right || result.top >= result.bottom {
        Err(Error::ElementNotFound)
    } else {
        Ok(result)
    }
}
fn scroll_element_rect(
    uia: &IUIAutomation,
    element: &IUIAutomationElement,
    root: &IUIAutomationElement,
    bounds: RECT,
    region: Option<RECT>,
    until: Instant,
) -> Result<RECT, Error> {
    if unsafe { element.CurrentIsOffscreen() }
        .map_err(failed)?
        .as_bool()
        || !unsafe { element.CurrentIsEnabled() }
            .map_err(failed)?
            .as_bool()
    {
        return Err(Error::ElementNotPressable);
    }
    let mut result = bounds;
    if let Some(region) = region {
        result = clipped_rect(result, region)?;
    }
    let walker = unsafe { uia.RawViewWalker() }.map_err(failed)?;
    let mut current = element.clone();
    for _ in 0..128 {
        check(until)?;
        let rectangle = unsafe { current.CurrentBoundingRectangle() }.map_err(failed)?;
        if rectangle.left >= rectangle.right || rectangle.top >= rectangle.bottom {
            return Err(Error::UnsupportedCapability);
        }
        result = clipped_rect(result, rectangle)?;
        if unsafe { uia.CompareElements(&current, root) }
            .map_err(failed)?
            .as_bool()
        {
            return Ok(result);
        }
        current =
            optional(unsafe { walker.GetParentElement(&current) })?.ok_or(Error::TargetChanged)?;
    }
    Err(Error::TargetChanged)
}
fn capture_bounds(window: HWND) -> Result<RECT, Error> {
    if !visible(window) {
        return Err(failed("Capture requires a visible, unminimized window"));
    }
    let bounds = rect(window)?;
    let w = bounds.right - bounds.left;
    let h = bounds.bottom - bounds.top;
    if w <= 0 || h <= 0 || w > 8192 || h > 8192 || w as u64 * h as u64 > 16_777_216 {
        return Err(failed("Capture dimensions exceed pixel budget"));
    }
    screen_intersection(bounds)?;
    Ok(bounds)
}
fn rect_geometry(rect: RECT) -> [i32; 4] {
    [
        rect.left,
        rect.top,
        rect.right - rect.left,
        rect.bottom - rect.top,
    ]
}

fn capture_source(bounds: RECT, crop: &Value) -> Result<RECT, Error> {
    if crop.is_null() {
        return Ok(bounds);
    }
    let [x, y, width, height]: [f64; 4] =
        serde_json::from_value(crop["region"].clone()).map_err(|_| Error::InvalidPoint)?;
    if !(x >= 0.0
        && y >= 0.0
        && width > 0.0
        && height > 0.0
        && x + width <= 1.0
        && y + height <= 1.0)
    {
        return Err(Error::InvalidPoint);
    }
    let previous: Option<[i32; 4]> =
        serde_json::from_value(crop["previous_bounds"].clone()).map_err(|_| Error::InvalidPoint)?;
    let geometry = rect_geometry(bounds);
    if previous.is_some_and(|last| last != geometry) {
        return Ok(bounds);
    }
    let left = (x * f64::from(geometry[2])).floor() as i32;
    let top = (y * f64::from(geometry[3])).floor() as i32;
    let right = ((x + width) * f64::from(geometry[2])).ceil() as i32;
    let bottom = ((y + height) * f64::from(geometry[3])).ceil() as i32;
    Ok(RECT {
        left: bounds.left + left,
        top: bounds.top + top,
        right: bounds.left + right.max(left + 1),
        bottom: bounds.top + bottom.max(top + 1),
    })
}

fn virtual_screen() -> RECT {
    unsafe {
        let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        RECT {
            left,
            top,
            right: left + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            bottom: top + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}
fn screen_intersection(bounds: RECT) -> Result<RECT, Error> {
    clipped_rect(bounds, virtual_screen()).map_err(|_| Error::NativeFailure {
        code: "windows_window_offscreen".into(),
        message: "The window is outside the virtual screen".into(),
    })
}
fn unobstructed(window: HWND) -> Result<RECT, Error> {
    super::cursor::begin_proof_cycle();
    let bounds = capture_bounds(window)?;
    let visible_bounds = screen_intersection(bounds)?;
    for other in all_windows()? {
        if other == window {
            return Ok(bounds);
        }
        if visible(other)
            && intersects(visible_bounds, rect(other)?)
            && !super::cursor::proven_overlay(other)
        {
            return Err(Error::NativeFailure {
                code: "windows_capture_occluded".into(),
                message: "Window is occluded; screen pixels cannot prove window content. DTW may prepare this exact window's foreground through ordinary input coordination before a fresh capture; persistent topmost or secure overlays must be cleared by their owner.".into(),
            });
        }
    }
    Err(Error::TargetChanged)
}
fn render_size(window: HWND) -> Result<(i32, i32), Error> {
    struct DpiScope(DPI_AWARENESS_CONTEXT);
    impl Drop for DpiScope {
        fn drop(&mut self) {
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
    unsafe {
        // GetWindowRect is virtualized to the calling thread's DPI context.
        // Read in the receiver's context to obtain its backing dimensions.
        // Converting the exclusive bottom/right corner as a point can fail for
        // native confirmation windows because that point is outside the HWND.
        // This scope changes only our worker thread and restores it on errors.
        let previous = SetThreadDpiAwarenessContext(GetWindowDpiAwarenessContext(window));
        if previous.0.is_null() {
            return Err(failed("render_size/Cannot enter receiver DPI context"));
        }
        let _scope = DpiScope(previous);
        let mut raw = RECT::default();
        GetWindowRect(window, &mut raw)
            .map_err(|error| failed(format!("render_size/GetWindowRect: {error}")))?;
        let width = raw.right.checked_sub(raw.left).ok_or(Error::InvalidPoint)?;
        let height = raw.bottom.checked_sub(raw.top).ok_or(Error::InvalidPoint)?;
        if width <= 0
            || height <= 0
            || width > 8192
            || height > 8192
            || width as u64 * height as u64 > 16_777_216
        {
            return Err(Error::InvalidPoint);
        }
        Ok((width, height))
    }
}
fn capture_occluded() -> Error {
    Error::NativeFailure {
        code: "windows_capture_occluded".into(),
        message: "The target must be in the foreground and have visible screen pixels.".into(),
    }
}

fn capture_foreground(window: HWND, pid: u32) -> Result<HWND, Error> {
    let foreground = unsafe { GetForegroundWindow() };
    if !foreground.0.is_null() && keyboard_window(window, pid)? == foreground {
        Ok(foreground)
    } else {
        Err(capture_occluded())
    }
}

fn foreign_covering_rects(
    window: HWND,
    pid: u32,
    area: RECT,
    until: Instant,
) -> Result<Vec<[i32; 4]>, Error> {
    super::cursor::begin_proof_cycle();
    let mut covering = Vec::new();
    for other in all_windows()? {
        check(until)?;
        if other == window {
            covering.sort_unstable();
            return Ok(covering);
        }
        let mut other_pid = 0;
        unsafe { GetWindowThreadProcessId(other, Some(&mut other_pid)) };
        // A failed DWM cloak query does not prove a visible foreign HWND was
        // absent from the composed frame. Mask its rectangle conservatively.
        if other_pid != pid && shown(other) && cloaked(other) != Some(true) {
            if let Ok(clip) = clipped_rect(area, rect(other)?) {
                if !super::cursor::proven_overlay(other) {
                    covering.push([clip.left, clip.top, clip.right, clip.bottom]);
                }
            }
        }
    }
    Err(Error::TargetChanged)
}

fn capture_desktop(bounds: RECT, visible: RECT, displays: &[[i32; 4]]) -> Result<Vec<u8>, Error> {
    let (width, height) = (visible.right - visible.left, visible.bottom - visible.top);
    unsafe {
        let screen = GetDC(HWND::default());
        if screen.0.is_null() {
            return Err(failed("Capture/GetDC failed"));
        }
        let memory = CreateCompatibleDC(screen);
        if memory.0.is_null() {
            ReleaseDC(HWND::default(), screen);
            return Err(failed("Capture/CreateCompatibleDC failed"));
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let result = (|| {
            let bitmap = CreateDIBSection(
                memory,
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                HANDLE::default(),
                0,
            )
            .map_err(failed)?;
            let old = SelectObject(memory, bitmap);
            if bits.is_null() || old.0.is_null() || old.0 as isize == -1 {
                if !old.0.is_null() && old.0 as isize != -1 {
                    SelectObject(memory, old);
                }
                let _ = DeleteObject(bitmap);
                return Err(failed("Capture cannot select a desktop bitmap"));
            }
            let captured = BitBlt(
                memory,
                0,
                0,
                width,
                height,
                screen,
                visible.left,
                visible.top,
                ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0),
            )
            .and_then(|()| GdiFlush().ok())
            .map_err(|error| failed(format!("Capture/BitBlt: {error}")));
            let result = captured.map(|()| {
                let source = std::slice::from_raw_parts(
                    bits.cast::<u8>(),
                    width as usize * height as usize * 4,
                );
                visible_display_pixels(source, bounds, visible, displays)
            });
            SelectObject(memory, old);
            let _ = DeleteObject(bitmap);
            result
        })();
        let _ = DeleteDC(memory);
        ReleaseDC(HWND::default(), screen);
        result
    }
}

fn visible_display_pixels(
    source: &[u8],
    bounds: RECT,
    visible: RECT,
    displays: &[[i32; 4]],
) -> Vec<u8> {
    let input_stride = (visible.right - visible.left) as usize * 4;
    let output_stride = (bounds.right - bounds.left) as usize * 4;
    let mut rgba = vec![0; output_stride * (bounds.bottom - bounds.top) as usize];
    // SM_*VIRTUALSCREEN describes a bounding box. A staggered monitor layout
    // can leave holes inside that rectangle that have no visible pixels.
    for &[left, top, right, bottom] in displays {
        let Ok(area) = clipped_rect(
            visible,
            RECT {
                left,
                top,
                right,
                bottom,
            },
        ) else {
            continue;
        };
        let bytes = (area.right - area.left) as usize * 4;
        for y in area.top..area.bottom {
            let src =
                (y - visible.top) as usize * input_stride + (area.left - visible.left) as usize * 4;
            let dest =
                (y - bounds.top) as usize * output_stride + (area.left - bounds.left) as usize * 4;
            for (pixel, bgra) in rgba[dest..dest + bytes]
                .chunks_exact_mut(4)
                .zip(source[src..src + bytes].chunks_exact(4))
            {
                pixel.copy_from_slice(&[bgra[2], bgra[1], bgra[0], 255]);
            }
        }
    }
    rgba
}

fn clear_capture_rect(rgba: &mut [u8], bounds: RECT, clip: RECT) {
    let row_bytes = (bounds.right - bounds.left) as usize * 4;
    let start = (clip.left - bounds.left) as usize * 4;
    let end = (clip.right - bounds.left) as usize * 4;
    for y in (clip.top - bounds.top) as usize..(clip.bottom - bounds.top) as usize {
        rgba[y * row_bytes + start..y * row_bytes + end].fill(0);
    }
}

fn foreground_hit(window: HWND, pid: u32, point: POINT, until: Instant) -> Result<HWND, Error> {
    if unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONULL) }
        .0
        .is_null()
    {
        return Err(Error::InvalidPoint);
    }
    let hit = unsafe { WindowFromPoint(point) };
    let mut hit_pid = 0;
    unsafe { GetWindowThreadProcessId(hit, Some(&mut hit_pid)) };
    let root = unsafe { GetAncestor(hit, GA_ROOT) };
    if hit_pid != pid || root.0.is_null() {
        return Err(failed("Point is occluded or belongs to a foreign process"));
    }
    if owned_window_chain(root, window, pid, until)?
        || owned_window_chain(keyboard_window(root, pid)?, window, pid, until)?
    {
        Ok(root)
    } else {
        Err(failed("Point belongs to a different window"))
    }
}
fn verify_point(window: HWND, pid: u32, point: POINT) -> Result<(), Error> {
    unsafe {
        if MonitorFromPoint(point, MONITOR_DEFAULTTONULL).0.is_null() {
            return Err(Error::InvalidPoint);
        }
        let hit = WindowFromPoint(point);
        let mut hit_pid = 0;
        GetWindowThreadProcessId(hit, Some(&mut hit_pid));
        if GetAncestor(hit, GA_ROOT) != window || hit_pid != pid {
            Err(failed("Point is occluded or belongs to a foreign process"))
        } else {
            Ok(())
        }
    }
}
fn semantic_click_point(
    uia: &IUIAutomation,
    element: &IUIAutomationElement,
    window: HWND,
    pid: u32,
) -> Option<POINT> {
    let mut point = POINT::default();
    unsafe {
        if !element
            .GetClickablePoint(&mut point)
            .is_ok_and(|v| v.as_bool())
        {
            if element.CurrentIsOffscreen().ok()?.as_bool() {
                return None;
            }
            let bounds =
                clipped_rect(element.CurrentBoundingRectangle().ok()?, rect(window).ok()?).ok()?;
            point = POINT {
                x: bounds.left + (bounds.right - bounds.left) / 2,
                y: bounds.top + (bounds.bottom - bounds.top) / 2,
            };
            let hit = uia.ElementFromPoint(point).ok()?;
            if !uia.CompareElements(element, &hit).ok()?.as_bool() {
                return None;
            }
        }
    }
    verify_point(window, pid, point).ok()?;
    Some(point)
}
fn absolute_move(point: POINT) -> Result<INPUT, Error> {
    super::pointer::absolute_move(point, super::pointer::desktop_bounds())
}

#[cfg(test)]
mod pending_quit_tests {
    use super::*;

    #[test]
    fn pinned_handle_checks_image_and_birth_from_its_own_process() {
        let app = process_stamp(std::process::id()).unwrap();
        let pending = PendingQuit::open(&app).unwrap();
        assert!(!pending.process.exited().unwrap());
        assert_eq!(pending.process.stamp(app.pid).unwrap(), app);
        let mut wrong = app.clone();
        wrong.generation ^= 1;
        assert!(matches!(
            PendingQuit::open(&wrong),
            Err(Error::TargetChanged)
        ));
        wrong = app;
        wrong.identity.0.push_str(".wrong");
        assert!(matches!(
            PendingQuit::open(&wrong),
            Err(Error::TargetChanged)
        ));
    }

    #[test]
    fn signaled_exact_quit_instance_has_empty_inventory_without_reopening_pid() {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        let exe = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32")
            .join("cmd.exe");
        let mut child = Command::new(exe)
            .args(["/d", "/c", "set /p dtw= & exit /b 0"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x08000000) // CREATE_NO_WINDOW: no desktop interaction.
            .spawn()
            .unwrap();
        // Saturate the resource budget with independently owned, verified
        // handles without creating 512 OS processes in a unit test.
        let pending = process_stamp(child.id()).and_then(|app| {
            (0..MAX_PENDING_QUITS)
                .map(|_| PendingQuit::open(&app))
                .collect::<Result<Vec<_>, _>>()
        });
        drop(child.stdin.take());
        child.wait().unwrap();
        let pending = pending.unwrap();
        assert!(pending.iter().all(|p| p.process.exited().unwrap()));
        let app = pending[0].app.clone();
        // Only COM lifetime is needed for this Store; no UIA or DPI/GUI calls.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
        }
        let mut store = Store {
            _foreground_monitor: None,
            last_caption: None,
            uia: None,
            windows: HashMap::new(),
            queries: HashMap::new(),
            pixels: HashMap::new(),
            pending_quits: pending,
        };
        assert_eq!(store.instance_exited(&app), Ok(true));
        let deadline = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
            + 1000;
        let reply = store.dispatch(
            &json!({"operation":"windows", "app":app_json(&app), "deadline_unix_ms":deadline}),
        );
        assert_eq!(reply["windows"], json!([]), "{reply}");
        assert!(reply.get("error").is_none());
        let mut other = app.clone();
        other.generation ^= 1;
        assert!(store.pending_quit(&other).is_none());
        other = app;
        other.identity.0.push_str(".wrong");
        assert!(store.pending_quit(&other).is_none());
        // Reusing the current proof never triggers GC, even at the limit.
        assert!(!store
            .retain_quit(&store.pending_quits[0].app.clone())
            .unwrap());
        assert_eq!(store.pending_quits.len(), MAX_PENDING_QUITS);
        let current = process_stamp(std::process::id()).unwrap();
        assert!(store.retain_quit(&current).unwrap());
        assert_eq!(store.pending_quits.len(), 1);
        assert_eq!(store.pending_quits[0].app, current);
    }

    #[test]
    fn full_budget_never_evicts_live_proofs_or_duplicates_a_cancelled_quit() {
        let app = process_stamp(std::process::id()).unwrap();
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
        }
        let mut store = Store {
            _foreground_monitor: None,
            last_caption: None,
            uia: None,
            windows: HashMap::new(),
            queries: HashMap::new(),
            pixels: HashMap::new(),
            pending_quits: (0..MAX_PENDING_QUITS)
                .map(|_| PendingQuit::open(&app).unwrap())
                .collect(),
        };
        for _ in 0..3 {
            assert!(!store.retain_quit(&app).unwrap());
            assert_eq!(store.pending_quits.len(), MAX_PENDING_QUITS);
        }
        let mut different = app.clone();
        different.generation ^= 1;
        assert!(
            matches!(store.retain_quit(&different), Err(Error::BackendFailed(message))
            if message == "Pending quit identity budget exhausted")
        );
        assert_eq!(store.pending_quits.len(), MAX_PENDING_QUITS);
        assert!(store
            .pending_quits
            .iter()
            .all(|p| !p.process.exited().unwrap()));
        // A real handle without SYNCHRONIZE produces WAIT_FAILED, not proof
        // of exit. Preserve every record and propagate the diagnostic.
        store.pending_quits[0].process = ProcessHandle::open(app.pid, false).unwrap();
        assert!(
            matches!(store.retain_quit(&different), Err(Error::BackendFailed(message))
            if message.starts_with("process_stamp/WaitForSingleObject:"))
        );
        assert_eq!(store.pending_quits.len(), MAX_PENDING_QUITS);
    }

    #[test]
    fn process_api_errors_include_a_bounded_phase() {
        assert!(
            matches!(process_stamp(0), Err(Error::BackendFailed(message))
            if message.starts_with("process_stamp/OpenProcess:"))
        );
    }
}

#[cfg(test)]
mod semantic_tests {
    use super::*;
    #[test]
    fn only_exact_standard_decoration_classes_are_excluded_from_active_semantics() {
        for class in [
            "tooltips_class32",
            "TOOLTIPS_CLASS32",
            "SysShadow",
            "sysshadow",
        ] {
            assert!(decorative_window_class(class), "{class}");
        }
        for class in [
            "",
            "#32768",
            "ComboLBox",
            "Chrome_WidgetWin_1",
            "tooltips_class32_custom",
            "MySysShadow",
            "ToolWindow",
            "SysShadow ",
        ] {
            assert!(!decorative_window_class(class), "{class}");
        }
    }
    #[test]
    fn uia_root_availability_and_access_denial_survive_the_worker_codec() {
        use crate::backends::error_wire::reply_error;
        for (hresult, code) in [
            (
                HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32),
                "semantic_window_unavailable",
            ),
            (E_ACCESSDENIED, "permission_required"),
        ] {
            let native = uia_read_failure(windows::core::Error::from_hresult(hresult));
            let bytes = serde_json::to_vec(&windows_error_reply(native, false)).unwrap();
            let packet = serde_json::from_slice(&bytes).unwrap();
            assert!(
                matches!(reply_error(&packet), Some(Error::NativeFailure { code: actual, .. }) if actual == code)
            );
        }
    }
    #[test]
    fn failed_queue_cleanup_skips_all_delivery_uia_reads_and_preserves_original_error() {
        let original = Error::BackendFailed("original dispatch uncertainty".into());
        assert_eq!(
            finish_delivery_read(Err(original.clone()), true, || panic!(
                "UIA forbidden after uncertain detach"
            )),
            Err(original)
        );
        assert!(
            matches!(finish_delivery_read(Ok(()),true,||panic!("UIA forbidden after uncertain detach")),Err(Error::NativeFailure{code,..}) if code=="input_cleanup_unconfirmed")
        );
        let settled = std::cell::Cell::new(false);
        finish_delivery_read(Ok(()), false, || {
            settled.set(true);
            Ok(())
        })
        .unwrap();
        assert!(settled.get());
    }
    #[test]
    fn explicit_windows_diagnostics_preserve_message_and_dispatch_without_debug_wrapping() {
        let error = || Error::NativeFailure {
            code: "desktop_enumeration_unproven".into(),
            message: "Native worker context: {\"thread_desktop\":\"fixture\"}".into(),
        };
        let read = windows_error_reply(error(), false);
        assert_eq!(read["error"], "desktop_enumeration_unproven");
        assert_eq!(
            read["message"],
            "Native worker context: {\"thread_desktop\":\"fixture\"}"
        );
        assert!(read.get("dispatch").is_none());
        assert_eq!(
            windows_error_reply(error(), true)["dispatch"],
            "not_dispatched"
        );
    }
    #[test]
    fn native_runtime_id_arrays_reject_empty_wrong_type_shape_and_preserve_signed_ids() {
        use windows::Win32::System::Variant::VT_R8;
        unsafe {
            assert!(runtime_id_array(std::ptr::null()).is_err());
            for (kind, lo, count) in [(VT_I4, 0, 0), (VT_R8, 0, 2), (VT_I4, 1, 2)] {
                let array = SafeArrayCreateVector(kind, lo, count);
                assert!(!array.is_null());
                assert!(runtime_id_array(array).is_err());
                SafeArrayDestroy(array).unwrap();
            }
            let array = SafeArrayCreateVector(VT_I4, 0, 3);
            assert!(!array.is_null());
            let expected = [42i32, -17, i32::MAX];
            for (index, value) in expected.iter().enumerate() {
                SafeArrayPutElement(array, &(index as i32), (value as *const i32).cast()).unwrap();
            }
            assert_eq!(runtime_id_array(array).unwrap(), expected);
            SafeArrayDestroy(array).unwrap();
        }
    }
    use windows::Win32::Foundation::{E_ACCESSDENIED, E_POINTER, S_OK};

    #[test]
    fn maximized_frame_excludes_invisible_resize_borders() {
        let raw = RECT {
            left: -8,
            top: -8,
            right: 2568,
            bottom: 1388,
        };
        let visible = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1380,
        };
        assert!(equal_rect(maximized_frame(raw, Some(visible)), visible));
    }

    #[test]
    fn invalid_or_unavailable_dwm_frame_preserves_native_bounds() {
        let raw = RECT {
            left: -8,
            top: -8,
            right: 2568,
            bottom: 1388,
        };
        for frame in [
            None,
            Some(RECT::default()),
            Some(RECT { left: -9, ..raw }),
            Some(RECT { right: 2569, ..raw }),
            Some(RECT {
                left: 5,
                right: 4,
                ..raw
            }),
        ] {
            assert!(equal_rect(maximized_frame(raw, frame), raw));
        }
    }

    #[test]
    fn visible_frame_does_not_clip_real_offscreen_content() {
        let raw = RECT {
            left: -108,
            top: -8,
            right: 908,
            bottom: 708,
        };
        let visible = RECT {
            left: -100,
            top: 0,
            right: 900,
            bottom: 700,
        };
        let actual = maximized_frame(raw, Some(visible));
        assert!(equal_rect(actual, visible));
        assert!(actual.left < 0);
    }

    #[test]
    fn foreign_cover_mask_only_clears_intersecting_pixels() {
        let bounds = RECT {
            left: -1,
            top: -1,
            right: 2,
            bottom: 2,
        };
        let visible = RECT {
            left: 0,
            top: 0,
            right: 2,
            bottom: 2,
        };
        let mut rgba = vec![127; 3 * 3 * 4];
        clear_capture_rect(&mut rgba, bounds, visible);
        for (index, pixel) in rgba.chunks_exact(4).enumerate() {
            assert_eq!(
                pixel,
                if index / 3 > 0 && index % 3 > 0 {
                    &[0; 4]
                } else {
                    &[127; 4]
                }
            );
        }
    }

    #[test]
    fn foreground_capture_keeps_display_gaps_transparent() {
        let bounds = RECT {
            left: -2,
            top: -1,
            right: 2,
            bottom: 2,
        };
        let visible = RECT {
            left: -2,
            top: 0,
            right: 2,
            bottom: 2,
        };
        let displays = [[-2, 0, 0, 2], [0, 1, 2, 2]];
        let source: Vec<u8> = (0..8).flat_map(|i| [i, 42, 1, 0]).collect();
        let rgba = visible_display_pixels(&source, bounds, visible, &displays);
        let pixels: Vec<_> = rgba.chunks_exact(4).collect();
        assert_eq!(&pixels[..4], &[[0; 4]; 4]);
        assert_eq!(
            &pixels[4..8],
            &[[1, 42, 0, 255], [1, 42, 1, 255], [0; 4], [0; 4]]
        );
        assert_eq!(pixels[11], &[1, 42, 7, 255]);
    }

    #[test]
    fn sampled_point_on_the_negative_display_uses_the_original_geometry_proof() {
        let bounds = [-1920, 100, 4096, 1000];
        let frame = ForegroundFrame {
            bounds,
            dpi: 96,
            render_size: [4096, 1000],
            source: [-1920, 100, 4096, 32],
            size: [256, 2],
        };
        let pixels = Pixels {
            target: WindowTarget {
                app: AppInstance {
                    identity: AppIdentity("test".into()),
                    pid: 1,
                    generation: 1,
                },
                native_id: 1,
                generation: 1,
            },
            bounds: RECT {
                left: -1920,
                top: 100,
                right: 2176,
                bottom: 1100,
            },
            dpi: 96,
            render_size: (4096, 1000),
            image: frame.transform(),
            expires: Instant::now(),
        };
        let point = pixels.point(&json!({"x":100,"y":0})).unwrap();
        assert_eq!([point.x, point.y], [-312, 108]);
        assert!(pixels.point(&json!({"x":200,"y":0})).unwrap().x > 0);
        assert!(frame.matches_geometry(bounds, 96, [4096, 1000]));
        assert!(!frame.matches_geometry(bounds, 144, [4096, 1000]));
        assert!(!frame.matches_geometry(bounds, 96, [2731, 667]));
        assert!(!frame.matches_geometry([-1921, 100, 4096, 1000], 96, [4096, 1000]));
    }

    #[test]
    fn successful_null_tree_edge_is_not_a_native_read_gap() {
        // This is the exact Result produced by Type::from_abi for S_OK + NULL
        // in the locked windows-core 0.58 binding.
        assert_eq!(windows::core::Error::empty().code(), S_OK);
        assert!(optional(Err(windows::core::Error::empty()))
            .unwrap()
            .is_none());
        for code in [
            E_POINTER,
            E_ACCESSDENIED,
            HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32),
        ] {
            // The traversal records an Err as native_read_gap; real HRESULT
            // failures must not be converted into a normal terminal edge.
            assert!(optional(Err(windows::core::Error::from_hresult(code))).is_err());
        }
    }

    #[test]
    fn retained_region_rejects_window_move_resize_and_dpi_change() {
        let bounds = RECT {
            left: 10,
            top: 20,
            right: 210,
            bottom: 220,
        };
        let region = RECT {
            left: 20,
            top: 30,
            right: 100,
            bottom: 110,
        };
        let element = RECT {
            left: 30,
            top: 40,
            right: 90,
            bottom: 100,
        };
        assert!(validate_region_geometry(
            Some((bounds, 96)),
            Some(region),
            || Ok(element),
            || Ok((bounds, 96))
        )
        .is_ok());
        for current in [
            (
                RECT {
                    left: 11,
                    right: 211,
                    ..bounds
                },
                96,
            ),
            (
                RECT {
                    bottom: 221,
                    ..bounds
                },
                96,
            ),
            (bounds, 144),
        ] {
            assert!(matches!(
                validate_region_geometry(
                    Some((bounds, 96)),
                    Some(region),
                    || Ok(element),
                    || Ok(current)
                ),
                Err(Error::TargetChanged)
            ));
        }
    }

    #[test]
    fn retained_region_rejects_departed_or_unreadable_control() {
        let region = RECT {
            left: 0,
            top: 0,
            right: 100,
            bottom: 100,
        };
        for moved in [
            RECT {
                left: 100,
                top: 10,
                right: 120,
                bottom: 30,
            },
            RECT {
                left: 20,
                top: 20,
                right: 20,
                bottom: 30,
            },
        ] {
            assert!(matches!(
                validate_region_geometry(
                    None,
                    Some(region),
                    || Ok(moved),
                    || panic!("no capture constraint")
                ),
                Err(Error::StaleObservation)
            ));
        }
        assert!(matches!(
            validate_region_geometry(
                None,
                Some(region),
                || Err(Error::Closed),
                || panic!("no capture constraint")
            ),
            Err(Error::Closed)
        ));
        assert!(validate_region_geometry(
            None,
            None,
            || panic!("unscoped semantic refs do not require rectangles"),
            || panic!("unscoped semantic refs do not require capture geometry")
        )
        .is_ok());
    }

    #[test]
    fn capture_geometry_is_checked_after_blocking_element_geometry() {
        let bounds = RECT {
            left: 0,
            top: 0,
            right: 100,
            bottom: 100,
        };
        let dpi = std::cell::Cell::new(96);
        let result = validate_region_geometry(
            Some((bounds, 96)),
            Some(bounds),
            || {
                dpi.set(144); // Window moved to another DPI while UIA yielded.
                Ok(bounds)
            },
            || Ok((bounds, dpi.get())),
        );
        assert!(matches!(result, Err(Error::TargetChanged)));
    }

    #[test]
    fn region_geometry_is_read_only_for_role_and_full_text_matches() {
        let row = json!({"role":"text_field", "name":"Field", "value":format!("{} needle", "x".repeat(600))});
        let region = Some(RECT {
            left: 0,
            top: 0,
            right: 100,
            bottom: 100,
        });
        for (role, text) in [(Some("button"), None), (None, Some("absent"))] {
            assert_eq!(
                discovery_matches::<()>(&row, role, text, region, || {
                    panic!("a nonmatching candidate must not read geometry")
                }),
                Ok(false)
            );
        }
        assert_eq!(
            discovery_matches(&row, Some("text_field"), Some("needle"), region, || {
                Err("native_read_gap")
            }),
            Err("native_read_gap")
        );
        assert_eq!(
            discovery_matches::<()>(&row, None, Some("needle"), region, || {
                Ok(RECT {
                    left: 10,
                    top: 10,
                    right: 20,
                    bottom: 20,
                })
            }),
            Ok(true)
        );
        assert_eq!(
            discovery_matches::<()>(&row, None, Some("needle"), None, || {
                panic!("an unscoped match must not read geometry")
            }),
            Ok(true)
        );
    }

    #[test]
    fn region_intersection_requires_positive_area_in_both_rectangles() {
        let region = RECT {
            left: 10,
            top: 10,
            right: 30,
            bottom: 30,
        };
        let inside = RECT {
            left: 15,
            top: 15,
            right: 25,
            bottom: 25,
        };
        assert!(intersects(region, inside));
        assert!(intersects(inside, region));
        for absent in [
            RECT {
                right: 15,
                ..inside
            },
            RECT {
                bottom: 15,
                ..inside
            },
            RECT {
                right: 14,
                ..inside
            },
            RECT {
                bottom: 14,
                ..inside
            },
            RECT {
                left: 30,
                right: 40,
                ..inside
            },
            RECT {
                top: 30,
                bottom: 40,
                ..inside
            },
        ] {
            assert!(!intersects(region, absent));
            assert!(!intersects(absent, region));
        }
    }

    #[test]
    fn common_checkbox_role_is_canonical_without_guessing_edit_layout() {
        assert_eq!(role(UIA_CheckBoxControlTypeId), "checkbox");
        assert_eq!(role(UIA_EditControlTypeId), "text_field");
        assert_eq!(role(UIA_CONTROLTYPE_ID(-1)), "unknown");
    }

    #[test]
    fn toggle_values_preserve_all_three_native_states_and_unknowns() {
        for (state, value) in [
            (ToggleState_Off, "0"),
            (ToggleState_On, "1"),
            (ToggleState_Indeterminate, "2"),
        ] {
            assert_eq!(toggle_value(Ok(state)).unwrap().as_deref(), Some(value));
        }
        assert_eq!(toggle_value(Ok(ToggleState(99))).unwrap(), None);
        assert_eq!(toggle_value(Ok(ToggleState(-1))).unwrap(), None);
        let failure = windows::core::Error::from_hresult(E_ACCESSDENIED);
        assert_eq!(
            toggle_value(Err(failure)).unwrap_err().code(),
            E_ACCESSDENIED
        );
    }

    #[test]
    fn missing_native_pattern_is_distinct_from_a_failed_native_read() {
        assert!(pattern_present(S_OK, false).unwrap());
        assert!(!pattern_present(S_OK, true).unwrap());
        assert!(!pattern_present(E_NOINTERFACE, true).unwrap());
        assert!(!pattern_present(HRESULT(UIA_E_NOTSUPPORTED as i32), true).unwrap());
        for code in [
            E_POINTER,
            E_ACCESSDENIED,
            HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32),
        ] {
            assert_eq!(pattern_present(code, true).unwrap_err().code(), code);
            assert_eq!(pattern_present(code, false).unwrap_err().code(), code);
        }
    }
}
