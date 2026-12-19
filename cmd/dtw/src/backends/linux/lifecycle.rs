//! Deliberately partial desktop-entry discovery and argument-free application launch.
//! X11 window close is not application quit; no quit operation is provided here.
use super::*;
use std::{
    collections::BTreeMap,
    io::Read,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

struct Entry {
    name: String,
    executable: PathBuf,
}
struct Installed {
    entries: BTreeMap<String, Entry>,
    gaps: Vec<&'static str>,
}

// Absolute Exec retains canonical identity, including symlinks. Bare names
// introduce a new lookup, so neither the registration nor the resolved binary
// may be controlled by a user. Never search the caller's PATH.
fn trusted_owner(m: &std::fs::Metadata, system_only: bool) -> bool {
    m.mode() & 0o022 == 0
        && (m.uid() == 0 || (!system_only && m.uid() == unsafe { libc::geteuid() }))
}

// A root-owned sticky directory protects an existing private directory
// from replacement by other users. Never accept a loose executable or
// symlink directly in that shared directory.
fn trusted_chain(path: &Path, system_only: bool, canonical: bool) -> bool {
    let mut private_child = false;
    for part in path.ancestors() {
        let Ok(m) = std::fs::symlink_metadata(part) else {
            return false;
        };
        if m.is_symlink() {
            if canonical
                || !std::fs::metadata(part).is_ok_and(|target| trusted_owner(&target, system_only))
            {
                return false;
            }
            private_child = false;
            continue;
        }
        let protected =
            !system_only && private_child && m.is_dir() && m.uid() == 0 && m.mode() & 0o1000 != 0;
        if !trusted_owner(&m, system_only) && !protected {
            return false;
        }
        private_child =
            m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0;
    }
    true
}

fn shell_or_wrapper(name: &str) -> bool {
    matches!(
        name,
        "sh" | "bash"
            | "dash"
            | "zsh"
            | "fish"
            | "ksh"
            | "env"
            | "busybox"
            | "csh"
            | "tcsh"
            | "mksh"
            | "rbash"
            | "pwsh"
            | "nu"
            | "xonsh"
    )
}

fn resolve_executable(command: &str, system_entry: bool) -> Option<PathBuf> {
    let path = Path::new(command);
    let bare = !path.is_absolute();
    let bin = Path::new("/usr/bin");
    if shell_or_wrapper(path.file_name()?.to_str()?) {
        return None;
    }
    let candidate = if bare {
        if !system_entry || command.contains('/') || command.starts_with(['.', '-']) {
            return None;
        }
        bin.join(command)
    } else {
        path.to_owned()
    };
    // Check the original directory chain too. A link placed in a shared
    // writable directory must not choose an otherwise trusted target.
    if !bare && !trusted_chain(candidate.parent()?, false, false) {
        return None;
    }
    let executable = std::fs::canonicalize(&candidate).ok()?;
    if (bare && executable.parent() != Some(bin))
        || shell_or_wrapper(executable.file_name()?.to_str()?)
        || !trusted_chain(&executable, bare, true)
    {
        return None;
    }
    Some(executable)
}

fn desktop_entry(text: &str, system_entry: bool) -> Option<Entry> {
    let mut values = BTreeMap::new();
    let mut main = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            main = line == "[Desktop Entry]";
        } else if main && !line.is_empty() && !line.starts_with('#') {
            let (key, value) = line.split_once('=')?;
            if values.insert(key.trim(), value.trim()).is_some() {
                return None;
            }
        }
    }
    if values.get("Type") != Some(&"Application")
        || ["Hidden", "NoDisplay", "Terminal", "DBusActivatable"]
            .iter()
            .any(|key| values.get(key).is_some_and(|value| *value != "false"))
        || ["Path", "TryExec", "OnlyShowIn", "NotShowIn"]
            .iter()
            .any(|key| values.contains_key(key))
    {
        return None;
    }
    let name = values.get("Name")?;
    let exec = values.get("Exec")?;
    // No PATH lookup or shell expansion. Only omit a standalone file/URL
    // field when launching with no documents.
    let mut words = exec.split(' ');
    let command = words.next()?;
    let field = words.next();
    if (field.is_some() && !system_entry)
        || !matches!(field, None | Some("%f" | "%F" | "%u" | "%U"))
        || words.next().is_some()
        || name.is_empty()
        || name.chars().any(char::is_control)
        || name.contains('\\')
        || !command
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_-.+".contains(&b))
    {
        return None;
    }
    let executable = resolve_executable(command, system_entry)?;
    let metadata = std::fs::metadata(&executable).ok()?;
    if !metadata.is_file()
        || metadata.permissions().mode() & 0o111 == 0
        || metadata.permissions().mode() & 0o6022 != 0
    {
        return None;
    }
    let mut header = [0; 4];
    File::open(&executable).ok()?.read_exact(&mut header).ok()?;
    if header != *b"\x7fELF" {
        return None;
    }
    Some(Entry {
        name: (*name).into(),
        executable,
    })
}

