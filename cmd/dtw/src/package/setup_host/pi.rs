use super::{
    action, cli::HostCli, home, host_action, manual_registration, shell_path, variable_set,
    verify_live, Mode,
};
use serde_json::{json, Value};
use std::{env, fs, io, path::Path};

const PACKAGE_NAME: &str = "@caelis-labs/desktop-world";
const REVIEW: &str = "Inspect this project's and your personal Pi packages, then register only this managed DTW package through Pi's package manager. See docs/install-pi.md.";
const VERIFY: &str = "Verify the live DTW tools and matching bundled Skill in the intended Pi session. If it still uses the prior package, use /reload once or start a new session.";
const RELOAD: &str = "Use /reload once in the intended Pi session or start a new session, then verify the live DTW tools and matching bundled Skill.";

pub(super) fn register(package: &Path, previous: Option<&Path>, mode: Mode) -> Value {
    if !supports_pi(package) {
        return action("Select a verified DTW package that includes the native Pi extension and matching bundled Skill, then rerun setup.");
    }
    if variable_set("PI_CODING_AGENT_DIR") {
        return manual_registration(action(REVIEW));
    }
    let Some(home) = home().and_then(|path| fs::canonicalize(path).ok()) else {
        return action(REVIEW);
    };
    let Some(cwd) = env::current_dir()
        .ok()
        .and_then(|path| fs::canonicalize(path).ok())
    else {
        return action(REVIEW);
    };
    let Some(cli) = HostCli::find("pi") else {
        return action(
            "Put the installed Pi CLI on an absolute PATH outside the workspace, then rerun setup.",
        );
    };
    pi(package, previous, &home, &cwd, mode, |args| cli.run(args))
}

fn supports_pi(package: &Path) -> bool {
    use super::super::files::{json, regular};
    let Ok(manifest) = json(&package.join("package.json")) else {
        return false;
    };
    manifest["name"] == PACKAGE_NAME
        && manifest["keywords"] == serde_json::json!(["pi-package"])
        && manifest["pi"]
            == serde_json::json!({"extensions":["./pi/index.mjs"],"skills":["./skills/dtw"]})
        && regular(&package.join("pi/index.mjs"), false).is_ok()
        && regular(&package.join("skills/dtw/SKILL.md"), false).is_ok()
}

fn pi(
    package: &Path,
    previous: Option<&Path>,
    home: &Path,
    cwd: &Path,
    mode: Mode,
    run: impl Fn(&[&str]) -> Option<Vec<u8>>,
) -> Value {
    if !scope_clear(home, cwd) {
        return manual_registration(host_action("pi_scope", "review_registration", REVIEW));
    }
    let status = || personal_status(home, package, previous);
    let Some(first) = status() else {
        return manual_registration(host_action(
            "pi_registration_conflict",
            "review_registration",
            REVIEW,
        ));
    };
    let Some(version) = run(&["--version"]) else {
        return host_action("pi_cli_unavailable", "check_host_access", "Check Pi CLI access, including its user settings and lock files, before retrying setup.");
    };
    if !std::str::from_utf8(&version).is_ok_and(|version| version.trim() == "1.5.2") {
        return manual_registration(action("Confirm the installed Pi version and package scope, then follow the native Pi installation in docs/install-pi.md."));
    }
    if first == Registration::Exact {
        return record_settings(home, verify_live(VERIFY));
    }
    if matches!(first, Registration::Previous(_)) && mode != Mode::Current {
        if let Some(previous) = previous {
            #[cfg(unix)]
            return replace_personal_package(home, cwd, package, previous).unwrap_or_else(|reason| {
                if reason == "pi_settings_busy" {
                    host_action(reason, "wait_for_settings", "Wait for Pi's settings operation to finish, then resume this receipt. If Pi was interrupted, reopen it so Pi can recover its settings lock.")
                } else {
                    host_action(reason, "review_registration", "Pi's settings changed or could not be safely updated. Check access and the intended package registration before recovering this receipt.")
                }
            });
            #[cfg(not(unix))]
            return host_action("pi_replace_required", "replace_registration", &format!("Using Pi's package manager, replace the verified DTW package at {} with {}. Use /reload once or start a new session, then verify.", shell_path(previous), shell_path(package)));
        }
    }
    if mode == Mode::Resume && first == Registration::Absent {
        return finish_pi_install(package);
    }
    if mode != Mode::New || !scope_clear(home, cwd) || status() != Some(Registration::Absent) {
        return action(REVIEW);
    }
    let Some(source) = package.to_str() else {
        return action(REVIEW);
    };
    let _ = run(&["install", source]);
    if status() == Some(Registration::Exact) {
        record_settings(home, reload())
    } else {
        finish_pi_install(package)
    }
}

