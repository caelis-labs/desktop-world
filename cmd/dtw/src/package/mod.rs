//! Installer-owned immutable packages and per-host pins. No desktop tool surface.
mod files;
mod setup;
mod setup_host;
use files::*;
use serde_json::{json, Value};
pub use setup::{run as run_setup, wants_help as setup_wants_help};
use std::{
    collections::HashSet,
    fs::{self, File},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug)]
pub struct PackageError {
    pub message: String,
    os_error: Option<i32>,
    pub details: Option<Box<Value>>,
}
impl From<String> for PackageError {
    fn from(message: String) -> Self {
        Self {
            message,
            os_error: None,
            details: None,
        }
    }
}
impl From<&str> for PackageError {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}
impl PackageError {
    fn context(mut self, phase: &str, command: &str, store: &Path, source: Option<&str>) -> Self {
        let mut details = json!({"phase":phase,"command":command,"store":store.to_string_lossy()});
        if let Some(code) = self.os_error {
            details["os_error"] = json!(code);
        }
        if let Ok(executable) = std::env::current_exe() {
            details["executable"] = json!(executable.to_string_lossy());
        }
        if let Some(source) = source {
            details["source"] = json!(source);
        }
        self.details = Some(Box::new(details));
        self
    }
}

const SCHEMA: u64 = 1;
const PACKAGE_RETENTION_DAYS: u64 = 7;
const SECONDS_PER_DAY: u64 = 86400;
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn identifier(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 96
        || value.starts_with('.')
        || !value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b))
        || reserved_name(value)
    {
        return Err("Invalid host/profile identifier".into());
    }
    Ok(())
}
fn package_id(id: &str) -> Result<()> {
    if id.len() != 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Err("Invalid package identity".into())
    } else {
        Ok(())
    }
}
fn lock(path: &Path) -> Result<File> {
    let file = open_lock_file(path)?;
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < until => {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(io_error(error)),
            Err(std::fs::TryLockError::WouldBlock) => return Err("Package store busy".into()),
        }
    }
}
pub fn default_store() -> Result<PathBuf> {
    #[cfg(windows)]
    let root = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|p| p.join("DesktopWorld"));
    #[cfg(target_os = "macos")]
    let root = std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|p| p.join("Library/Application Support/DesktopWorld"));
    #[cfg(not(any(windows, target_os = "macos")))]
    let root = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|p| p.join(".local/share"))
        })
        .map(|p| p.join("desktop-world"));
    root.ok_or_else(|| "No default per-user package store; provide --store".into())
}
struct Store {
    root: PathBuf,
    _lock: File,
}
impl Store {
    fn open(root: &Path) -> Result<Self> {
        if !root.is_absolute() || root.parent().is_none() {
            return Err("Store must be an absolute dedicated directory".into());
        }
        if root.exists() {
            regular(root, true)?;
        } else {
            fs::create_dir_all(root).map_err(io_error)?;
        }
        let root = fs::canonicalize(root).map_err(io_error)?;
        if !root.join("STORE.json").exists() {
            // Claim only a new/empty directory; never adopt arbitrary user data.
            if fs::read_dir(&root).map_err(io_error)?.next().is_some() {
                return Err("Directory is not a managed DTW store".into());
            }
            write(
                &root.join("STORE.json"),
                &json!({"schema":SCHEMA,"kind":"dtw-package-store"}),
            )?;
        }
        regular(&root.join("STORE.json"), false)?;
        if json(&root.join("STORE.json"))? != json!({"schema":SCHEMA,"kind":"dtw-package-store"}) {
            return Err("Invalid store ownership".into());
        }
        let guard = lock(&root.join("store.lock"))?;
        for name in ["packages", "hosts", "leases", "staging", "trash"] {
            let p = root.join(name);
            if !p.exists() {
                fs::create_dir(&p).map_err(io_error)?;
            }
            regular(&p, true)?;
        }
        Ok(Self { root, _lock: guard })
    }
    fn package(&self, id: &str) -> Result<PathBuf> {
        package_id(id)?;
        let p = self.root.join("packages").join(id);
        regular(&p, true)?;
        regular(&p.join("PACKAGE.json"), false)?;
        let record = json(&p.join("PACKAGE.json"))?;
        if record["id"] != id || record["schema"] != SCHEMA {
            return Err("Managed package identity mismatch".into());
        }
        regular(&p.join("payload"), true)?;
        Ok(p)
    }
    fn recipe(&self, id: &str) -> Result<Value> {
        let p = self.package(id)?.join("payload");
        let verified = verify(&p)?;
        if verified.id != id {
            return Err("Managed package has changed".into());
        }
        let binary = p.join(verified.build["binary"]["path"].as_str().unwrap());
        Ok(
            json!({"package_id":id,"version":verified.build["version"],"target":verified.build["target"],"package_path":text(&p)?,"executable":text(&binary)?,"args":["mcp"],"skills_path":text(&p.join("skills"))?,"cordis_url":file_url(&p.join("cordis/index.mjs"))?,"agy_source":text(&p)?,"requires_fresh_host_context":true}),
        )
    }
    fn host(&self, name: &str) -> Result<PathBuf> {
        identifier(name)?;
        Ok(self.root.join("hosts").join(format!("{name}.json")))
    }
    fn lock_profile(&self, profile: &str) -> Result<File> {
        identifier(profile)?;
        let file = open_lock_file(&self.root.join("hosts").join(format!("{profile}.lock")))?;
        // The holder may reacquire the store lock after running the host adapter.
        file.try_lock().map_err(|error| match error {
            std::fs::TryLockError::Error(error) => io_error(error),
            std::fs::TryLockError::WouldBlock => {
                "Host profile is busy; retry after setup finishes".into()
            }
        })?;
        Ok(file)
    }
    fn lease(&self, id: &str) -> Result<File> {
        let lease_path = self.root.join("leases").join(format!("{id}.lock"));
        let lease = open_lock_file(&lease_path)?;
        lease.try_lock_shared().map_err(|error| match error {
            std::fs::TryLockError::Error(error) => io_error(error),
            std::fs::TryLockError::WouldBlock => "Package runtime lease is busy".into(),
        })?;
        Ok(lease)
    }
    fn read_host(&self, name: &str) -> Result<Option<Value>> {
        let path = self.host(name)?;
        match fs::symlink_metadata(&path) {
            Ok(_) => read_binding(&path, name).map(Some),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(io_error(error)),
        }
    }
    fn update_host(&self, name: &str, value: &Value) -> Result<()> {
        let path = self.host(name)?;
        let temporary = self
            .root
            .join("staging")
            .join(format!("binding-{}.json", uuid::Uuid::new_v4()));
        write(&temporary, value)?;
        if path.exists() {
            regular(&path, false)?;
        }
        // Rust rename replaces a regular destination on both platforms. No old
        // file is removed first; an open Windows handle can refuse the swap.
        match fs::rename(&temporary, &path) {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = fs::remove_file(&temporary);
                Err(io_error(error))
            }
        }
    }

    fn bindings(&self) -> Result<Vec<Value>> {
        let mut rows = Vec::new();
        for entry in fs::read_dir(self.root.join("hosts")).map_err(io_error)? {
            let p = entry.map_err(io_error)?.path();
            if p.extension().is_some_and(|v| v == "json") {
                let name = p
                    .file_stem()
                    .and_then(|v| v.to_str())
                    .ok_or("Invalid host name")?;
                identifier(name)?;
                rows.push(read_binding(&p, name)?);
            }
        }
        Ok(rows)
    }
    fn import(&self, source: &Path) -> Result<Value> {
        let source = fs::canonicalize(source).map_err(io_error)?;
        let verified = verify(&source)?;
        let install = self.import_verified(&source, &verified)?;
        // Standalone import and bind run under separate store locks.
        open_lock_file(&self.import_hold(&verified.id))?
            .set_modified(SystemTime::now())
            .map_err(io_error)?;
        Ok(install)
    }
    fn import_verified(&self, source: &Path, verified: &Verified) -> Result<Value> {
        let id = &verified.id;
        let destination = self.root.join("packages").join(id);
        if !destination.exists() {
            let stage = self
                .root
                .join("staging")
                .join(uuid::Uuid::new_v4().to_string());
            fs::create_dir(&stage).map_err(io_error)?;
            write(
                &stage.join("STAGE.json"),
                &json!({"kind":"dtw-owned-stage","created_at":now(),"id":id}),
            )?;
            let copied = copy(source, &stage.join("payload"), verified);
            if let Err(error) = copied {
                let _ = fs::remove_dir_all(&stage);
                return Err(error);
            }
            write(
                &stage.join("PACKAGE.json"),
                &json!({"schema":SCHEMA,"id":id,"imported_at":now(),"version":verified.build["version"],"target":verified.build["target"]}),
            )?;
            fs::rename(&stage, &destination).map_err(io_error)?;
        }
        self.recipe(id)
    }
    fn bind(&self, name: &str, id: &str) -> Result<Value> {
        let _profile = self.lock_profile(name)?;
        let recipe = self.recipe(id)?;
        let mut row = self.read_host(name)?.unwrap_or_else(|| empty_binding(name));
        queue_current_backups(&mut row)?;
        if row["setup_backups"]["package_id"] != id {
            row.as_object_mut().unwrap().remove("setup_backups");
        }
        row["pending"] = json!(id);
        row.as_object_mut().unwrap().remove("setup_pending");
        row.as_object_mut().unwrap().remove("setup_config_path");
        row.as_object_mut().unwrap().remove("setup_registration");
        row["updated_at"] = json!(now());
        self.update_host(name, &row)?;
        self.release_import(id);
        Ok(
            json!({"binding":row,"install":recipe,"next":"Drain this host's old connections/contexts, configure this complete package, reconnect and verify actual tools/Skill; then activate this host pin. Other hosts stay pinned."}),
        )
    }
    fn activate(&self, name: &str) -> Result<Value> {
        let _profile = self.lock_profile(name)?;
        let row = self.read_host(name)?.ok_or("No pending host binding")?;
        let id = row["pending"].as_str().ok_or("No pending host binding")?;
        self.recipe(id)?;
        let binding = self.promote_pending(name, row)?;
        Ok(json!({"binding":binding,"collection":self.collect(PACKAGE_RETENTION_DAYS)}))
    }
    fn promote_pending(&self, name: &str, mut row: Value) -> Result<Value> {
        queue_current_backups(&mut row)?;
        let id = row["pending"].take();
        let fields = row.as_object_mut().unwrap();
        fields.remove("setup_pending");
        fields.remove("setup_config_path");
        fields.remove("setup_registration");
        fields.remove("rollback");
        row["current"] = id;
        queue_current_backups(&mut row)?;
        row["updated_at"] = json!(now());
        self.update_host(name, &row)?;
        Ok(row)
    }
    fn import_hold(&self, id: &str) -> PathBuf {
        self.root.join("leases").join(format!("{id}.import"))
    }
    fn release_import(&self, id: &str) {
        let _ = fs::remove_file(self.import_hold(id));
    }
    fn import_is_held(&self, id: &str) -> Result<bool> {
        match fs::symlink_metadata(self.import_hold(id)) {
            Ok(metadata) if metadata.is_file() && !linked(&metadata) => {
                let elapsed = metadata
                    .modified()
                    .map_err(io_error)?
                    .elapsed()
                    .unwrap_or_default();
                Ok(elapsed.as_secs() < PACKAGE_RETENTION_DAYS * SECONDS_PER_DAY)
            }
            Ok(_) => Err("Invalid package import hold".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(io_error(error)),
        }
    }
    fn collect(&self, days: u64) -> Value {
        self.gc(true, days)
            .unwrap_or_else(|error| json!({"error":error.message}))
    }
    fn gc(&self, apply: bool, days: u64) -> Result<Value> {
        let retention = days.saturating_mul(SECONDS_PER_DAY);
        let bindings = self.bindings()?;
        let pins: HashSet<String> = bindings
            .iter()
            .flat_map(|r| {
                ["current", "pending"]
                    .into_iter()
                    .filter_map(move |k| r[k].as_str().map(str::to_owned))
            })
            .collect();
        let mut rows = Vec::new();
        let mut temporary = Vec::new();
        for area in ["staging", "trash"] {
            for item in fs::read_dir(self.root.join(area)).map_err(io_error)? {
                let path = item.map_err(io_error)?.path();
                match collect_temporary_entry(area, &path, apply, retention) {
                    Ok(Some(entry)) => temporary.push(entry),
                    Ok(None) => {}
                    Err(error) => temporary.push(json!({
                        "path":path.to_string_lossy(),"action":"blocked","error":error.message,
                    })),
                }
            }
        }
        for entry in fs::read_dir(self.root.join("packages")).map_err(io_error)? {
            let entry = entry.map_err(io_error)?;
            let id = entry
                .file_name()
                .into_string()
                .map_err(|_| "Invalid managed directory name")?;
            let directory = self.package(&id)?;
            let record = json(&directory.join("PACKAGE.json"))?;
            let age = now().saturating_sub(
                record["imported_at"]
                    .as_u64()
                    .ok_or("Missing import time")?,
            );
            let lease_path = self.root.join("leases").join(format!("{id}.lock"));
            let lease = open_lock_file(&lease_path)?;
            let mut removal_error = None;
            let reason = if pins.contains(&id) {
                Some("host_pin")
            } else if age < retention {
                Some("retention")
            } else {
                match lease.try_lock() {
                    Ok(()) if days == 0 => match self.import_is_held(&id) {
                        Ok(true) => Some("unbound_import"),
                        Ok(false) => None,
                        Err(error) => {
                            removal_error = Some(error);
                            None
                        }
                    },
                    Ok(()) => None,
                    Err(std::fs::TryLockError::WouldBlock) => Some("running"),
                    Err(std::fs::TryLockError::Error(e)) => return Err(io_error(e)),
                }
            };
            if reason.is_none() && removal_error.is_none() && apply {
                let trash = self.root.join("trash").join(&id);
                // A rename failure (including a Windows executable still in use)
                // preserves the package and reports it; never kill a consumer.
                removal_error = fs::rename(&directory, &trash)
                    .map_err(io_error)
                    .and_then(|_| remove_owned_tree(&trash))
                    .err();
            }
            drop(lease);
            if reason.is_none() && apply && removal_error.is_none() {
                let _ = fs::remove_file(&lease_path);
                self.release_import(&id);
            }
            rows.push(json!({"package_id":id,"retained_by":reason,"action":if removal_error.is_some(){"blocked"}else if reason.is_some(){"keep"}else if apply{"removed"}else{"would_remove"},"error":removal_error.map(|error| error.message)}));
        }
        Ok(
            json!({"apply":apply,"packages":rows,"temporary":temporary,"scope":"managed package store only; unmanaged installations and Core bundles are untouched"}),
        )
    }
}

