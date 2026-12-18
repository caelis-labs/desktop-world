//! Resolve the desktop on the machine running DTW. A single launch plan
//! binds catalog and app workers for the lifetime of this supervisor.
use crate::computer::Error;
use std::{
    collections::HashMap, env, fs, os::fd::AsRawFd, os::unix::fs::MetadataExt, path::Path,
    sync::mpsc, sync::OnceLock, time::Duration,
};
use x11rb::{
    protocol::xproto::ConnectionExt,
    rust_connection::{DefaultStream, RustConnection},
};
use x11rb_protocol::{parse_display::ConnectAddress, xauth};
use zbus::{
    blocking::{connection::Builder, Connection, Proxy},
    zvariant::{OwnedObjectPath, OwnedValue},
};

const LOGIN: &str = "org.freedesktop.login1";
const SESSION: &str = "org.freedesktop.login1.Session";
const SYSTEM: &str = "unix:path=/run/dbus/system_bus_socket";
const MANAGER: &str = "org.freedesktop.login1.Manager";
type SessionRow = (String, u32, String, String, OwnedObjectPath);
type Properties = HashMap<String, OwnedValue>;

pub(in crate::backends) struct Launch {
    pub env: Vec<(&'static str, String)>,
    pub stamp: String,
}

fn unavailable(message: &str) -> Error {
    Error::NativeFailure {
        code: "display_unavailable".into(),
        message: message.into(),
    }
}
fn wayland() -> Error {
    Error::NativeFailure {
        code: "wayland_unsupported".into(),
        message: "DTW requires a native X11 session. Wayland and XWayland are unsupported".into(),
    }
}
fn invalid() -> Error {
    unavailable("Cannot verify an active, unlocked local X11 desktop for this user. Sign in or unlock it on the DTW machine, check system bus access and restart the MCP server")
}
fn mismatch() -> Error {
    unavailable("The display or user manager does not match the local X11 login. Start from the intended desktop or a clean shell without display forwarding, then restart the MCP server")
}
fn authorization() -> Error {
    unavailable("X11 authorization missing, stale or rejected. Check the selected login's private XAUTHORITY file and local X server, then restart the host/MCP from that desktop")
}

fn check_type(kind: &str, wayland_display: &str) -> Result<(), Error> {
    if kind.eq_ignore_ascii_case("wayland") || !wayland_display.is_empty() {
        return Err(wayland());
    }
    Ok(())
}

fn inherited() -> Result<(), Error> {
    if matches!(
        env::var("XDG_SESSION_CLASS").as_deref(),
        Ok("greeter" | "lock-screen")
    ) {
        return Err(invalid());
    }
    check_type(
        &env::var("XDG_SESSION_TYPE").unwrap_or_default(),
        &env::var_os("WAYLAND_DISPLAY")
            .unwrap_or_default()
            .to_string_lossy(),
    )
}

// Accept only the local Unix form. In particular never interpret an SSH
// display as a reason to search for some other desktop.
fn number(display: &str) -> Result<u16, Error> {
    let digits = display.strip_prefix(':').ok_or_else(mismatch)?;
    let n = digits.parse::<u16>().map_err(|_| mismatch())?;
    if digits != n.to_string() {
        return Err(mismatch());
    }
    Ok(n)
}

fn local_display(display: &str, kind: &str) -> Result<Option<String>, Error> {
    if display.is_empty() {
        return Ok(None);
    }
    if !matches!(kind, "" | "x11") {
        return Err(mismatch());
    }
    let display = display.strip_suffix(".0").unwrap_or(display);
    number(display)?;
    Ok(Some(display.to_string()))
}

fn bus(address: &str) -> Result<Connection, Error> {
    Builder::address(address)
        .map_err(|_| invalid())?
        .method_timeout(Duration::from_millis(500))
        .build()
        .map_err(|_| invalid())
}

struct Login {
    system: Connection,
    path: OwnedObjectPath,
    id: String,
}

impl Login {
    fn open(id: String) -> Result<Self, Error> {
        let system = bus(SYSTEM)?;
        let path = Proxy::new(&system, LOGIN, "/org/freedesktop/login1", MANAGER)
            .and_then(|p| p.call("GetSession", &(id.as_str(),)))
            .map_err(|_| invalid())?;
        Ok(Self { system, path, id })
    }

