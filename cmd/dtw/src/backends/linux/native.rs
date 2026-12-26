//! Narrow adaptation of CUA 0.38.0's XRes ownership, XGetImage and XTest path.
//! No shell tools, clipboard writes or Wayland fallback. See unicode.rs for temporary mappings.
use super::{client_pid::*, session, worker};
#[path = "atspi.rs"]
mod atspi;
#[path = "inventory.rs"]
mod inventory;
#[path = "lifecycle.rs"]
mod lifecycle;
#[path = "unicode.rs"]
pub(super) mod unicode;
use crate::backends::input_sequence::{self, Cleanup, HeldInput, HeldInputs, Step};
use x11rb::errors::ReplyError;
type InputEvent = (u8, u8, i16, i16);
use crate::{backends::native_client::*, computer::*};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawFd,
    },
    time::{Duration, Instant},
};
use x11rb::{
    connection::Connection,
    protocol::{
        res::{ClientIdMask, ClientIdSpec, ConnectionExt as _},
        shape::ConnectionExt as _,
        xinput::ConnectionExt as _,
        xproto::*,
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
    CURRENT_TIME,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bounds {
    x: i16,
    y: i16,
    w: u16,
    h: u16,
}

fn overlaps(a: Bounds, b: Bounds) -> bool {
    i32::from(a.x) < i32::from(b.x) + i32::from(b.w)
        && i32::from(a.x) + i32::from(a.w) > i32::from(b.x)
        && i32::from(a.y) < i32::from(b.y) + i32::from(b.h)
        && i32::from(a.y) + i32::from(a.h) > i32::from(b.y)
}

fn blocks_capture(target: Bounds, occluder: Bounds) -> bool {
    occluder.w > 1 && occluder.h > 1 && overlaps(target, occluder)
}

fn shape_bounds(geometry: Bounds, shaped: bool, x: i16, y: i16, w: u16, h: u16) -> Bounds {
    if !shaped {
        return geometry;
    }
    Bounds {
        x: geometry.x.saturating_add(x),
        y: geometry.y.saturating_add(y),
        w,
        h,
    }
}
struct Pixels {
    target: WindowTarget,
    bounds: Bounds,
    expires: Instant,
}
impl Pixels {
    fn root_point(&self, point: &Value) -> Result<(i16, i16), Error> {
        let coordinate = |name: &str, start: i16, extent: u16| {
            let value = point[name].as_f64().ok_or(Error::InvalidPoint)?;
            if !(0.0..f64::from(extent)).contains(&value) {
                return Err(Error::InvalidPoint);
            }
            i16::try_from(i32::from(start) + value.floor() as i32).map_err(|_| Error::InvalidPoint)
        };
        Ok((
            coordinate("x", self.bounds.x, self.bounds.w)?,
            coordinate("y", self.bounds.y, self.bounds.h)?,
        ))
    }
}
pub struct Store {
    session: Option<session::Binding>,
    conn: RustConnection,
    root: u32,
    atoms: HashMap<String, u32>,
    windows: HashMap<u64, WindowTarget>,
    atspi_inventory: HashMap<u32, atspi::Inventory>,
    pixels: HashMap<String, Pixels>,
    semantics: HashMap<String, atspi::Query>,
}
struct Lease(Option<File>);
impl Lease {
    fn acquire(until: Instant) -> Result<Self, Error> {
        let uid = unsafe { libc::geteuid() };
        let path = input_sequence::linux_input_lock_path(uid);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
            .map_err(failed)?;
        let meta = file.metadata().map_err(failed)?;
        if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
            return Err(failed("Input lock owner or mode is invalid"));
        }
        loop {
            check(until)?;
            if worker::closing() {
                return Err(Error::Closed);
            }
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                if worker::closing() || worker::cleanup_failed() {
                    return Err(Error::Closed);
                }
                return Ok(Self(Some(file)));
            }
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EWOULDBLOCK) {
                return Err(failed(error));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(file) = self.0.take() {
            if worker::cleanup_failed() {
                std::mem::forget(file);
                return;
            }
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) } != 0 {
                worker::fail_cleanup();
                std::mem::forget(file);
            }
        }
    }
}
fn diagnostic(code: &str, message: &str) -> Error {
    Error::NativeFailure {
        code: code.into(),
        message: message.into(),
    }
}

fn exited() -> Error {
    diagnostic(
        "app_exited",
        "Target process exited. Check effects independently before any further action.",
    )
}

fn verify_process(expected: &AppInstance) -> Result<(), Error> {
    if process_stamp(expected.pid)? != *expected {
        return Err(Error::TargetChanged);
    }
    Ok(())
}