fn record_settings(home: &Path, result: Value) -> Value {
    #[cfg(unix)]
    {
        let mut result = result;
        if let Some(path) = home.join(".pi/agent/settings.json").to_str() {
            result["config_path"] = json!(path);
        }
        result
    }
    #[cfg(not(unix))]
    {
        let _ = home;
        result
    }
}

fn reload() -> Value {
    json!({"state":"verify","next_action":"reload_host","next":RELOAD})
}

fn scope_clear(home: &Path, cwd: &Path) -> bool {
    missing(&home.join(".pi/settings.json"))
        && cwd.ancestors().take_while(|dir| *dir != home).all(|dir| {
            missing(&dir.join(".pi")) && !has_standalone_skill(&dir.join(".agents/skills"))
        })
}

fn finish_pi_install(package: &Path) -> Value {
    host_action("pi_install_uncertain", "check_registration", &format!("Wait for any prior Pi install to finish before running another command. Check `pi list` in the intended scope. If it confirms this managed DTW package is still absent and no other DTW registration exists, run `pi install {}` once. Run setup resume to reconcile the registration, then verify the live connection before confirming.", shell_path(package)))
}

#[derive(Debug, PartialEq, Eq)]
enum Registration {
    Absent,
    Exact,
    Previous(usize),
}

fn personal_status(home: &Path, package: &Path, previous: Option<&Path>) -> Option<Registration> {
    use super::super::files::{json, regular};
    let root = home.join(".pi/agent");
    for dir in [home.join(".pi"), root.clone()] {
        if !missing(&dir) {
            regular(&dir, true).ok()?;
        }
    }
    let settings_path = root.join("settings.json");
    let settings = if missing(&settings_path) {
        json!({})
    } else {
        json(&settings_path).ok()?
    };
    registration(home, package, previous, &settings)
}

fn registration(
    home: &Path,
    package: &Path,
    previous: Option<&Path>,
    settings: &Value,
) -> Option<Registration> {
    use super::super::files::{json, regular};
    let root = home.join(".pi/agent");
    let selected = fs::canonicalize(package).ok()?;
    let prior = previous.and_then(|path| fs::canonicalize(path).ok());
    let settings = settings.as_object()?;
    // Explicit discovery roots can add a competing MCP adapter or standalone Skill.
    for key in ["extensions", "skills"] {
        if settings
            .get(key)
            .is_some_and(|entry| entry.as_array().is_none_or(|list| !list.is_empty()))
        {
            return None;
        }
    }
    let extensions = root.join("extensions");
    if !missing(&extensions) {
        regular(&extensions, true).ok()?;
        if fs::read_dir(&extensions).ok()?.next().is_some() {
            return None;
        }
    }
    if has_standalone_skill(&root.join("skills"))
        || has_standalone_skill(&home.join(".agents/skills"))
    {
        return None;
    }
    let mcp_path = root.join("mcp.json");
    if !missing(&mcp_path) {
        let config = json(&mcp_path).ok()?;
        if config.get("mcpServers").is_some_and(|servers| {
            servers.as_object().is_none_or(|servers| {
                ["desktop-world", "desktop_world", "dtw"]
                    .iter()
                    .any(|name| servers.contains_key(*name))
            })
        }) || !config.is_object()
        {
            return None;
        }
    }
    let mut found = Registration::Absent;
    if let Some(packages) = settings.get("packages") {
        for (index, entry) in packages.as_array()?.iter().enumerate() {
            let source = entry.as_str()?;
            if let Some(npm) = source.strip_prefix("npm:") {
                // Any recognizable DTW registry name needs operator review.
                let npm = npm.to_ascii_lowercase();
                if npm.contains("desktop-world") || npm.contains("dtw") {
                    return None;
                }
                continue;
            }
            let path = Path::new(source);
            // Pi stores local sources relative to its settings directory and
            // need not preserve a leading `./`. Opaque Git/URL sources remain manual.
            if source.is_empty()
                || source.trim() != source
                || (!path.is_absolute() && source.contains([':', '~', '@']))
            {
                return None;
            }
            let registered = fs::canonicalize(root.join(path)).ok()?;
            if registered == selected || prior.as_ref() == Some(&registered) {
                if found != Registration::Absent {
                    return None;
                }
                found = if registered == selected {
                    Registration::Exact
                } else {
                    Registration::Previous(index)
                };
            } else {
                let manifest = json(&registered.join("package.json")).ok()?;
                let name = manifest["name"].as_str()?;
                if matches!(name, PACKAGE_NAME | "desktop-world" | "dtw") {
                    return None;
                }
            }
        }
    }
    Some(found)
}