    fn read(&self) -> Result<Properties, Error> {
        // GetAll is an uncached snapshot, including LockedHint. A cached
        // property proxy could outlive a lock, VT switch or logout.
        Proxy::new(
            &self.system,
            LOGIN,
            &self.path,
            "org.freedesktop.DBus.Properties",
        )
        .and_then(|p| p.call("GetAll", &(SESSION,)))
        .map_err(|_| invalid())
    }
}

#[derive(Debug, PartialEq)]
struct Desktop {
    id: String,
    display: String,
    start: u64,
}

// Distinguish known ineligible sessions from incomplete observations. Never
// turn a failed query into evidence that the remaining login is unique.
fn inspect(mut p: Properties, id: &str, uid: u32) -> Result<Option<Desktop>, Error> {
    let mut take = |key: &str| p.remove(key).ok_or_else(invalid);
    let (owner, _): (u32, OwnedObjectPath) = take("User")?.try_into().map_err(|_| invalid())?;
    let (seat, _): (String, OwnedObjectPath) = take("Seat")?.try_into().map_err(|_| invalid())?;
    if owner != uid || String::try_from(take("Id")?).as_deref() != Ok(id) {
        return Err(invalid());
    }
    if seat.is_empty()
        || String::try_from(take("Class")?).map_err(|_| invalid())? != "user"
        || String::try_from(take("State")?).map_err(|_| invalid())? != "active"
        || bool::try_from(take("Remote")?).map_err(|_| invalid())?
        || !bool::try_from(take("Active")?).map_err(|_| invalid())?
        || bool::try_from(take("LockedHint")?).map_err(|_| invalid())?
    {
        return Ok(None);
    }
    let kind = String::try_from(take("Type")?).map_err(|_| invalid())?;
    check_type(&kind, "")?;
    if kind != "x11" {
        return Ok(None);
    }
    let display = String::try_from(take("Display")?).map_err(|_| invalid())?;
    let start = u64::try_from(take("TimestampMonotonic")?).map_err(|_| invalid())?;
    number(&display)?;
    if start == 0 {
        return Err(invalid());
    }
    Ok(Some(Desktop {
        id: id.into(),
        display,
        start,
    }))
}

fn select(
    candidates: Vec<Desktop>,
    display: Option<&str>,
    id: Option<&str>,
) -> Result<Option<Desktop>, Error> {
    let mut matches = candidates
        .into_iter()
        .filter(|d| display.is_none_or(|v| v == d.display) && id.is_none_or(|v| v == d.id));
    let first = matches.next();
    if matches.next().is_some() {
        return Err(unavailable("Several local X11 desktops are active. Start the host or MCP in the intended graphical terminal to choose one"));
    }
    if first.is_none() && id.is_some() {
        return Err(mismatch());
    }
    Ok(first)
}

fn discover(uid: u32, display: Option<&str>, id: Option<&str>) -> Result<Option<Desktop>, Error> {
    let system = bus(SYSTEM)?;
    let rows: Vec<SessionRow> = Proxy::new(&system, LOGIN, "/org/freedesktop/login1", MANAGER)
        .and_then(|p| p.call("ListSessions", &()))
        .map_err(|_| invalid())?;
    let mut candidates = Vec::new();
    let mut wayland_seen = false;
    for (login_id, owner, _, seat, path) in rows {
        if owner != uid || seat.is_empty() {
            continue;
        }
        let login = Login {
            system: system.clone(),
            path,
            id: login_id,
        };
        let snapshot = login.read()?;
        let claimed = display.is_some_and(|want| {
            snapshot
                .get("Display")
                .and_then(|v| <&str>::try_from(v).ok())
                == Some(want)
        });
        match inspect(snapshot, &login.id, uid) {
            Ok(None) if claimed => return Err(invalid()),
            Ok(Some(d)) => candidates.push(d),
            Ok(None) => (),
            Err(e) if e == wayland() => wayland_seen = true,
            Err(e) => return Err(e),
        }
    }
    let selected = select(candidates, display, id)?;
    if selected.is_none() && wayland_seen {
        return Err(wayland());
    }
    Ok(selected)
}

fn manager_auth(vars: &[String], id: &str, display: &str) -> Result<String, Error> {
    let value = |key: &str| {
        let mut values = vars
            .iter()
            .filter_map(|v| v.split_once('='))
            .filter(|(k, _)| *k == key);
        let first = values.next().map(|(_, v)| v).unwrap_or("");
        if values.next().is_some() {
            return Err(mismatch());
        }
        Ok(first)
    };
    let kind = value("XDG_SESSION_TYPE")?;
    check_type(kind, value("WAYLAND_DISPLAY")?)?;
    if kind != "x11" || value("XDG_SESSION_ID")? != id || value("DISPLAY")? != display {
        return Err(mismatch());
    }
    Ok(value("XAUTHORITY")?.to_owned())
}

fn auth_stamp(path: &str, uid: u32) -> Result<String, Error> {
    if !Path::new(path).is_absolute() {
        return Err(authorization());
    }
    let m = fs::symlink_metadata(path).map_err(|_| authorization())?;
    if !m.is_file() || m.uid() != uid || m.mode() & 0o477 != 0o400 || m.len() == 0 {
        return Err(authorization());
    }
    Ok(format!(
        "{}:{}:{}:{}",
        m.dev(),
        m.ino(),
        m.ctime(),
        m.ctime_nsec()
    ))
}

fn manager_authority(address: &str, desktop: &Desktop) -> Result<String, Error> {
    let user = bus(address).map_err(|_| {
        unavailable("Cannot reach this user's systemd bus. Start inside a local graphical login or check user bus access")
    })?;
    let vars: Vec<String> = Proxy::new(
        &user,
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.DBus.Properties",
    )
    .and_then(|p| {
        p.call::<_, _, OwnedValue>("Get", &("org.freedesktop.systemd1.Manager", "Environment"))
    })
    .and_then(|v| Ok(v.try_into()?))
    .map_err(|_| mismatch())?;
    manager_auth(&vars, &desktop.id, &desktop.display)
}

fn resolve() -> Result<Launch, Error> {
    inherited()?;
    let uid = unsafe { libc::geteuid() };
    let kind = env::var("XDG_SESSION_TYPE").unwrap_or_default();
    let display = env::var_os("DISPLAY")
        .unwrap_or_default()
        .into_string()
        .map_err(|_| mismatch())?;
    let local = local_display(&display, &kind)?;
    // TTY/SSH session IDs describe the caller, never the graphical login.
    let id = env::var("XDG_SESSION_ID")
        .ok()
        .filter(|s| !s.is_empty() && kind == "x11");
    let selected = if local.is_some() && id.is_none() && !Path::new("/run/systemd/system").exists()
    {
        None
    } else {
        discover(uid, local.as_deref(), id.as_deref())?
    };
    // A private virtual X server has no logind record. The worker verifies
    // the Unix peer before allowing this inherited, non-discovery path.
    if selected.is_none() && local.is_some() && id.is_none() && kind == "x11" {
        return Ok(Launch {
            env: vec![],
            stamp: String::new(),
        });
    }
    let desktop = selected.ok_or_else(invalid)?;
    let runtime = format!("/run/user/{uid}");
    let address = format!("unix:path={runtime}/bus");
    let supplied = env::var_os("XAUTHORITY").filter(|v| !v.is_empty());
    let auth = match (local, supplied) {
        (Some(_), Some(path)) => path.into_string().map_err(|_| authorization())?,
        (_, inherited) => {
            let path = manager_authority(&address, &desktop)?;
            if inherited.is_some_and(|v| v != path.as_str()) {
                return Err(authorization());
            }
            path
        }
    };
    let stamp = auth_stamp(&auth, uid)?;
    Ok(Launch {
        env: vec![
            ("DISPLAY", desktop.display),
            ("XAUTHORITY", auth),
            ("XDG_RUNTIME_DIR", runtime),
            ("DBUS_SESSION_BUS_ADDRESS", address),
            ("XDG_SESSION_TYPE", "x11".into()),
            ("XDG_SESSION_ID", desktop.id),
        ],
        stamp: format!("{}:{stamp}", desktop.start),
    })
}

pub(in crate::backends) fn launch() -> Result<&'static Launch, Error> {
    static PIN: OnceLock<Result<Launch, Error>> = OnceLock::new();
    // Blocking zbus uses its own runtime. Do not nest it in the MCP runtime.
    PIN.get_or_init(|| {
        // The bus authentication handshake precedes method timeouts. Bound
        // supervisor startup too, including a stalled local bus.
        let (send, recv) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .spawn(move || {
                let _ = send.send(resolve());
            })
            .map_err(|_| invalid())?;
        recv.recv_timeout(Duration::from_secs(3))
            .map_err(|_| invalid())?
    })
    .as_ref()
    .map_err(Clone::clone)
}