fn process_stamp(pid: u32) -> Result<AppInstance, Error> {
    let read = || {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    exited()
                } else {
                    failed(e)
                }
            })
            .and_then(|text| {
                let (_, tail) = text
                    .rsplit_once(") ")
                    .ok_or_else(|| failed("Malformed process stat"))?;
                if matches!(tail.split_whitespace().next(), Some("Z" | "X")) {
                    return Err(exited());
                }
                tail.split_whitespace()
                    .nth(19)
                    .and_then(|value| value.parse::<u64>().ok())
                    .ok_or_else(|| failed("Unreadable process start time"))
            })
    };
    let generation = read()?;
    let path = std::fs::read_link(format!("/proc/{pid}/exe"));
    if read()? != generation {
        return Err(Error::TargetChanged);
    }
    let path = path.map_err(failed)?;
    Ok(AppInstance {
        identity: AppIdentity(path.to_string_lossy().into_owned()),
        pid,
        generation,
    })
}
impl Store {
    pub fn new(stamp: &str) -> Result<Self, Error> {
        let session = session::Binding::from_env(stamp)?;
        let (conn, screen) = session::connect(session.as_ref())?;
        let root = conn.setup().roots[screen].root;
        let version = conn
            .res_query_version(1, 2)
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        if !xres_supports_client_ids(version.server_major, version.server_minor) {
            return Err(failed("XRes 1.2 is required for local process identity"));
        }
        let xi = conn
            .xinput_xi_query_version(2, 0)
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        if xi.major_version < 2 {
            return Err(failed(
                "XInput 2 is required to prove the complete pointer-button state",
            ));
        }
        let own = conn.setup().resource_id_base;
        let ids = conn
            .res_query_client_ids(&[ClientIdSpec {
                client: own,
                mask: ClientIdMask::LOCAL_CLIENT_PID,
            }])
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        let values: Vec<_> = ids
            .ids
            .iter()
            .map(|id| XresClientValue {
                client: id.spec.client,
                mask: id.spec.mask.into(),
                value: &id.value,
            })
            .collect();
        if select_owner_pid(&values, own, std::process::id(), own) != Some(std::process::id()) {
            return Err(failed(
                "XRes cannot prove the DTW connection is local and in this PID namespace",
            ));
        }
        conn.xtest_get_version(2, 2)
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        Ok(Self {
            session,
            conn,
            root,
            atoms: HashMap::new(),
            windows: HashMap::new(),
            atspi_inventory: HashMap::new(),
            pixels: HashMap::new(),
            semantics: HashMap::new(),
        })
    }
    fn check_session(&self) -> Result<(), Error> {
        if let Some(session) = &self.session {
            session.check()?;
        }
        Ok(())
    }
    fn atom(&mut self, name: &str) -> Result<u32, Error> {
        if let Some(value) = self.atoms.get(name) {
            return Ok(*value);
        }
        let value = self
            .conn
            .intern_atom(false, name.as_bytes())
            .map_err(failed)?
            .reply()
            .map_err(failed)?
            .atom;
        self.atoms.insert(name.into(), value);
        Ok(value)
    }
    fn property(&mut self, window: u32, name: &str) -> Result<GetPropertyReply, Error> {
        let atom = self.atom(name)?;
        let reply = self
            .conn
            .get_property(false, window, atom, AtomEnum::ANY, 0, 4096)
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        if reply.bytes_after != 0 {
            return Err(failed("X11 property exceeds bounded inventory"));
        }
        Ok(reply)
    }
    fn owner(&mut self, window: u32) -> Result<u32, Error> {
        let machine = self.property(window, "WM_CLIENT_MACHINE")?;
        let machine = String::from_utf8_lossy(&machine.value);
        let host = std::fs::read_to_string("/proc/sys/kernel/hostname").map_err(failed)?;
        if !client_machine_is_local(Some(&machine), Some(&host)) {
            return Err(failed("Remote X11 client is unsupported"));
        }
        let setup = self.conn.setup();
        let own = setup.resource_id_base;
        let target = client_base(window, setup.resource_id_mask);
        let reply = self
            .conn
            .res_query_client_ids(&[
                ClientIdSpec {
                    client: own,
                    mask: ClientIdMask::LOCAL_CLIENT_PID,
                },
                ClientIdSpec {
                    client: window,
                    mask: ClientIdMask::LOCAL_CLIENT_PID,
                },
            ])
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        let values: Vec<_> = reply
            .ids
            .iter()
            .map(|id| XresClientValue {
                client: id.spec.client,
                mask: id.spec.mask.into(),
                value: &id.value,
            })
            .collect();
        select_owner_pid(&values, own, std::process::id(), target)
            .ok_or_else(|| failed("XRes cannot prove a unique local process owner"))
    }
    fn marker(&mut self, window: u32, create: bool) -> Result<u64, Error> {
        let old = self.property(window, "_DTW_WINDOW_INCARNATION_V1")?;
        if let Some(mut values) = old.value32() {
            let values: Vec<_> = values.by_ref().collect();
            if values.len() == 2 {
                return Ok(values[0] as u64 | ((values[1] as u64) << 32));
            }
        }
        if !create {
            return Err(Error::TargetChanged);
        }
        let value = nonce();
        let atom = self.atom("_DTW_WINDOW_INCARNATION_V1")?;
        self.conn
            .change_property32(
                PropMode::REPLACE,
                window,
                atom,
                AtomEnum::CARDINAL,
                &[value as u32, (value >> 32) as u32],
            )
            .map_err(failed)?
            .check()
            .map_err(failed)?;
        Ok(value)
    }
    fn clients(&mut self) -> Result<Vec<u32>, Error> {
        let reply = self.property(self.root, "_NET_CLIENT_LIST")?;
        let windows = reply
            .value32()
            .ok_or_else(|| failed("An EWMH window manager is required"))?
            .collect::<Vec<_>>();
        if windows.len() > 256 {
            return Err(failed("X11 client list exceeds 256 windows"));
        }
        Ok(windows)
    }
    fn validate(&mut self, target: &WindowTarget) -> Result<u32, Error> {
        let window = u32::try_from(target.native_id).map_err(failed)?;
        verify_process(&target.app)?;
        if self.windows.get(&target.native_id) != Some(target)
            || self.owner(window)? != target.app.pid
            || self.marker(window, false)? != target.generation
            || !self.clients()?.contains(&window)
        {
            return Err(Error::TargetChanged);
        }
        Ok(window)
    }
    fn bounds(&self, window: u32) -> Result<Bounds, Error> {
        let geometry = self
            .conn
            .get_geometry(window)
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        let point = self
            .conn
            .translate_coordinates(window, self.root, 0, 0)
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        if !point.same_screen {
            return Err(Error::UnsupportedCapability);
        }
        Ok(Bounds {
            x: point.dst_x,
            y: point.dst_y,
            w: geometry.width,
            h: geometry.height,
        })
    }
    fn frame(&self, window: u32) -> Result<u32, Error> {
        let mut current = window;
        for _ in 0..32 {
            let tree = self
                .conn
                .query_tree(current)
                .map_err(failed)?
                .reply()
                .map_err(failed)?;
            if tree.parent == self.root {
                return Ok(current);
            }
            if tree.parent == 0 {
                return Err(Error::TargetChanged);
            }
            current = tree.parent;
        }
        Err(Error::TargetChanged)
    }
    fn shaped_bounds(&self, window: u32) -> Result<Bounds, Error> {
        let geometry = self.bounds(window)?;
        let shape = self
            .conn
            .shape_query_extents(window)
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        Ok(shape_bounds(
            geometry,
            shape.bounding_shaped,
            shape.bounding_shape_extents_x,
            shape.bounding_shape_extents_y,
            shape.bounding_shape_extents_width,
            shape.bounding_shape_extents_height,
        ))
    }