fn collect_temporary_entry(
    area: &str,
    path: &Path,
    apply: bool,
    retention: u64,
) -> Result<Option<Value>> {
    use std::io::ErrorKind;

    let metadata = fs::symlink_metadata(path).map_err(io_error)?;
    if linked(&metadata) {
        return Err("Managed temporary entry became a link".into());
    }
    let elapsed = metadata
        .modified()
        .map_err(io_error)?
        .elapsed()
        .unwrap_or_default();
    if elapsed.as_secs() < retention {
        return Ok(None);
    }
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return Ok(None);
    };
    if metadata.is_file() {
        let binding_stage = name
            .strip_prefix("binding-")
            .and_then(|name| name.strip_suffix(".json"))
            .is_some_and(|name| uuid::Uuid::parse_str(name).is_ok());
        if area != "staging" || !binding_stage {
            return Ok(None);
        }
        if apply {
            fs::remove_file(path).map_err(io_error)?;
        }
    } else if metadata.is_dir() {
        let staging = area == "staging";
        let marker = if staging && uuid::Uuid::parse_str(name).is_ok() {
            path.join("STAGE.json")
        } else if !staging && package_id(name).is_ok() {
            path.join("PACKAGE.json")
        } else {
            return Ok(None);
        };
        match fs::symlink_metadata(&marker) {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io_error(error)),
        }
        let record = json(&marker)?;
        let owned = if staging {
            record["kind"] == "dtw-owned-stage"
                && record["id"]
                    .as_str()
                    .is_some_and(|id| package_id(id).is_ok())
        } else {
            record["schema"] == SCHEMA && record["id"] == name
        };
        if !owned {
            return Err("Invalid temporary package ownership marker".into());
        }
        if apply {
            remove_owned_tree(path)?;
        }
    } else {
        return Ok(None);
    }
    Ok(Some(json!({
        "path":text(path)?,"action":if apply {"removed"} else {"would_remove"},"error":null,
    })))
}