#[cfg(unix)]
fn replace_personal_package(
    home: &Path,
    cwd: &Path,
    package: &Path,
    previous: &Path,
) -> Result<Value, &'static str> {
    use super::{
        backup,
        config::{read_config, same_config, write_new, JsoncSpans},
    };
    use std::os::unix::fs::MetadataExt;

    const CHANGED: &str = "pi_settings_changed";
    const WRITE_FAILED: &str = "pi_settings_write_failed";
    let root = home.join(".pi/agent");
    let path = root.join("settings.json");
    let uid = owned_settings_directories(home).ok_or(WRITE_FAILED)?;
    let (original, metadata) = read_config(&path, uid).ok_or(WRITE_FAILED)?;
    let settings = serde_json::from_str(&original).map_err(|_| CHANGED)?;
    let Some(Registration::Previous(index)) =
        registration(home, package, Some(previous), &settings)
    else {
        return Err(CHANGED);
    };
    let spans = JsoncSpans::new(&original).ok_or(CHANGED)?;
    let fields = spans.fields(0).ok_or(CHANGED)?;
    let packages = spans
        .elements(*fields.get("packages").ok_or(CHANGED)?)
        .ok_or(CHANGED)?;
    let entry = *packages.get(index).ok_or(CHANGED)?;
    let (range, value) = spans.replace(entry, package.to_str().ok_or(CHANGED)?);
    let mut updated = original.clone();
    updated.replace_range(range, &value);

    // Pi 1.5.2 uses proper-lockfile with realpath:false for settings.json.
    // Acquire its mkdir lock without taking over a lock left by another process.
    let lock = SettingsLock::take(&root.join("settings.json.lock"))?;
    if !scope_clear(home, cwd) || !same_config(&path, uid, &original, &metadata) {
        return Err(CHANGED);
    }
    let id = uuid::Uuid::new_v4();
    let temporary = root.join(format!(".settings.json.dtw-{id}.tmp"));
    let backup = root.join(format!("settings.json.dtw-{id}.bak"));
    write_new(&temporary, &updated, metadata.mode() & 0o600).map_err(|_| WRITE_FAILED)?;
    let result = (|| {
        write_new(&backup, &original, 0o600).map_err(|_| WRITE_FAILED)?;
        if !scope_clear(home, cwd)
            || !same_config(&path, uid, &original, &metadata)
            || !lock.fresh()
        {
            let _ = fs::remove_file(&backup);
            return Err(CHANGED);
        }
        if fs::rename(&temporary, &path).is_err() {
            let _ = fs::remove_file(&backup);
            return Err(WRITE_FAILED);
        }
        Ok(backup::with_proof(
            record_settings(home, reload()),
            &backup,
            &backup::config_hash(&original),
        ))
    })();
    let _ = fs::remove_file(&temporary);
    result
}

#[cfg(unix)]
fn owned_settings_directories(home: &Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    let uid = unsafe { libc::geteuid() };
    for directory in [home.join(".pi"), home.join(".pi/agent")] {
        let metadata = fs::symlink_metadata(directory).ok()?;
        if !metadata.is_dir() || metadata.uid() != uid || metadata.mode() & 0o022 != 0 {
            return None;
        }
    }
    Some(uid)
}