    fn fully_transparent(&mut self, window: u32) -> Result<bool, Error> {
        let opacity = self.property(window, "_NET_WM_WINDOW_OPACITY")?;
        Ok(opacity.value32().and_then(|mut values| values.next()) == Some(0))
    }

    fn unobstructed(&mut self, window: u32) -> Result<Bounds, Error> {
        let attrs = self
            .conn
            .get_window_attributes(window)
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        if attrs.map_state != MapState::VIEWABLE {
            return Err(failed("Window is not viewable"));
        }
        let bounds = self.bounds(window)?;
        let root = self
            .conn
            .get_geometry(self.root)
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        if bounds.w == 0
            || bounds.h == 0
            || bounds.w > 8192
            || bounds.h > 8192
            || bounds.w as u64 * bounds.h as u64 > 16_777_216
            || bounds.x < 0
            || bounds.y < 0
            || bounds.x as u32 + bounds.w as u32 > root.width as u32
            || bounds.y as u32 + bounds.h as u32 > root.height as u32
        {
            return Err(failed("Window capture is outside supported pixel bounds"));
        }
        let frame = self.frame(window)?;
        let tree = self
            .conn
            .query_tree(self.root)
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        if tree.children.len() > 4096 {
            return Err(failed("Root stack exceeds scan budget"));
        }
        for other in tree.children.iter().rev() {
            if *other == frame {
                return Ok(bounds);
            }
            let attrs = self
                .conn
                .get_window_attributes(*other)
                .map_err(failed)?
                .reply()
                .map_err(failed)?;
            if attrs.map_state != MapState::VIEWABLE || attrs.class == WindowClass::INPUT_ONLY {
                continue;
            }
            if self.fully_transparent(*other)? {
                continue;
            }
            let b = self.shaped_bounds(*other)?;
            if blocks_capture(bounds, b) {
                return Err(Error::NativeFailure {
                    code: "capture_occluded".into(),
                    message: format!(
                        "Window is occluded; XGetImage pixels are not proven (target=[{},{},{},{}], occluder=[{},{},{},{}])",
                        bounds.x, bounds.y, bounds.w, bounds.h, b.x, b.y, b.w, b.h
                    ),
                });
            }
        }
        Err(Error::TargetChanged)
    }
    pub fn dispatch(&mut self, r: &Value) -> Value {
        self.pixels.retain(|_, p| p.expires > Instant::now());
        self.retire_atspi();
        let op = r["operation"].as_str().unwrap_or("");
        let action = matches!(
            op,
            "click"
                | "focus"
                | "typeText"
                | "keypress"
                | "scroll"
                | "move"
                | "drag"
                | "press"
                | "setValue"
        );
        if op == "release" {
            let token = r["binding"].as_str().unwrap_or("");
            return json!({"released":self.pixels.remove(token).is_some() || self.semantics.remove(token).is_some()});
        }
        let result = (|| {
            let until = deadline(r)?;
            self.check_session()?;
            match op {
                "discover_apps" => self.discover_apps(until),
                "resolve_app" => self.resolve_app(r, until),
                "launch_app" => Ok(self.launch_app(r, until)),
                "catalog" => {
                    let mut apps = HashMap::new();
                    for window in self.clients()? {
                        check(until)?;
                        if let Ok(pid) = self.owner(window) {
                            if let Ok(app) = process_stamp(pid) {
                                let name =
                                    app.identity.0.rsplit('/').next().unwrap_or(&app.identity.0);
                                apps.insert(pid,json!({"app_id":app.identity.0,"app":app_json(&app),"name":name}));
                            }
                        }
                    }
                    Ok(json!({"apps":apps.into_values().collect::<Vec<_>>()}))
                }
                "windows" => {
                    let app = parse_app(&r["app"])?;
                    // A partial or failed refresh cannot leave the previous
                    // semantic list valid for a subsequent observation.
                    self.atspi_inventory.remove(&app.pid);
                    verify_process(&app)?;
                    // Only a proven foreign PID excludes a candidate. An unreadable
                    // owner, including a newly seen window, cannot prove absence.
                    let clients = self.clients()?;
                    self.windows.retain(|id, _| clients.contains(&(*id as u32)));
                    self.atspi_inventory
                        .retain(|_, list| list.present_in(&clients));
                    let owned = inventory::owned_windows(clients, app.pid, |window| {
                        check(until)?;
                        self.owner(window)
                    })?;
                    // QueryTree returns root frames from bottom to top. Client
                    // membership order is not a stacking-order guarantee.
                    let stack = self
                        .conn
                        .query_tree(self.root)
                        .map_err(failed)?
                        .reply()
                        .map_err(failed)?
                        .children;
                    if stack.len() > 4096 {
                        return Err(failed("Root stack exceeds scan budget"));
                    }
                    let mut out = Vec::new();
                    let mut paired = Vec::new();
                    for &window in &owned {
                        check(until)?;
                        let target = WindowTarget {
                            app: app.clone(),
                            native_id: window as u64,
                            generation: self.marker(window, true)?,
                        };
                        let mut title = self.property(window, "_NET_WM_NAME")?;
                        let attrs = self
                            .conn
                            .get_window_attributes(window)
                            .map_err(failed)?
                            .reply()
                            .map_err(failed)?;
                        let visible = attrs.map_state == MapState::VIEWABLE;
                        let scene = if visible {
                            let bounds = self.bounds(window)?;
                            let frame = self.frame(window)?;
                            let index = stack
                                .iter()
                                .position(|id| *id == frame)
                                .ok_or(Error::TargetChanged)?;
                            if cfg!(feature = "next-native") && owned.len() == 2 {
                                // Missing optional AT-SPI evidence must not
                                // hide an X11 window or admit a partial pair.
                                if let Ok(client) =
                                    self.pair_snapshot(&target, &attrs, &title, bounds, frame)
                                {
                                    paired.push(client);
                                }
                            }
                            json!({"bounds":[bounds.x,bounds.y,bounds.w,bounds.h],
                                "rank":stack.len() - 1 - index})
                        } else {
                            Value::Null
                        };
                        if title.value.is_empty() {
                            title = self.property(window, "WM_NAME")?;
                        }
                        self.windows.insert(window as u64, target.clone());
                        out.push(json!({"target":target_json(&target),"title":String::from_utf8_lossy(&title.value).chars().take(1024).collect::<String>(),"visible":visible,"scene":scene}));
                    }
                    if self.windows.len() > 512 {
                        return Err(failed("Retained window identity budget exhausted"));
                    }
                    if cfg!(feature = "next-native") {
                        self.atspi_inventory.retain(|pid, _| {
                            self.windows.values().any(|target| target.app.pid == *pid)
                        });
                        if let Some(list) = atspi::Inventory::listed(&owned, paired) {
                            self.atspi_inventory.insert(app.pid, list);
                        }
                    }
                    Ok(json!({"windows":out}))
                }
                "capture" => self.capture(&parse_target(&r["target"])?, until),
                "observe" => self.observe_atspi(r, until),
                "read_text" => self.read_atspi_text(r, until),
                "press" | "setValue" => Ok(self.action_atspi(r, until)),
                _ if action => Ok(self.action(r, until)),
                _ => Err(Error::UnsupportedCapability),
            }
        })();
        result.unwrap_or_else(|error| error_reply(error, action))
    }
    fn capture(&mut self, target: &WindowTarget, until: Instant) -> Result<Value, Error> {
        let window = self.validate(target)?;
        let bounds = self.unobstructed(window)?;
        check(until)?;
        self.check_session()?;
        let image = self
            .conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                window,
                0,
                0,
                bounds.w,
                bounds.h,
                !0u32,
            )
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        let setup = self.conn.setup();
        let format = setup
            .pixmap_formats
            .iter()
            .find(|f| f.depth == image.depth)
            .ok_or(Error::UnsupportedCapability)?;
        if format.bits_per_pixel != 32 || setup.image_byte_order != ImageOrder::LSB_FIRST {
            return Err(Error::UnsupportedCapability);
        }
        let visual = setup
            .roots
            .iter()
            .flat_map(|s| &s.allowed_depths)
            .flat_map(|d| &d.visuals)
            .find(|v| v.visual_id == image.visual)
            .ok_or(Error::UnsupportedCapability)?;
        if visual.class != VisualClass::TRUE_COLOR
            || visual.red_mask != 0xff0000
            || visual.green_mask != 0xff00
            || visual.blue_mask != 0xff
            || image.data.len() != bounds.w as usize * bounds.h as usize * 4
        {
            return Err(Error::UnsupportedCapability);
        }
        let mut rgb = Vec::with_capacity(bounds.w as usize * bounds.h as usize * 3);
        for p in image.data.chunks_exact(4) {
            rgb.extend_from_slice(&[p[2], p[1], p[0]]);
        }
        let png = encode_png(bounds.w as u32, bounds.h as u32, &rgb)?;
        self.validate(target)?;
        if self.unobstructed(window)? != bounds {
            return Err(Error::TargetChanged);
        }
        self.check_session()?;
        self.pixels.retain(|_, p| p.target != *target);
        if self.pixels.len() >= 32 {
            return Err(failed("Pixel binding limit"));
        }
        let token = uuid::Uuid::new_v4().to_string();
        self.pixels.insert(
            token.clone(),
            Pixels {
                target: target.clone(),
                bounds,
                expires: Instant::now() + Duration::from_secs(15),
            },
        );
        Ok(json!({"target":target_json(target),"binding":token,"elements":[],"image":png}))
    }
    fn focus(
        &mut self,
        target: &WindowTarget,
        window: u32,
        until: Instant,
        dispatched: &mut bool,
    ) -> Result<(), Error> {
        let active = self
            .property(self.root, "_NET_ACTIVE_WINDOW")?
            .value32()
            .and_then(|mut v| v.next());
        if active != Some(window) {
            let atom = self.atom("_NET_ACTIVE_WINDOW")?;
            let event = ClientMessageEvent::new(32, window, atom, [2, CURRENT_TIME, 0, 0, 0]);
            self.validate(target)?;
            self.check_session()?;
            let _mutation = worker::begin(until)?;
            *dispatched = true;
            self.conn
                .send_event(
                    false,
                    self.root,
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                    event,
                )
                .map_err(failed)?
                .check()
                .map_err(failed)?;
        }
        let limit = until.min(Instant::now() + Duration::from_millis(500));
        loop {
            let active = self
                .property(self.root, "_NET_ACTIVE_WINDOW")?
                .value32()
                .and_then(|mut v| v.next());
            if active == Some(window) && self.focus_owned(window)? {
                return Ok(());
            }
            check(limit)?;
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn focus_owned(&self, window: u32) -> Result<bool, Error> {
        let mut focus = self
            .conn
            .get_input_focus()
            .map_err(failed)?
            .reply()
            .map_err(failed)?
            .focus;
        for _ in 0..32 {
            if focus == window {
                return Ok(true);
            }
            if focus <= 1 {
                return Ok(false);
            }
            focus = self
                .conn
                .query_tree(focus)
                .map_err(failed)?
                .reply()
                .map_err(failed)?
                .parent;
        }
        Ok(false)
    }
    fn point(&mut self, window: u32, target: &WindowTarget, x: i16, y: i16) -> Result<(), Error> {
        let mut current = self.root;
        let mut saw = false;
        for _ in 0..64 {
            if current == window {
                saw = true;
            }
            let next = self
                .conn
                .translate_coordinates(self.root, current, x, y)
                .map_err(failed)?
                .reply()
                .map_err(failed)?
                .child;
            if next == 0 {
                return if saw && self.owner(current)? == target.app.pid {
                    Ok(())
                } else {
                    Err(Error::TargetChanged)
                };
            }
            current = next;
        }
        Err(Error::TargetChanged)
    }
    fn keyboard(&self, keys: &[String]) -> Result<Vec<Vec<InputEvent>>, Error> {
        let min = self.conn.setup().min_keycode;
        let map = unicode::keyboard(&self.conn)?;
        let per = map.keysyms_per_keycode as usize;
        let syms = &map.keysyms;
        let lookup = |sym: u32| -> Result<(u8, bool), Error> {
            for (row, values) in syms.chunks(per).enumerate() {
                for (i, value) in values.iter().take(2).enumerate() {
                    if *value == sym {
                        return Ok((min + row as u8, i == 1));
                    }
                }
            }
            Err(Error::NativeFailure {
                code: "keyboard_mapping_unsupported".into(),
                message: format!(
                    "Keysym {sym:#x} is not in the current X11 mapping; no input was sent"
                ),
            })
        };
        let mut events = Vec::new();
        if keys.is_empty() || keys.len() > 16 {
            return Err(failed("Chord needs 1..16 keys"));
        }
        let mut codes = Vec::new();
        for name in keys {
            let sym = keysym(name).ok_or(Error::UnsupportedCapability)?;
            let (code, shifted) = lookup(sym)?;
            if shifted || codes.contains(&code) {
                return Err(Error::UnsupportedCapability);
            }
            codes.push(code);
        }
        for code in &codes {
            events.push((KEY_PRESS_EVENT, *code, 0, 0));
        }
        for code in codes.iter().rev() {
            events.push((KEY_RELEASE_EVENT, *code, 0, 0));
        }
        Ok(vec![events])
    }
    fn idle_input(&self, text: bool) -> Result<(), Error> {
        let held = self
            .conn
            .query_keymap()
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        let pointer = self
            .conn
            .xinput_xi_get_client_pointer(0)
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        if !pointer.set {
            return Err(failed("Client master pointer identity is unavailable"));
        }
        let state = self
            .conn
            .xinput_xi_query_pointer(self.root, pointer.deviceid)
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        if !input_sequence::linux_input_idle(&held.keys, &state.buttons) {
            return Err(Error::Busy);
        }
        if text
            && !input_sequence::linux_text_group_supported(
                state.mods.effective,
                state.group.effective,
            )
        {
            return Err(failed(
                "Active keyboard modifiers or group make text mapping unproven",
            ));
        }
        Ok(())
    }
    fn input_boundary(
        &mut self,
        target: &WindowTarget,
        window: u32,
        until: Instant,
    ) -> Result<(), Error> {
        check(until)?;
        if worker::closing() {
            return Err(Error::Closed);
        }
        self.validate(target)?;
        if !self.focus_owned(window)? {
            return Err(diagnostic(
                "focus_changed",
                "Exact target focus changed before the next segment",
            ));
        }
        Ok(())
    }
    fn take_pixels(
        &mut self,
        request: &Value,
        target: &WindowTarget,
        window: u32,
    ) -> Result<Pixels, Error> {
        let saved = self
            .pixels
            .remove(string(request, "binding")?)
            .ok_or(Error::StaleObservation)?;
        if saved.target != *target
            || saved.expires <= Instant::now()
            || self.unobstructed(window)? != saved.bounds
        {
            return Err(Error::StaleObservation);
        }
        Ok(saved)
    }

    fn verify_point(
        &mut self,
        pixels: &Pixels,
        window: u32,
        point: (i16, i16),
    ) -> Result<(), Error> {
        if pixels.expires <= Instant::now() || self.unobstructed(window)? != pixels.bounds {
            return Err(Error::StaleObservation);
        }
        self.point(window, &pixels.target, point.0, point.1)
    }

    fn pointer_at(&self, expected: (i16, i16)) -> Result<(), Error> {
        let actual = self
            .conn
            .query_pointer(self.root)
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        if !actual.same_screen || (actual.root_x, actual.root_y) != expected {
            return Err(failed("Pointer moved after placement"));
        }
        Ok(())
    }

    fn release_held(&self, releases: Vec<HeldInput>) {
        for input in releases {
            let (up, code) = match input {
                HeldInput::Key(code) => (KEY_RELEASE_EVENT, code),
                HeldInput::Button(code) => (BUTTON_RELEASE_EVENT, code),
            };
            if self
                .conn
                .xtest_fake_input(up, code, CURRENT_TIME, self.root, 0, 0, 0)
                .map_err(ReplyError::from)
                .and_then(|cookie| cookie.check())
                .is_err()
            {
                worker::fail_cleanup();
                break;
            }
        }
    }

    // A checked XTest request establishes the accepted prefix. Connection loss
    // makes that request's state unknown: never resend its possibly accepted up.
    fn send_segment(
        &mut self,
        target: &WindowTarget,
        events: &[InputEvent],
        drag: Option<(&Pixels, (i16, i16))>,
        until: Instant,
        dispatched: &mut bool,
    ) -> Result<(), Error> {
        self.check_session()?;
        let window = self.validate(target)?;
        if !self.focus_owned(window)? {
            return Err(diagnostic(
                "focus_changed",
                "Exact target focus changed before dispatch",
            ));
        }
        let _mutation = worker::begin(until)?;
        let mut held = HeldInputs::default();
        let mut drag = drag;
        for &(kind, detail, x, y) in events {
            // Recheck even between modifier and key downs. Ups must still run.
            if kind == KEY_PRESS_EVENT && !held.is_empty() {
                if let Err(error) = self.input_boundary(target, window, until) {
                    self.release_held(held.releases());
                    return Err(error);
                }
            }
            if let Some((pixels, current)) = &mut drag {
                let next = if kind == MOTION_NOTIFY_EVENT {
                    (x, y)
                } else {
                    *current
                };
                let checked = self
                    .check_session()
                    .and_then(|()| self.input_boundary(target, window, until))
                    .and_then(|()| self.pointer_at(*current))
                    .and_then(|()| self.verify_point(pixels, window, next));
                if let Err(error) = checked {
                    self.release_held(held.releases());
                    return Err(error);
                }
                *current = next;
            }
            *dispatched = true;
            let result = self
                .conn
                .xtest_fake_input(kind, detail, CURRENT_TIME, self.root, x, y, 0)
                .map_err(ReplyError::from)
                .and_then(|cookie| cookie.check());
            match result {
                Ok(()) => match kind {
                    KEY_PRESS_EVENT => held.pressed(HeldInput::Key(detail)),
                    KEY_RELEASE_EVENT => held.released(HeldInput::Key(detail)),
                    BUTTON_PRESS_EVENT => held.pressed(HeldInput::Button(detail)),
                    BUTTON_RELEASE_EVENT => held.released(HeldInput::Button(detail)),
                    _ => (),
                },
                Err(error) => {
                    match held.after_failed_event(
                        matches!(error, ReplyError::ConnectionError(_)),
                        matches!(kind, KEY_PRESS_EVENT | BUTTON_PRESS_EVENT),
                    ) {
                        Cleanup::Unconfirmed(may_be_held) => {
                            // A lost up acknowledgement is never replayed.
                            if may_be_held {
                                worker::fail_cleanup();
                            }
                        }
                        Cleanup::Releases(releases) => self.release_held(releases),
                    }
                    return Err(failed(error));
                }
            }
        }
        if !held.is_empty() {
            worker::fail_cleanup();
            return Err(failed("Input segment did not close its held prefix"));
        }
        Ok(())
    }
    fn action(&mut self, r: &Value, until: Instant) -> Value {
        let mut dispatched = false;
        let result = (|| {
            let target = parse_target(&r["target"])?;
            let window = self.validate(&target)?;
            let op = string(r, "operation")?;
            let _lease = Lease::acquire(until)?;
            self.validate(&target)?;
            self.idle_input(op == "typeText")?;
            let mut segments: Vec<Vec<InputEvent>> = Vec::new();
            let mut pointer = None;
            let mut drag_path = Vec::new();
            let mut scroll = None;
            match op {
                "typeText" => {
                    return self.type_text(
                        string(r, "text")?,
                        &target,
                        window,
                        &_lease,
                        until,
                        &mut dispatched,
                    )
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
                    segments = self.keyboard(&keys)?;
                }
                "click" => {
                    if r.get("modifiers").is_some() || r["button"] == "middle" {
                        return Err(Error::UnsupportedCapability);
                    }
                    let saved = self.take_pixels(r, &target, window)?;
                    pointer = Some((saved.root_point(r)?, saved));
                    let button = match r["button"].as_str() {
                        Some("left") => 1,
                        Some("right") => 3,
                        _ => return Err(Error::InvalidObservation),
                    };
                    let count = number(r, "count")?;
                    if !(1..=2).contains(&count) {
                        return Err(Error::InvalidObservation);
                    }
                    for _ in 0..count {
                        segments.push(vec![
                            (BUTTON_PRESS_EVENT, button, 0, 0),
                            (BUTTON_RELEASE_EVENT, button, 0, 0),
                        ]);
                    }
                }
                "move" | "drag" => {
                    let saved = self.take_pixels(r, &target, window)?;
                    let points = r["path"].as_array().ok_or(Error::InvalidPoint)?;
                    if (op == "move" && points.len() != 1)
                        || (op == "drag" && !(2..=256).contains(&points.len()))
                    {
                        return Err(Error::InvalidPoint);
                    }
                    let points = points
                        .iter()
                        .map(|point| saved.root_point(point))
                        .collect::<Result<Vec<_>, _>>()?;
                    let start = points[0];
                    if op == "drag" {
                        if points.iter().all(|point| *point == start) {
                            return Err(Error::InvalidPoint);
                        }
                        drag_path = points[1..].to_vec();
                    }
                    pointer = Some((start, saved));
                }
                "scroll" => {
                    let x = r["delta_x"].as_i64().ok_or(Error::InvalidObservation)?;
                    let y = r["delta_y"].as_i64().ok_or(Error::InvalidObservation)?;
                    if x.unsigned_abs() > 100 || y.unsigned_abs() > 100 || (x == 0 && y == 0) {
                        return Err(failed("Scroll needs nonzero wheel steps within -100..100"));
                    }
                    if let Some(anchor) = r.get("anchor") {
                        if anchor["kind"] != "pixels" {
                            return Err(Error::UnsupportedCapability);
                        }
                        let saved = self.take_pixels(r, &target, window)?;
                        pointer = Some((saved.root_point(anchor)?, saved));
                    }
                    scroll = Some((x, y));
                }
                "focus" => (),
                _ => return Err(Error::UnsupportedCapability),
            }
            self.pixels.retain(|_, p| p.target != target);
            self.focus(&target, window, until, &mut dispatched)?;
            self.input_boundary(&target, window, until)?;
            if let Some((x, y)) = scroll {
                if pointer.is_none() {
                    let bounds = self.unobstructed(window)?;
                    let saved = Pixels {
                        target: target.clone(),
                        bounds,
                        expires: until,
                    };
                    let center = saved.root_point(&json!({"x":bounds.w / 2,"y":bounds.h / 2}))?;
                    pointer = Some((center, saved));
                }
                for (delta, negative, positive) in [(x, 6, 7), (y, 4, 5)] {
                    for _ in 0..delta.unsigned_abs() {
                        let button = if delta < 0 { negative } else { positive };
                        segments.push(vec![
                            (BUTTON_PRESS_EVENT, button, 0, 0),
                            (BUTTON_RELEASE_EVENT, button, 0, 0),
                        ]);
                    }
                }
            }
            if let Some(&((x, y), ref saved)) = pointer.as_ref() {
                for &(x, y) in &drag_path {
                    check(until)?;
                    self.point(window, &saved.target, x, y)?;
                }
                segments.insert(0, vec![(MOTION_NOTIFY_EVENT, 0, x, y)]);
                if !drag_path.is_empty() {
                    let mut drag = vec![(BUTTON_PRESS_EVENT, 1, 0, 0)];
                    drag.extend(
                        drag_path
                            .iter()
                            .map(|&(x, y)| (MOTION_NOTIFY_EVENT, 0, x, y)),
                    );
                    drag.push((BUTTON_RELEASE_EVENT, 1, 0, 0));
                    segments.push(drag);
                }
            }
            let mut placed = None;
            input_sequence::run(&segments, |step| match step {
                Step::Verify => {
                    self.input_boundary(&target, window, until)?;
                    self.idle_input(op == "typeText")?;
                    if let Some(&(start, ref saved)) = pointer.as_ref() {
                        let point = placed.unwrap_or(start);
                        self.verify_point(saved, window, point)?;
                        if placed.is_some() {
                            self.pointer_at(point)?;
                        }
                    }
                    Ok(())
                }
                Step::Dispatch(segment) => {
                    let drag = if op == "drag" && placed.is_some() {
                        pointer.as_ref().map(|(start, saved)| (saved, *start))
                    } else {
                        None
                    };
                    self.send_segment(&target, segment, drag, until, &mut dispatched)?;
                    if let Some((_, _, x, y)) = segment
                        .iter()
                        .rev()
                        .find(|event| event.0 == MOTION_NOTIFY_EVENT)
                    {
                        placed = Some((*x, *y));
                    }
                    std::thread::sleep(Duration::from_millis(if pointer.is_some() {
                        25
                    } else {
                        3
                    }));
                    Ok(())
                }
            })
        })();
        let mut reply = match result {
            Ok(()) => json!({"dispatch":"dispatched","evidence":"unverified"}),
            Err(error) => {
                let mut value = error_reply(error, true);
                if dispatched {
                    value["dispatch"] = json!("unknown");
                }
                value
            }
        };
        if worker::cleanup_failed() {
            reply["shutdown_error"] = json!({"code":"input_cleanup_failed","message":"Paired input or transaction lease cleanup is unconfirmed"});
        }
        reply
    }
}
fn keysym(name: &str) -> Option<u32> {
    let upper = name.to_ascii_uppercase();
    Some(match upper.as_str() {
        "CTRL" | "CONTROL" => 0xffe3,
        "SHIFT" => 0xffe1,
        "ALT" | "OPTION" => 0xffe9,
        "META" | "SUPER" | "WIN" => 0xffeb,
        "ENTER" | "RETURN" => 0xff0d,
        "TAB" => 0xff09,
        "ESC" | "ESCAPE" => 0xff1b,
        "SPACE" => 32,
        "BACKSPACE" => 0xff08,
        "DELETE" => 0xffff,
        "LEFT" => 0xff51,
        "UP" => 0xff52,
        "RIGHT" => 0xff53,
        "DOWN" => 0xff54,
        "HOME" => 0xff50,
        "END" => 0xff57,
        "PAGEUP" | "PAGE_UP" => 0xff55,
        "PAGEDOWN" | "PAGE_DOWN" => 0xff56,
        _ => {
            if upper.len() == 1 && upper.as_bytes()[0].is_ascii_alphanumeric() {
                upper.to_ascii_lowercase().as_bytes()[0] as u32
            } else if let Some(n) = upper
                .strip_prefix('F')
                .and_then(|s| s.parse::<u32>().ok())
                .filter(|n| (1..=24).contains(n))
            {
                0xffbd + n
            } else {
                return None;
            }
        }
    })
}

#[cfg(test)]
mod linux_regressions {
    use super::*;
    #[test]
    fn reused_pid_does_not_match_a_prior_generation() {
        let mut stamp = process_stamp(std::process::id()).unwrap();
        verify_process(&stamp).unwrap();
        stamp.generation = stamp.generation.wrapping_sub(1);
        assert!(matches!(verify_process(&stamp), Err(Error::TargetChanged)));
    }
    #[test]
    fn reaped_child_is_a_lifecycle_event() {
        let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        child.wait().unwrap();
        assert!(
            matches!(process_stamp(child.id()),Err(Error::NativeFailure{code,..}) if code=="app_exited")
        );
    }
    #[test]
    fn shape_extents_remove_non_visible_frame_area() {
        let frame = Bounds {
            x: 0,
            y: 992,
            w: 1920,
            h: 88,
        };
        let shape = shape_bounds(frame, true, 0, 16, 1920, 72);
        let chrome = Bounds {
            x: 0,
            y: 0,
            w: 1920,
            h: 1008,
        };
        assert!(!overlaps(chrome, shape));
    }
    #[test]
    fn one_by_one_window_only_blocks_its_actual_pixel() {
        let target = Bounds {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        let marker = shape_bounds(target, true, 0, 0, 1, 1);
        assert!(overlaps(target, marker));
        assert!(!blocks_capture(target, marker));
        assert!(!overlaps(
            Bounds {
                x: 10,
                y: 10,
                w: 100,
                h: 100
            },
            marker
        ));
    }
    #[test]
    fn unshaped_window_keeps_its_full_geometry() {
        let geometry = Bounds {
            x: 20,
            y: 30,
            w: 40,
            h: 50,
        };
        assert_eq!(shape_bounds(geometry, false, 5, 6, 1, 1), geometry);
    }
}