fn installed(until: Instant) -> Result<Installed, Error> {
    let mut roots = Vec::new();
    if let Some(home) = std::env::var_os("XDG_DATA_HOME").filter(|p| !p.is_empty()) {
        roots.push(PathBuf::from(home));
    } else if let Some(home) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(home).join(".local/share"));
    }
    let dirs = std::env::var_os("XDG_DATA_DIRS")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    roots.extend(std::env::split_paths(&dirs));
    let mut result = Installed {
        entries: BTreeMap::new(),
        gaps: vec![],
    };
    let mut seen = std::collections::HashSet::new();
    let mut count = 0;
    for root in roots {
        check(until)?;
        if !root.is_absolute() {
            result.gaps.push("relative_xdg_data_directory");
            continue;
        }
        let directory = root.join("applications");
        let system_directory = directory == Path::new("/usr/share/applications")
            && trusted_chain(&directory, true, true);
        let files = match std::fs::read_dir(directory) {
            Ok(files) => files,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                result.gaps.push("desktop_catalog_unreadable");
                continue;
            }
        };
        for file in files {
            check(until)?;
            count += 1;
            if count > 4096 {
                result.gaps.push("desktop_catalog_scan_budget");
                return Ok(result);
            }
            let file = match file {
                Ok(file) => file,
                Err(_) => {
                    result.gaps.push("desktop_entry_unreadable");
                    continue;
                }
            };
            let path = file.path();
            if path.extension().is_none_or(|ext| ext != "desktop") {
                continue;
            }
            // First XDG directory wins, including hidden and unsupported entries.
            if !seen.insert(file.file_name()) {
                continue;
            }
            let (text, system_entry) = match OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&path)
                .and_then(|file| {
                    let m = file.metadata()?;
                    if !m.is_file() || m.len() > 65536 {
                        return Err(std::io::Error::other("unsupported desktop entry file"));
                    }
                    let mut text = String::new();
                    file.take(65537).read_to_string(&mut text)?;
                    if text.len() > 65536 {
                        return Err(std::io::Error::other("entry too large"));
                    }
                    let system_entry =
                        system_directory && trusted_owner(&m, true) && !path.is_symlink();
                    Ok((text, system_entry))
                }) {
                Ok(text) => text,
                Err(_) => {
                    result.gaps.push("desktop_entry_unreadable");
                    continue;
                }
            };
            if let Some(entry) = desktop_entry(&text, system_entry) {
                result
                    .entries
                    .entry(entry.executable.to_string_lossy().into_owned())
                    .or_insert(entry);
            }
        }
    }
    result.gaps.sort();
    result.gaps.dedup();
    Ok(result)
}