// Move receipts for a committed package out of the pending selection before
// another upgrade can replace it. The binding write commits both together.
fn queue_current_backups(row: &mut Value) -> Result<bool> {
    let backups = &row["setup_backups"];
    if backups["package_id"].as_str().is_none()
        || backups["package_id"] != row["current"]
        || backups["package_id"] == row["pending"]
    {
        return Ok(false);
    }
    let items = backups["items"]
        .as_array()
        .ok_or("Invalid setup backup record")?
        .clone();
    let queue = &mut row["setup_cleanup"];
    if queue.is_null() {
        *queue = json!([]);
    }
    queue
        .as_array_mut()
        .ok_or("Invalid setup cleanup record")?
        .extend(items);
    row.as_object_mut().unwrap().remove("setup_backups");
    Ok(true)
}

fn empty_binding(profile: &str) -> Value {
    json!({"host":profile,"current":null})
}

fn read_binding(path: &Path, profile: &str) -> Result<Value> {
    let row = json(path)?;
    if row["host"] != profile {
        return Err("Host binding identity mismatch".into());
    }
    for key in ["current", "pending"] {
        if !row[key].is_null() {
            package_id(row[key].as_str().ok_or("Invalid host package pin")?)?;
        }
    }
    Ok(row)
}

/// Every managed process holds a shared lifetime lease; GC takes it exclusively.
/// Workers protect themselves even if their supervisor exits unexpectedly.
pub fn runtime_lease() -> Result<Option<File>> {
    let executable =
        fs::canonicalize(std::env::current_exe().map_err(io_error)?).map_err(io_error)?;
    let Some(payload) = executable.parent().and_then(Path::parent) else {
        return Ok(None);
    };
    let Some(package) = payload.parent() else {
        return Ok(None);
    };
    if payload.file_name() != Some(std::ffi::OsStr::new("payload"))
        || !package.join("PACKAGE.json").is_file()
    {
        return Ok(None);
    }
    let id = package
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or("Invalid managed package path")?;
    package_id(id)?;
    let root = package
        .parent()
        .and_then(Path::parent)
        .ok_or("Invalid managed store path")?;
    let store = Store::open(root)?;
    let expected = store.package(id)?.join("payload").join(if cfg!(windows) {
        "bin/dtw.exe"
    } else {
        "bin/dtw"
    });
    if expected != executable {
        return Err("Managed executable path mismatch".into());
    }
    Ok(Some(store.lease(id)?))
}

