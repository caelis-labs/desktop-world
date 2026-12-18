//! Opt-in attachment for non-graphical parents. Pin the *same* login for the
//! catalog and all app workers. Never import the manager's general environment.
use crate::computer::Error;
use std::{
    collections::HashMap, env, fs, os::fd::AsRawFd, os::unix::fs::MetadataExt, path::Path,
    sync::mpsc, sync::OnceLock, time::Duration,
};
use x11rb::rust_connection::{DefaultStream, RustConnection};
use x11rb_protocol::{parse_display::ConnectAddress, xauth};
use zbus::{
    blocking::{connection::Builder, Connection, Proxy},
    zvariant::{OwnedObjectPath, OwnedValue},
};

const LOGIN: &str = "org.freedesktop.login1";
const SESSION: &str = "org.freedesktop.login1.Session";
const SYSTEM: &str = "unix:path=/run/dbus/system_bus_socket";
const SELECT: &str = "DTW_X11_SESSION";
const STAMP: &str = "DTW_X11_SESSION_START";
type Environment = Vec<(&'static str, String)>;

fn unavailable(message: &str) -> Error {
    Error::NativeFailure {
        code: "display_unavailable".into(),
        message: message.into(),
    }
}
pub(super) fn wayland() -> Error {
    Error::NativeFailure {
        code: "wayland_unsupported".into(),
        message: "DTW requires a native X11 session. Wayland and XWayland are unsupported".into(),
    }
}
fn invalid() -> Error {
    unavailable("Cannot verify the selected active, unlocked local X11 user login. Check loginctl show-session ID and system bus access, then restart the host/MCP with DTW_X11_SESSION=ID")
}
fn mismatch() -> Error {
    unavailable("Graphical environment does not match the selected X11 login. Check the user manager's DISPLAY, XDG_SESSION_TYPE and XDG_SESSION_ID. Start from that desktop or restart the host/MCP after a fresh graphical login")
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

// Numeric logind IDs and its generated cNN form. Never resolve "self", "auto"
// or a display number supplied as a login ID.
fn validate_id(id: &str) -> Result<(), Error> {
    let digits = id.strip_prefix('c').unwrap_or(id);
    if digits.is_empty() || digits.len() > 20 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    Ok(())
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
        validate_id(&id)?;
        let system = bus(SYSTEM)?;
        let path = Proxy::new(
            &system,
            LOGIN,
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
        )
        .and_then(|p| p.call("GetSession", &(id.as_str(),)))
        .map_err(|_| invalid())?;
        Ok(Self { system, path, id })
    }

    fn read(&self) -> Result<(String, u64), Error> {
        // GetAll is an uncached snapshot, including LockedHint. A cached
        // property proxy could outlive a lock, VT switch or logout.
        let snapshot = Proxy::new(
            &self.system,
            LOGIN,
            &self.path,
            "org.freedesktop.DBus.Properties",
        )
        .and_then(|p| p.call("GetAll", &(SESSION,)))
        .map_err(|_| invalid())?;
        verify(snapshot, &self.id, unsafe { libc::geteuid() })
    }
}

fn verify(mut p: HashMap<String, OwnedValue>, id: &str, uid: u32) -> Result<(String, u64), Error> {
    let mut take = |key: &str| p.remove(key).ok_or_else(invalid);
    let (owner, _): (u32, OwnedObjectPath) = take("User")?.try_into().map_err(|_| invalid())?;
    let (seat, _): (String, OwnedObjectPath) = take("Seat")?.try_into().map_err(|_| invalid())?;
    if owner != uid
        || seat.is_empty()
        || String::try_from(take("Id")?).as_deref() != Ok(id)
        || String::try_from(take("Class")?).as_deref() != Ok("user")
        || String::try_from(take("State")?).as_deref() != Ok("active")
        || bool::try_from(take("Remote")?) != Ok(false)
        || bool::try_from(take("Active")?) != Ok(true)
        || bool::try_from(take("LockedHint")?) != Ok(false)
    {
        return Err(invalid());
    }
    let kind = String::try_from(take("Type")?).map_err(|_| invalid())?;
    check_type(&kind, "")?;
    let display = String::try_from(take("Display")?).map_err(|_| invalid())?;
    let start = u64::try_from(take("TimestampMonotonic")?).map_err(|_| invalid())?;
    if kind != "x11"
        || start == 0
        || !display.strip_prefix(':').is_some_and(|n| {
            !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()) && n.parse::<u16>().is_ok()
        })
    {
        return Err(invalid());
    }
    Ok((display, start))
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

fn resolve(id: String) -> Result<Environment, Error> {
    inherited()?;
    let login = Login::open(id)?;
    let (display, start) = login.read()?;
    let uid = unsafe { libc::geteuid() };
    let runtime = format!("/run/user/{uid}");
    let address = format!("unix:path={runtime}/bus");
    let user = bus(&address).map_err(|_| {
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
    let auth = manager_auth(&vars, &login.id, &display)?;
    if env::var_os("DISPLAY").is_some_and(|v| !v.is_empty() && v != display.as_str()) {
        return Err(mismatch());
    }
    if env::var_os("XAUTHORITY").is_some_and(|v| !v.is_empty() && v != auth.as_str()) {
        return Err(authorization());
    }
    let stamp = auth_stamp(&auth, uid)?;
    Ok(vec![
        ("DISPLAY", display),
        ("XAUTHORITY", auth),
        ("XDG_RUNTIME_DIR", runtime),
        ("DBUS_SESSION_BUS_ADDRESS", address),
        ("XDG_SESSION_TYPE", "x11".into()),
        ("XDG_SESSION_ID", login.id),
        (STAMP, format!("{start}:{stamp}")),
    ])
}

pub(in crate::backends) fn worker_env() -> Result<&'static [(&'static str, String)], Error> {
    static PIN: OnceLock<Result<Environment, Error>> = OnceLock::new();
    let Some(id) = env::var_os(SELECT) else {
        return Ok(&[]);
    };
    // Blocking zbus uses its own runtime. Do not nest it in the MCP runtime.
    PIN.get_or_init(|| {
        // The bus authentication handshake precedes method timeouts. Bound
        // supervisor startup too, including a stalled local bus.
        let (send, recv) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .spawn(move || {
                let result = id.into_string().map_err(|_| invalid()).and_then(resolve);
                let _ = send.send(result);
            })
            .map_err(|_| invalid())?;
        recv.recv_timeout(Duration::from_secs(3))
            .map_err(|_| invalid())?
    })
    .as_deref()
    .map_err(Clone::clone)
}

pub(super) struct Binding {
    login: Login,
    display: String,
    auth: String,
    stamp: String,
}

impl Binding {
    pub(super) fn from_env() -> Result<Option<Self>, Error> {
        inherited()?;
        let Some(id) = env::var_os(SELECT) else {
            return Ok(None);
        };
        let bound = Self {
            login: Login::open(id.into_string().map_err(|_| invalid())?)?,
            display: env::var("DISPLAY").map_err(|_| mismatch())?,
            auth: env::var("XAUTHORITY").map_err(|_| authorization())?,
            stamp: env::var(STAMP).map_err(|_| invalid())?,
        };
        bound.check()?;
        Ok(Some(bound))
    }

    pub(super) fn check(&self) -> Result<(), Error> {
        let (display, start) = self.login.read()?;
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
fn check_peer(stream: &DefaultStream) -> Result<(), Error> {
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
    Ok(())
}

pub(super) fn connect(binding: Option<&Binding>) -> Result<(RustConnection, usize), Error> {
    let Some(binding) = binding else {
        if env::var_os("DISPLAY").is_none_or(|s| s.is_empty()) {
            return Err(unavailable("No DISPLAY inherited. Check loginctl list-sessions for an active unlocked local X11 login. If headless, sign in locally. Otherwise start from that desktop or explicitly set DTW_X11_SESSION=ID and restart the host/MCP"));
        }
        if env::var("XDG_SESSION_TYPE").as_deref() == Ok("tty") {
            return Err(unavailable("A tty login cannot prove a local graphical DISPLAY. Start on the desktop or select the login explicitly with DTW_X11_SESSION=ID"));
        }
        return RustConnection::connect(None).map_err(|_| unavailable(
            "Cannot connect to the inherited X11 DISPLAY. Check the local server and XAUTHORITY, then restart the host/MCP from the graphical login"
        ));
    };
    // RustConnection::connect silently tries unauthenticated setup on an
    // unreadable or unmatched authority. Require a matching local record here.
    let number = binding.display[1..].parse::<u16>().map_err(|_| invalid())?;
    let socket = format!("/tmp/.X11-unix/X{number}");
    let (stream, (family, address)) =
        DefaultStream::connect(&ConnectAddress::Socket(socket)).map_err(|_| authorization())?;
    check_peer(&stream)?;
    let (name, data) = xauth::get_auth(family, &address, number)
        .map_err(|_| authorization())?
        .filter(|(_, data)| !data.is_empty())
        .ok_or_else(authorization)?;
    binding.check()?;
    let conn = RustConnection::connect_to_stream_with_auth_info(stream, 0, name, data)
        .map_err(|_| authorization())?;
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
    fn only_an_exact_selected_local_user_login_is_eligible() {
        assert_eq!(verify(snapshot(), "17", 123), Ok((":11".into(), 500)));
        assert!(verify(HashMap::new(), "17", 123).is_err());
        assert!(verify(snapshot(), "18", 123).is_err());
        assert!(verify(snapshot(), "17", 456).is_err());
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
            assert!(verify(p, "17", 123).is_err(), "{key}");
        }
        for key in snapshot().keys() {
            let mut p = snapshot();
            p.remove(key);
            assert!(verify(p, "17", 123).is_err(), "{key}");
        }
    }

    #[test]
    fn never_pick_a_login_by_default_or_mix_two_logins() {
        for id in ["", "auto", "self", "17,18", "c", ":11", "17\n"] {
            assert!(validate_id(id).is_err());
        }
        assert!(validate_id("c42").is_ok());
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
    }

    #[test]
    fn wayland_is_rejected_in_parent_login_and_manager() {
        assert_eq!(check_type("tty", ""), Ok(()));
        assert_eq!(check_type("wayland", ""), Err(wayland()));
        assert_eq!(check_type("x11", "wayland-0"), Err(wayland()));
        let mut p = snapshot();
        p.insert("Type".into(), text("wayland"));
        assert_eq!(verify(p, "17", 123), Err(wayland()));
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