pub(super) struct Binding {
    login: Login,
    display: String,
    auth: String,
    stamp: String,
}

impl Binding {
    pub(super) fn from_env(stamp: &str) -> Result<Option<Self>, Error> {
        inherited()?;
        if stamp.is_empty() {
            return Ok(None);
        }
        let bound = Self {
            login: Login::open(env::var("XDG_SESSION_ID").map_err(|_| invalid())?)?,
            display: env::var("DISPLAY").map_err(|_| mismatch())?,
            auth: env::var("XAUTHORITY").map_err(|_| authorization())?,
            stamp: stamp.into(),
        };
        bound.check()?;
        Ok(Some(bound))
    }

    pub(super) fn check(&self) -> Result<(), Error> {
        let Desktop { display, start, .. } = inspect(self.login.read()?, &self.login.id, unsafe {
            libc::geteuid()
        })?
        .ok_or_else(invalid)?;
        if display != self.display {
            return Err(mismatch());
        }
        let stamp = auth_stamp(&self.auth, unsafe { libc::geteuid() })?;
        if self.stamp != format!("{start}:{stamp}") {
            return Err(authorization());
        }
        Ok(())
    }
}

// The Unix peer must be the local system X server or this user. Check
// before x11rb sends any authorization data to the selected socket.
fn check_peer(stream: &DefaultStream) -> Result<libc::ucred, Error> {
    let mut cred = std::mem::MaybeUninit::<libc::ucred>::uninit();
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the descriptor is borrowed from a live stream and the kernel
    // must return the entire ucred before we read it.
    let status = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            cred.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 || size as usize != std::mem::size_of::<libc::ucred>() {
        return Err(authorization());
    }
    let peer = unsafe { cred.assume_init() };
    if peer.uid != 0 && peer.uid != unsafe { libc::geteuid() } {
        return Err(authorization());
    }
    Ok(peer)
}