#[cfg(unix)]
pub(super) fn check_registration(
    registered: &Value,
    workspace: &Path,
    install: &Value,
) -> Option<SettingsLock> {
    if variable_set("PI_CODING_AGENT_DIR") {
        return None;
    }
    let home = home()?.canonicalize().ok()?;
    check_settings(
        &home,
        workspace,
        Path::new(registered.as_str()?),
        super::package_path(install).ok()?,
    )
}

#[cfg(unix)]
fn check_settings(home: &Path, cwd: &Path, path: &Path, package: &Path) -> Option<SettingsLock> {
    use super::config::{read_config, JsoncSpans};
    if path != home.join(".pi/agent/settings.json") || !scope_clear(home, cwd) {
        return None;
    }
    let uid = owned_settings_directories(home)?;
    let lock = SettingsLock::take(&path.with_extension("json.lock")).ok()?;
    let (text, _) = read_config(path, uid)?;
    let settings = serde_json::from_str(&text).ok()?;
    JsoncSpans::new(&text)?.fields(0)?;
    (registration(home, package, None, &settings) == Some(Registration::Exact) && lock.fresh())
        .then_some(lock)
}

#[cfg(unix)]
pub(in crate::package) struct SettingsLock {
    path: std::path::PathBuf,
    device: u64,
    inode: u64,
    acquired: std::time::Instant,
}

#[cfg(unix)]
impl SettingsLock {
    fn take(path: &Path) -> Result<Self, &'static str> {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        let acquired = std::time::Instant::now();
        fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|error| {
                if error.kind() == io::ErrorKind::AlreadyExists {
                    "pi_settings_busy"
                } else {
                    "pi_settings_write_failed"
                }
            })?;
        let metadata = fs::symlink_metadata(path).map_err(|_| "pi_settings_write_failed")?;
        if !metadata.is_dir() || acquired.elapsed() >= std::time::Duration::from_secs(5) {
            return Err("pi_settings_busy");
        }
        Ok(Self {
            path: path.to_path_buf(),
            device: metadata.dev(),
            inode: metadata.ino(),
            acquired,
        })
    }

    fn owns_directory(&self) -> bool {
        use std::os::unix::fs::MetadataExt;
        fs::symlink_metadata(&self.path).is_ok_and(|metadata| {
            metadata.is_dir() && metadata.dev() == self.device && metadata.ino() == self.inode
        })
    }

    fn fresh(&self) -> bool {
        // Do not commit using a stale mkdir lock if a filesystem call stalls.
        self.acquired.elapsed() < std::time::Duration::from_secs(5) && self.owns_directory()
    }
}

#[cfg(unix)]
impl Drop for SettingsLock {
    fn drop(&mut self) {
        if self.owns_directory() {
            let _ = fs::remove_dir(&self.path);
        }
    }
}

fn has_standalone_skill(root: &Path) -> bool {
    ["dtw", "desktop-world", "dtw.md", "desktop-world.md"]
        .iter()
        .any(|name| !missing(&root.join(name)))
}