impl Store {
    fn lifecycle_running(
        &mut self,
        until: Instant,
    ) -> Result<BTreeMap<String, (String, Vec<AppInstance>)>, Error> {
        let mut apps: BTreeMap<String, (String, Vec<AppInstance>)> = BTreeMap::new();
        // Preserve the existing running catalog's best-effort treatment of
        // unprovable foreign clients; they never supply a launch confirmation.
        for window in self.clients()? {
            check(until)?;
            if let Ok(pid) = self.owner(window) {
                if let Ok(app) = process_stamp(pid) {
                    let id = app.identity.0.clone();
                    let name = id.rsplit('/').next().unwrap_or(&id).to_owned();
                    let instances = &mut apps.entry(id).or_insert((name, vec![])).1;
                    if !instances.contains(&app) {
                        instances.push(app);
                    }
                }
            }
        }
        Ok(apps)
    }
    pub(super) fn discover_apps(&mut self, until: Instant) -> Result<Value, Error> {
        let installed = installed(until)?;
        let has_installed = !installed.entries.is_empty();
        let mut apps = self.lifecycle_running(until)?;
        for (id, entry) in installed.entries {
            apps.entry(id)
                .and_modify(|(name, _)| *name = entry.name.clone())
                .or_insert((entry.name, vec![]));
        }
        let rows: Vec<_> = apps
            .into_iter()
            .map(|(id, (name, instances))| {
                let mut row = json!({"app":id,"name":name,"running":!instances.is_empty()});
                if instances.len() > 1 {
                    row["instances"] = json!(instances.len());
                }
                row
            })
            .collect();
        Ok(
            json!({"apps":rows,"coverage":{"scope":if has_installed {"restricted_desktop_entries_and_running_x11"} else {"running_x11"},"installed":has_installed,"complete":false,"locations":["xdg_applications_top_level","running_local_x11_windows"],"read_error_codes":installed.gaps,"limitations":["top-level entries only: trusted absolute ELF paths; trusted /usr/share/applications entries also support bare names within /usr/bin and one trailing %f, %F, %u or %U","running coverage requires XRes-proven local X11 windows; normal application quit is unsupported"]}}),
        )
    }
    pub(super) fn resolve_app(&mut self, r: &Value, until: Instant) -> Result<Value, Error> {
        let id = string(r, "app_id")?;
        let running = self.lifecycle_running(until)?;
        let installed = installed(until)?;
        let (name, instances) = if let Some((name, instances)) = running.get(id) {
            (
                installed
                    .entries
                    .get(id)
                    .map(|entry| entry.name.clone())
                    .unwrap_or_else(|| name.clone()),
                instances.clone(),
            )
        } else if let Some(entry) = installed.entries.get(id) {
            (entry.name.clone(), vec![])
        } else {
            return Err(Error::NativeFailure {
                code: "app_not_found".into(),
                message: "No matching running X11 application or eligible desktop entry".into(),
            });
        };
        Ok(
            json!({"app_id":id,"name":name,"apps":instances.iter().map(|app| json!({"app":app_json(app)})).collect::<Vec<_>>()}),
        )
    }
    pub(super) fn launch_app(&mut self, r: &Value, until: Instant) -> Value {
        let mut dispatched = false;
        let result = (|| {
            let _lease = Lease::acquire(until)?;
            let id = string(r, "app_id")?;
            let installed = installed(until)?;
            let entry = installed
                .entries
                .get(id)
                .ok_or(Error::UnsupportedCapability)?;
            let running = self.lifecycle_running(until)?;
            if let Some((_, apps)) = running.get(id) {
                return Ok(
                    json!({"dispatch":"not_dispatched","evidence":"confirmed","postcondition":"application_running","apps":apps.iter().map(|app|json!({"app":app_json(app)})).collect::<Vec<_>>()}),
                );
            }
            // A proven windowless instance cannot be safely reactivated by
            // this subset. Proc metadata can have our UID even when the kernel
            // denies readlink. Unreadable links provide no app identity, just
            // like windows whose ownership X11 discovery cannot prove.
            let uid = unsafe { libc::geteuid() };
            for process in std::fs::read_dir("/proc").map_err(failed)? {
                check(until)?;
                let process = process.map_err(failed)?;
                if process
                    .file_name()
                    .to_string_lossy()
                    .parse::<u32>()
                    .is_err()
                {
                    continue;
                }
                let executable_link = process.path().join("exe");
                let metadata = match std::fs::symlink_metadata(&executable_link) {
                    Ok(m) => m,
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
                        ) =>
                    {
                        continue
                    }
                    Err(e) => {
                        return Err(failed(format!(
                            "Inspecting {}: {e}",
                            executable_link.display()
                        )))
                    }
                };
                if metadata.uid() != uid {
                    continue;
                }
                match std::fs::read_link(&executable_link) {
                    Ok(path) if path == entry.executable => {
                        return Err(Error::UnsupportedCapability)
                    }
                    Ok(_) => {}
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
                        ) => {}
                    Err(e) => {
                        return Err(failed(format!(
                            "Resolving {}: {e}",
                            executable_link.display()
                        )))
                    }
                }
            }
            check(until)?;
            self.check_session()?;
            let mutation = worker::begin(until)?;
            // Spawn exactly once. The desktop application's lifetime is independent
            // of the metadata worker. Drain no pipes and reap its child on exit.
            let child = Command::new(&entry.executable)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(failed)?;
            dispatched = true;
            drop(mutation);
            let launched = process_stamp(child.id());
            std::thread::spawn(move || {
                let mut child = child;
                let _ = child.wait();
            });
            // Capture the incarnation before reaping can release this PID.
            let launched = launched?;
            if launched.identity.0 != id {
                return Err(Error::TargetChanged);
            }
            let settle = until.min(Instant::now() + Duration::from_secs(5));
            loop {
                check(until)?;
                if worker::closing() {
                    return Err(Error::Closed);
                }
                let apps: Vec<_> = self
                    .lifecycle_running(until)?
                    .remove(id)
                    .map(|(_, apps)| apps)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|app| app == &launched)
                    .collect();
                if !apps.is_empty() || Instant::now() >= settle {
                    let confirmed = !apps.is_empty();
                    return Ok(
                        json!({"dispatch":"dispatched","evidence":if confirmed {"confirmed"} else {"unverified"},"postcondition":if confirmed {Some("application_running")} else {None},"apps":apps.iter().map(|app|json!({"app":app_json(app)})).collect::<Vec<_>>()}),
                    );
                }
                std::thread::sleep(Duration::from_millis(30));
            }
        })();
        match result {
            Ok(value) => value,
            Err(error) => {
                let mut reply = error_reply(error, true);
                reply["apps"] = json!([]);
                if dispatched {
                    reply["dispatch"] = json!("unknown");
                }
                reply
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restricted_xdg_commands() {
        let parse = |exec: &str| {
            desktop_entry(
                &format!("[Desktop Entry]\nType=Application\nName=Test\nExec={exec}"),
                true,
            )
        };
        for bad in [
            "sh",
            "/bin/sh",
            "bash %U",
            "/usr/bin/bash",
            "true;id",
            "true $(id)",
            "true %F %u",
            "true %u --arg",
            "true/../true",
            "/proc/self/status",
            "env",
            "./true",
            "/etc/passwd",
            "kwrite %U %f",
            "kcalc --flag",
            "/tmp/kcalc",
            "../kwrite",
            "kwrite%U",
            "env kcalc",
            "kwrite %i",
        ] {
            assert!(parse(bad).is_none(), "{bad}");
        }
        for field in ["", " %f", " %F", " %u", " %U"] {
            let command = format!("true{field}");
            assert_eq!(
                parse(&command).unwrap().executable,
                Path::new("/usr/bin/true")
            );
            let text = format!("[Desktop Entry]\nType=Application\nName=Test\nExec={command}");
            assert!(desktop_entry(&text, false).is_none());
        }
        for command in ["kcalc", "kwrite %U", "ark %U", "/usr/bin/true %F"] {
            let path = PathBuf::from("/usr/bin").join(command.split(' ').next().unwrap());
            if path.exists() {
                assert_eq!(parse(command).unwrap().executable, path);
            }
        }
    }

    #[test]
    fn private_directory_under_sticky_tmp_preserves_absolute_exec() {
        use std::os::unix::fs::DirBuilderExt;
        let dir = Path::new("/tmp").join(format!("dtw-private-{}", uuid::Uuid::new_v4()));
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let binary = dir.join("fixture");
        std::fs::copy("/usr/bin/true", &binary).unwrap();
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName=Fixture\nExec={}",
            binary.display()
        );
        let result = desktop_entry(&entry, false);
        std::fs::remove_file(&binary).unwrap();
        std::fs::remove_dir(dir).unwrap();
        assert_eq!(result.unwrap().executable, binary);
    }

    #[test]
    fn writable_directory_cannot_select_a_trusted_binary() {
        let dir = std::env::temp_dir().join(format!("dtw-xdg-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let alias = dir.join("calculator");
        std::os::unix::fs::symlink("/usr/bin/true", &alias).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o770)).unwrap();
        let result = resolve_executable(alias.to_str().unwrap(), false);
        std::fs::remove_file(alias).unwrap();
        std::fs::remove_dir(dir).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn rejects_command_parsing_and_non_application_entries() {
        let executable = std::fs::read_link("/proc/self/exe").unwrap();
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName=Fixture\nExec={}\n",
            executable.display()
        );
        assert_eq!(desktop_entry(&entry, false).unwrap().executable, executable);
        let alias = entry.replace(executable.to_str().unwrap(), "/bin/true");
        assert_eq!(
            desktop_entry(&alias, false).unwrap().executable,
            std::fs::canonicalize("/bin/true").unwrap()
        );
        for suffix in [
            " --flag",
            " %U",
            " %U --flag",
            ";touch",
            "\\ argument",
            "\"",
            "\nTerminal=true",
            "\nHidden=true",
            "\nDBusActivatable=true",
            "\nPath=/tmp",
            "\nExec=/bin/true",
        ] {
            assert!(
                desktop_entry(&(entry.trim_end().to_owned() + suffix), false).is_none(),
                "{suffix}"
            );
        }
        assert!(desktop_entry(
            "[Desktop Entry]\nType=Link\nName=Fixture\nExec=/bin/true",
            false
        )
        .is_none());
    }
}