pub(super) fn connect(binding: Option<&Binding>) -> Result<(RustConnection, usize), Error> {
    let display = env::var("DISPLAY").map_err(|_| invalid())?;
    let number = number(display.strip_suffix(".0").unwrap_or(&display))?;
    let socket = format!("/tmp/.X11-unix/X{number}");
    let (stream, (family, address)) =
        DefaultStream::connect(&ConnectAddress::Socket(socket)).map_err(|_| authorization())?;
    let peer = check_peer(&stream)?;
    // The private, inherited display path is limited to same-user Xvfb.
    // Inspect this socket's peer only, never argv or process environments.
    let virtual_server = binding.is_none()
        && peer.uid == unsafe { libc::geteuid() }
        && fs::read_link(format!("/proc/{}/exe", peer.pid))
            .is_ok_and(|exe| exe.file_name().is_some_and(|name| name == "Xvfb"));
    let supplied = env::var_os("XAUTHORITY").is_some_and(|s| !s.is_empty());
    if binding.is_none() && !virtual_server && (supplied || peer.uid != unsafe { libc::geteuid() })
    {
        return Err(mismatch());
    }
    let (name, data) = if binding.is_none() && !supplied {
        (Vec::new(), Vec::new())
    } else {
        if binding.is_none() {
            auth_stamp(
                &env::var("XAUTHORITY").map_err(|_| authorization())?,
                unsafe { libc::geteuid() },
            )?;
        }
        xauth::get_auth(family, &address, number)
            .map_err(|_| authorization())?
            .filter(|(_, data)| !data.is_empty())
            .ok_or_else(authorization)?
    };
    if let Some(bound) = binding {
        bound.check()?;
    }
    let conn = RustConnection::connect_to_stream_with_auth_info(stream, 0, name, data)
        .map_err(|_| authorization())?;
    // A compositor can supply the listening socket itself. Ask the server
    // before attributing a private virtual display to its listening process.
    if conn
        .query_extension(b"XWAYLAND")
        .map_err(|_| invalid())?
        .reply()
        .map_err(|_| invalid())?
        .present
    {
        return Err(wayland());
    }
    if binding.is_none() && !virtual_server {
        return Err(mismatch());
    }
    Ok((conn, 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use zbus::zvariant::{Str, Value};

    fn text(value: &'static str) -> OwnedValue {
        Str::from(value).into()
    }

    fn snapshot() -> HashMap<String, OwnedValue> {
        let path = OwnedObjectPath::try_from("/fixture").unwrap();
        [
            ("Id", text("17")),
            (
                "Seat",
                Value::from(("seat0", path.clone())).try_into().unwrap(),
            ),
            ("User", Value::from((123u32, path)).try_into().unwrap()),
            ("Class", text("user")),
            ("Type", text("x11")),
            ("State", text("active")),
            ("Active", true.into()),
            ("LockedHint", false.into()),
            ("Remote", false.into()),
            ("Display", text(":11")),
            ("TimestampMonotonic", 500u64.into()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
    }

    #[test]
    fn only_an_active_local_user_login_is_eligible() {
        assert_eq!(
            inspect(snapshot(), "17", 123),
            Ok(Some(desktop("17", ":11")))
        );
        assert!(inspect(HashMap::new(), "17", 123).is_err());
        assert!(inspect(snapshot(), "18", 123).is_err());
        assert!(inspect(snapshot(), "17", 456).is_err());
        for (key, value) in [
            ("Class", text("greeter")),
            ("Class", text("lock-screen")),
            ("State", text("closing")),
            ("Active", false.into()),
            ("LockedHint", true.into()),
            ("Remote", true.into()),
            ("Type", text("tty")),
            ("Display", text("localhost:11")),
            ("Display", text(":99.1")),
            ("Display", text(":")),
            ("Display", text("")),
            ("TimestampMonotonic", 0u64.into()),
        ] {
            let mut p = snapshot();
            p.insert(key.into(), value);
            assert!(!matches!(inspect(p, "17", 123), Ok(Some(_))), "{key}");
        }
        for key in snapshot().keys() {
            let mut p = snapshot();
            p.remove(key);
            assert!(!matches!(inspect(p, "17", 123), Ok(Some(_))), "{key}");
        }
    }

    fn desktop(id: &str, display: &str) -> Desktop {
        Desktop {
            id: id.into(),
            display: display.into(),
            start: 500,
        }
    }

    #[test]
    fn clean_and_tty_callers_need_one_unambiguous_desktop() {
        assert_eq!(select(vec![], None, None), Ok(None));
        let only = || vec![desktop("17", ":11")];
        assert_eq!(select(only(), None, None), Ok(Some(desktop("17", ":11"))));
        let both = || vec![desktop("18", ":12"), desktop("17", ":11")];
        assert!(select(both(), None, None).is_err());
        assert_eq!(
            select(both(), Some(":11"), None),
            Ok(Some(desktop("17", ":11")))
        );
        assert_eq!(
            select(both(), None, Some("18")),
            Ok(Some(desktop("18", ":12")))
        );
        assert!(select(both(), Some(":12"), Some("17")).is_err());
        assert!(select(only(), None, Some("18")).is_err());
        assert_eq!(select(only(), Some(":12"), None), Ok(None));
    }

    #[test]
    fn forwarded_and_tty_displays_do_not_trigger_discovery() {
        assert_eq!(local_display("", "tty"), Ok(None));
        assert_eq!(local_display("", ""), Ok(None));
        assert_eq!(local_display(":11.0", "x11"), Ok(Some(":11".into())));
        assert!(local_display(":11", "tty").is_err());
        for bad in [
            "localhost:10.0",
            "host:1",
            "tcp/127.0.0.1:0",
            ":1.5",
            ":01",
            ":+1",
            ":65536",
        ] {
            assert!(local_display(bad, "").is_err());
        }
    }

    #[test]
    fn manager_cannot_choose_or_mix_logins() {
        let mut vars = vec![
            "XDG_SESSION_TYPE=x11".into(),
            "XDG_SESSION_ID=17".into(),
            "DISPLAY=:11".into(),
            "XAUTHORITY=/fixture/private".into(),
            "UNRELATED=private".into(),
        ];
        assert_eq!(
            manager_auth(&vars, "17", ":11").unwrap(),
            "/fixture/private"
        );
        assert!(manager_auth(&vars, "18", ":11").is_err());
        assert!(manager_auth(&vars, "17", ":12").is_err());
        vars.push("DISPLAY=:12".into());
        assert!(manager_auth(&vars, "17", ":11").is_err());
        assert!(manager_auth(&[], "17", ":11").is_err());
        assert!(manager_auth(&vars[1..4], "17", ":11").is_err());
        assert!(manager_auth(&vars[..1], "17", ":11").is_err());
    }

    #[test]
    fn wayland_is_rejected_in_parent_login_and_manager() {
        assert_eq!(check_type("tty", ""), Ok(()));
        assert_eq!(check_type("wayland", ""), Err(wayland()));
        assert_eq!(check_type("x11", "wayland-0"), Err(wayland()));
        let mut p = snapshot();
        p.insert("Type".into(), text("wayland"));
        assert_eq!(inspect(p, "17", 123), Err(wayland()));
        assert_eq!(
            manager_auth(&["WAYLAND_DISPLAY=wayland-0".into()], "17", ":11"),
            Err(wayland())
        );
    }

    #[test]
    fn stale_missing_or_non_private_authority_fails_closed() {
        let root = env::temp_dir().join(format!("dtw-auth-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let file = root.join("fixture");
        let path = file.to_str().unwrap();
        let uid = unsafe { libc::geteuid() };
        assert!(auth_stamp(path, uid).is_err());
        fs::write(&file, b"").unwrap();
        assert!(auth_stamp(path, uid).is_err());
        fs::write(&file, b"fixture").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let before = auth_stamp(path, uid).unwrap();
        assert!(auth_stamp(path, uid + 1).is_err());
        let link = root.join("link");
        symlink(&file, &link).unwrap();
        assert!(auth_stamp(link.to_str().unwrap(), uid).is_err());
        fs::rename(&file, root.join("old")).unwrap();
        fs::write(&file, b"other").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        assert_ne!(auth_stamp(path, uid).unwrap(), before);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(auth_stamp(path, uid), Err(authorization()));
        fs::remove_dir_all(root).unwrap();
    }
}