fn missing(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(std::path::PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            fs::create_dir_all(path.join(".pi/agent")).unwrap();
            fs::create_dir(path.join("package")).unwrap();
            Self(path)
        }

        fn settings(&self, value: Value) {
            fs::write(self.0.join(".pi/agent/settings.json"), value.to_string()).unwrap();
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn pi_uses_native_install_and_checks_relative_registration() {
        let fixture = Fixture::new();
        let package = fixture.0.join("package");
        let result = pi(
            &package,
            None,
            &fixture.0,
            &fixture.0,
            Mode::New,
            |args| match args {
                ["--version"] => Some(b"1.5.2\n".to_vec()),
                ["install", source] => {
                    assert_eq!(Path::new(source), package);
                    fixture
                        .settings(json!({"packages":["../../package"],"secret":"fixture token"}));
                    Some(Vec::new())
                }
                _ => panic!("unexpected Pi arguments"),
            },
        );
        assert_eq!(result["state"], "verify");
        assert_eq!(result["next_action"], "reload_host");
        let resumed = pi(
            &package,
            None,
            &fixture.0,
            &fixture.0,
            Mode::Resume,
            |args| {
                assert_eq!(args, ["--version"]);
                Some(b"1.5.2\n".to_vec())
            },
        );
        assert_eq!(resumed["next_action"], "verify_live");
    }

    #[test]
    fn pi_absent_resume_and_uncertain_install_wait_for_completion() {
        let fixture = Fixture::new();
        let package = fixture.0.join("package");
        for mode in [Mode::Resume, Mode::New] {
            let installs = std::cell::Cell::new(0);
            let result = pi(
                &package,
                None,
                &fixture.0,
                &fixture.0,
                mode,
                |args| match args {
                    ["--version"] => Some(b"1.5.2\n".to_vec()),
                    ["install", source] => {
                        assert_eq!(Path::new(source), package);
                        installs.set(installs.get() + 1);
                        None
                    }
                    _ => panic!("unexpected Pi arguments"),
                },
            );
            assert_eq!(installs.get(), usize::from(mode == Mode::New));
            assert_eq!(result["state"], "host_action_required");
            let next = result["next"].as_str().unwrap();
            assert!(next.contains(
                "Wait for any prior Pi install to finish before running another command"
            ));
            assert!(next.contains("Check `pi list`"));
            assert!(next.contains(&format!("pi install {}` once", shell_path(&package))));
        }
    }

    #[test]
    fn pi_replaces_an_exact_previous_registration_with_the_native_lock() {
        let fixture = Fixture::new();
        let package = fixture.0.join("package");
        let previous = fixture.0.join("previous");
        fs::create_dir(&previous).unwrap();
        let settings = fixture.0.join(".pi/agent/settings.json");
        let original = "{\n  \"packages\": [ \"npm:unrelated\", \"../../previous\" ],\n  \"unrelated\": {\"keep\": true}\n}\n";
        fs::write(&settings, original).unwrap();
        let setup = || {
            pi(
                &package,
                Some(&previous),
                &fixture.0,
                &fixture.0,
                Mode::Resume,
                |args| {
                    assert_eq!(args, ["--version"]);
                    Some(b"1.5.2\n".to_vec())
                },
            )
        };
        #[cfg(unix)]
        {
            let lock = fixture.0.join(".pi/agent/settings.json.lock");
            fs::create_dir(&lock).unwrap();
            let blocked = setup();
            assert_eq!(blocked["reason_code"], "pi_settings_busy");
            assert_eq!(blocked["next_action"], "wait_for_settings");
            assert_eq!(fs::read_to_string(&settings).unwrap(), original);
            fs::remove_dir(&lock).unwrap();
            let result = setup();
            assert_eq!(result["next_action"], "reload_host");
            assert_eq!(
                fs::read_to_string(&settings).unwrap(),
                original.replace("\"../../previous\"", &json!(package).to_string())
            );
            let backup = Path::new(result["backup"].as_str().unwrap());
            assert_eq!(fs::read_to_string(backup).unwrap(), original);
            assert_eq!(setup()["next_action"], "verify_live");
            assert!(check_settings(&fixture.0, &fixture.0, &settings, &package).is_some());
            assert!(check_settings(&fixture.0, &fixture.0, &settings, &previous).is_none());
            let workspace = fixture.0.join("workspace");
            fs::create_dir_all(workspace.join(".pi")).unwrap();
            assert!(check_settings(&fixture.0, &workspace, &settings, &package).is_none());
            assert!(!lock.exists());
        }
        #[cfg(not(unix))]
        {
            let result = setup();
            assert_eq!(result["next_action"], "replace_registration");
            assert_eq!(fs::read_to_string(settings).unwrap(), original);
        }
    }

    #[test]
    fn pi_refuses_duplicate_and_filtered_entries_before_install() {
        let fixture = Fixture::new();
        let package = fixture.0.join("package");
        for packages in [
            json!(["../../package", "../../package"]),
            json!([{"source":"../../package","skills":[]}]),
            json!(["npm:@caelis-labs/desktop-world"]),
        ] {
            fixture.settings(json!({"packages":packages}));
            assert_eq!(
                pi(
                    &package,
                    None,
                    &fixture.0,
                    &fixture.0,
                    Mode::Resume,
                    |_| panic!("Pi must not be called")
                )["state"],
                "host_action_required"
            );
        }
    }
}