const USAGE: &str = "Usage: dtw package import <verified-directory> | bind <host-profile> <package-id> | activate <host-profile> | unbind <host-profile> | status | gc [--apply] [--store <absolute-directory>] | --help";

fn store_option(args: &mut Vec<String>) -> Result<Option<PathBuf>> {
    if let Some(i) = args.iter().position(|a| a == "--store") {
        if i + 1 >= args.len() {
            return Err("--store requires an absolute path".into());
        }
        let p = PathBuf::from(args.remove(i + 1));
        args.remove(i);
        if !p.is_absolute() || p.parent().is_none() {
            return Err("Store must be an absolute dedicated directory".into());
        }
        if args.iter().any(|arg| arg == "--store") {
            return Err("--store can only be specified once".into());
        }
        Ok(Some(p))
    } else {
        Ok(None)
    }
}

pub fn run(args: &[String]) -> Result<Value> {
    let mut args = args.to_vec();
    let store = store_option(&mut args)?;
    let parts: Vec<_> = args.iter().map(String::as_str).collect();
    // Validate syntax and identifiers before resolving or touching the store.
    // Help stays machine-readable, like every successful package command.
    match parts.as_slice() {
        [] | ["--help" | "-h"] => {
            return Ok(
                json!({"usage": USAGE, "manager_version": env!("CARGO_PKG_VERSION"), "store_schema": SCHEMA}),
            );
        }
        ["import", source] if !source.is_empty() && !source.starts_with('-') => {}
        ["bind", host, id] => {
            identifier(host)?;
            package_id(id)?;
        }
        ["activate" | "unbind", host] => identifier(host)?,
        ["status"] | ["gc"] | ["gc", "--apply"] => {}
        _ => return Err(USAGE.into()),
    }
    let root = match store {
        Some(path) => path,
        None => default_store()?,
    };
    let command = parts[0];
    let source = (command == "import").then(|| parts[1]);
    let store = Store::open(&root).map_err(|e| e.context("open_store", command, &root, source))?;
    let result: Result<Value> = (|| match parts.as_slice() {
        ["import", source] => store.import(Path::new(source)),
        ["bind", host, id] => store.bind(host, id),
        ["activate", host] => store.activate(host),
        ["unbind", host] => {
            let _profile = store.lock_profile(host)?;
            let p = store.host(host)?;
            if p.exists() {
                regular(&p, false)?;
                fs::remove_file(p).map_err(io_error)?;
            }
            Ok(json!({"host":host,"unbound":true}))
        }
        ["status"] => {
            let mut packages = Vec::new();
            for entry in fs::read_dir(store.root.join("packages")).map_err(io_error)? {
                let id = entry
                    .map_err(io_error)?
                    .file_name()
                    .into_string()
                    .map_err(|_| "Invalid package name")?;
                packages.push(store.recipe(&id)?);
            }
            Ok(json!({"store":text(&store.root)?,"bindings":store.bindings()?,"packages":packages}))
        }
        ["gc"] => store.gc(false, PACKAGE_RETENTION_DAYS),
        ["gc", "--apply"] => store.gc(true, PACKAGE_RETENTION_DAYS),
        _ => unreachable!("package arguments validated before opening the store"),
    })();
    result
        .map_err(|e| e.context("run_command", command, &root, source))
        .map(|mut value| {
            value["manager_version"] = json!(env!("CARGO_PKG_VERSION"));
            value["store_schema"] = json!(SCHEMA);
            value
        })
}

#[cfg(test)]
mod tests;
