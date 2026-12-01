//! Native setup transaction. The store owns pins; the host adapter owns registration.
use super::{
    default_store, digest, empty_binding, identifier, io_error, now, package_id,
    queue_current_backups, regular, setup_host, store_option, verify, Result, Store, SCHEMA,
};
use serde_json::{json, Value};
use std::{fs, io::ErrorKind, path::Path, path::PathBuf, process::Command};

const SETUP_SCHEMA: u64 = 1;
const DELEGATED_RESUME_ID: &str = "_DTW_SETUP_RESUME_PACKAGE_ID";
const USAGE: &str = "Usage:\n  dtw setup resume HOST PROFILE\n  dtw setup prepare HOST PROFILE PACKAGE_ID [SOURCE]\n  dtw setup confirm HOST PROFILE PACKAGE_ID\n  All commands accept --store <absolute-directory>. Use --help to show this usage.";
const HOSTS: &[&str] = &[
    "caelis",
    "dsh-desktop",
    "opencode",
    "agy-app",
    "agy-cli",
    "pi",
    "grok-build",
];

fn is_help(parts: &[&str]) -> bool {
    matches!(
        parts,
        [] | ["--help" | "-h"] | ["resume" | "prepare" | "confirm", "--help" | "-h"]
    )
}

pub fn wants_help(args: &[String]) -> bool {
    let mut args = args.to_vec();
    store_option(&mut args).is_ok() && is_help(&args.iter().map(String::as_str).collect::<Vec<_>>())
}

fn default_profile(host: &str) -> &str {
    match host {
        "agy-app" | "agy-cli" => "agy",
        _ => host,
    }
}

fn automatic_profile(host: &str, profile: &str) -> bool {
    profile == default_profile(host) || dsh_peer_profile(host, profile).is_some()
}

fn dsh_peer_profile(host: &str, profile: &str) -> Option<&'static str> {
    match (host, profile) {
        ("dsh-desktop", "desktop") => Some("dsh-desktop"),
        ("dsh-desktop", "dsh-desktop") => Some("desktop"),
        _ => None,
    }
}

fn checks_config(host: &str) -> bool {
    cfg!(unix) && matches!(host, "dsh-desktop" | "opencode" | "pi")
}

fn checks_workspace(host: &str) -> bool {
    checks_config(host) && matches!(host, "opencode" | "pi")
}

fn recorded_workspace(record: &Value) -> Result<&Path> {
    let path = record["workspace"]
        .as_str()
        .map(Path::new)
        .ok_or("Setup has no recorded workspace. Run setup resume in the original workspace.")?;
    if !path.is_absolute()
        || !path.is_dir()
        || !path.canonicalize().is_ok_and(|resolved| resolved == path)
    {
        return Err(
            "The recorded setup workspace is no longer accessible at its original path.".into(),
        );
    }
    Ok(path)
}

fn lock_confirmed_registration(
    host: &str,
    profile: &str,
    record: &Value,
    install: &Value,
) -> Result<Option<setup_host::ConfigLock>> {
    match record["state"].as_str() {
        Some("manual") => Ok(None),
        Some("host_managed") if !checks_config(host) && automatic_profile(host, profile) => Ok(None),
        Some("config") if checks_config(host) && automatic_profile(host, profile) => {
            let workspace = checks_workspace(host).then(|| recorded_workspace(record)).transpose()?;
            setup_host::check_config(host, &record["path"], workspace, install)
                .map(Some)
                .ok_or_else(|| format!("{host} registration changed or could not be read. Verify the active configuration and retry confirmation.").into())
        }
        _ => Err("Pending registration has not been reconciled. Run setup resume in the original workspace before confirmation.".into()),
    }
}

pub fn run(args: &[String]) -> Result<Value> {
    run_with(
        args,
        std::env::var(DELEGATED_RESUME_ID).ok().as_deref(),
        || std::env::current_exe().map_err(io_error),
        setup_host::register,
    )
}

pub(super) fn run_with(
    args: &[String],
    delegated_resume_id: Option<&str>,
    current_exe: impl Fn() -> Result<PathBuf>,
    register: impl FnOnce(&str, &Value, &[Value], &str) -> std::result::Result<Value, String>,
) -> Result<Value> {
    let mut args = args.to_vec();
    let store = store_option(&mut args)?;
    let parts: Vec<_> = args.iter().map(String::as_str).collect();
    if is_help(&parts) {
        return Ok(metadata(json!({"usage":USAGE})));
    }
    let (command, host, profile, expected, source) = match parts.as_slice() {
        ["resume", host, profile] => ("resume", *host, *profile, None, None),
        [command @ ("prepare" | "confirm"), host, profile, id] => {
            (*command, *host, *profile, Some(*id), None)
        }
        ["prepare", host, profile, id, source]
            if !source.is_empty() && !source.starts_with('-') =>
        {
            ("prepare", *host, *profile, Some(*id), Some(*source))
        }
        _ => return Err(USAGE.into()),
    };
    if !HOSTS.contains(&host) {
        return Err(format!("Unsupported setup host: {host}").into());
    }
    identifier(profile)?;
    if (HOSTS.contains(&profile) && host != profile)
        || (profile == "agy" && default_profile(host) != "agy")
    {
        return Err(format!("Host profile {profile} does not belong to setup host {host}").into());
    }
    if let Some(id) = expected {
        package_id(id)?;
    }

    let root = match store {
        Some(path) => path,
        None => default_store()?,
    };
    let store = Store::open(&root).map_err(|e| e.context("open_store", command, &root, source))?;
    (|| {
        let profile_lock = store.lock_profile(profile)?;
        let mut row = store.read_host(profile)?.unwrap_or_else(|| empty_binding(profile));
        let pending = row["pending"].as_str();
        if let Some(owner) = row.get("setup_host") {
            let shared_agy_slot = profile == "agy"
                && pending.is_none()
                && matches!(owner.as_str(), Some("agy-app" | "agy-cli"));
            if owner != host && !shared_agy_slot {
                return Err(format!("Setup host does not match the owner of profile {profile}").into());
            }
        }
        // Both accepted names can refer to the same DSH Desktop patch.
        let peer = if command == "confirm" { None } else { dsh_peer_profile(host, profile) };
        let peer_lock = peer.map(|name| store.lock_profile(name)).transpose()?;
        let peer_row = peer.map(|name| store.read_host(name)).transpose()?.flatten();
        if command != "confirm" {
            if let Some(peer) = peer.filter(|_| peer_row.as_ref().is_some_and(|row| {
                row["setup_host"] == host && (row["current"].is_string() || row["pending"].is_string())
            })) {
                return Err(format!("The default DSH profile already has a native setup binding at {peer}. Use its saved receipt or inspect the two bindings if both own a transaction.").into());
            }
            if host == "dsh-desktop" && profile == "desktop" && row.get("setup_host").is_none()
                && (pending.is_some() || row["current"].is_string())
            {
                return Err("The desktop binding has no recorded DSH owner. Verify its ownership before starting another setup for the default DSH profile.".into());
            }
        }
        if command == "resume" && delegated_resume_id.is_some() && pending != delegated_resume_id {
            return Err("Pending package changed before the selected manager could resume it".into());
        }
        if let (Some(actual), Some(expected)) = (pending, expected) {
            if actual != expected {
                return Err(format!("Pending package {actual} does not match expected package {expected}").into());
            }
        }
        let Some(id) = expected.or(pending) else {
            return Ok(metadata(json!({"state":"no_pending","host":host,"profile":profile,"store_root":store.root})));
        };
        let id = id.to_owned();
        let current = row["current"].as_str();
        if command == "confirm" {
            if pending.is_none() && current != Some(id.as_str()) {
                return Err(format!("No pending package to confirm for profile {profile}").into());
            }
            let install = store.recipe(&id)?;
            if pending.is_some() {
                let _registration_lock =
                    lock_confirmed_registration(host, profile, &row["setup_registration"], &install)?;
                row["setup_host"] = json!(host);
                row = store.promote_pending(profile, row)?;
            } else {
                let queued = queue_current_backups(&mut row)?;
                if row.as_object_mut().unwrap().remove("rollback").is_some() || queued {
                    store.update_host(profile, &row)?;
                }
            }
            // Commit first so an unsuccessful promotion never consumes a backup.
            // The committed row retains the backup receipt if cleanup must be retried.
            let cleanup_error = finish_backups(&store, host, profile, &mut row).err();
            let mut collection = store.collect(0);
            if let Some(error) = cleanup_error {
                collection["registration_error"] = json!(error.message);
            }
            return Ok(metadata(json!({
                "state":"completed","host":host,"profile":profile,"package_id":id,"store_root":store.root,
                "binding":row,"collection":collection,
            })));
        }

        let mode = if pending.is_some() {
            "resume"
        } else if current == Some(id.as_str()) {
            "current"
        } else {
            "new"
        };
        let automatic = automatic_profile(host, profile);
        let guarded = automatic && checks_config(host);
        let prior_registration = row["setup_registration"].clone();
        let workspace = if automatic && checks_workspace(host) {
            let cwd = std::env::current_dir().and_then(fs::canonicalize).map_err(io_error)?;
            let path = super::text(&cwd)?;
            if !prior_registration["workspace"].is_null()
                && recorded_workspace(&prior_registration)? != cwd
            {
                return Err(format!("Resume this setup from its recorded workspace: {}", prior_registration["workspace"].as_str().unwrap()).into());
            }
            Some(path.to_owned())
        } else {
            None
        };
        let source_package = if let Some(source) = source {
            let source = Path::new(source);
            regular(source, true)?;
            let source = fs::canonicalize(source).map_err(io_error)?;
            let verified = verify(&source)?;
            if verified.id != id {
                return Err(format!("Source package {} does not match expected package {id}", verified.id).into());
            }
            let running_hash = digest(&current_exe()?)?;
            if verified.build["binary"]["sha256"] != running_hash {
                return Err("Run setup prepare with the verified source package executable".into());
            }
            Some((source, verified, running_hash))
        } else {
            None
        };

        let install = match fs::symlink_metadata(store.root.join("packages").join(&id)) {
            Ok(_) => store.recipe(&id)?,
            Err(error) if error.kind() == ErrorKind::NotFound && mode == "new" => {
                let Some((source, verified, _)) = &source_package else {
                    return Ok(metadata(json!({"state":"needs_download","host":host,"profile":profile,"package_id":id,"store_root":store.root})));
                };
                store.import_verified(source, verified)?
            }
            Err(error) => return Err(io_error(error)),
        };

        let root = store.root.clone();
        let binary = Path::new(install["executable"].as_str().ok_or("Missing installed executable")?);
        if let Some((_, _, running_hash)) = source_package {
            if digest(binary)? != running_hash {
                return Err("Run setup prepare with the verified source package executable".into());
            }
        } else if mode == "new" || (mode == "resume" && row["setup_pending"] == id) {
            let running = current_exe()?;
            if fs::canonicalize(&running).map_err(io_error)? != binary
                && digest(binary)? != digest(&running)?
            {
                let _lease = store.lease(&id)?;
                // The selected manager takes its own locks and rechecks the transaction.
                drop(store);
                drop(peer_lock);
                drop(profile_lock);
                return delegate(&root, host, profile, &install, command);
            }
        }

        let mut previous: Vec<_> = current
            .filter(|previous| automatic && *previous != id)
            .map(|previous| store.recipe(previous))
            .transpose()?.into_iter().collect();
        if host == "dsh-desktop" && profile == "desktop" && current.is_none() {
            if let Some(legacy) = peer_row.filter(|row| row.get("setup_host").is_none() && row["setup_pending"].is_null()) {
                // An older manual install can be using either legacy pin. The
                // adapter must match its actual patch URL before replacing it.
                for candidate in [legacy["pending"].as_str(), legacy["current"].as_str()].into_iter().flatten() {
                    if candidate != id && !previous.iter().any(|recipe| recipe["package_id"] == candidate) {
                        if let Ok(recipe) = store.recipe(candidate) {
                            previous.push(recipe);
                        }
                    }
                }
            }
        }
        if mode == "new" {
            // A legacy bind can stage a pre-setup release. Only this exact
            // native pending selection is guaranteed to support delegation.
            row["setup_pending"] = json!(id);
            queue_current_backups(&mut row)?;
            row.as_object_mut().unwrap().remove("setup_backups");
        }
        let prior_manual = prior_registration["state"] == "manual";
        if mode != "current" {
            // Persist the in-flight state before releasing the store lock.
            // A host write and its resulting receipt cannot commit together.
            row["setup_registration"] = json!({"state":"reconciling"});
            if let Some(workspace) = &workspace {
                row["setup_registration"]["workspace"] = json!(workspace);
            }
            if mode == "new" || row.get("setup_host").is_none() {
                row["updated_at"] = json!(now());
            }
            row["setup_host"] = json!(host);
            row["pending"] = json!(id);
            store.update_host(profile, &row)?;
            store.release_import(&id);
        }
        // A host can start DTW and acquire the store lock during registration.
        drop(store);
        let outcome = if automatic {
            register(host, &install, &previous, mode)?
        } else {
            json!({
                "state":"host_action_required",
                "reason_code":"manual_profile",
                "reason":"Automatic registration requires the host's default profile pin",
                "next":"Check and complete registration in this host profile, reload it if required, and verify its live DTW connection before confirming."
            })
        };
        prepared_state(&outcome)?;
        let store = Store::open(&root)?;
        if store.read_host(profile)?.as_ref() != Some(&row) {
            return Err("Host binding changed during registration; retry setup for this profile".into());
        }
        let mut result = json!({"state":outcome["state"],"host":host,"profile":profile,"package_id":id,"store_root":root,"install":install});
        for key in ["next", "reason", "next_action", "reason_code"] {
            match outcome.get(key) {
                Some(value) if value.is_string() => result[key] = value.clone(),
                Some(value) if !value.is_null() => return Err(format!("Invalid setup host result: {key}").into()),
                _ => {}
            }
        }
        if let Some(path) = outcome["config_path"].as_str() {
            result["registration"]["path"] = json!(path);
        }
        for key in ["copy_path", "previous_copy_path", "previous_source"] {
            if let Some(path) = outcome[key].as_str() {
                result["registration"][key] = json!(path);
            }
        }
        if let Some(backup) = outcome.get("backup") {
            if !backup.is_string() {
                return Err("Invalid setup host result: backup".into());
            }
            result["registration"]["backup"] = backup.clone();
            if let Some(sha256) = outcome["backup_sha256"].as_str() {
                package_id(sha256)?;
                if mode != "current" {
                    record_backup(&mut row, &id, backup, sha256);
                }
            }
        }
        if mode != "current" {
            let record = &mut row["setup_registration"];
            if let Some(path) = outcome["config_path"].as_str().filter(|_| guarded) {
                record["state"] = json!("config");
                record["path"] = json!(path);
            } else if !automatic || (outcome["manual_registration"] == true && (mode == "new" || prior_manual)) {
                record["state"] = json!("manual");
            } else if !guarded {
                record["state"] = json!("host_managed");
            } else {
                let next = result["next"].as_str().unwrap_or_default();
                result["next"] = json!(format!("{next} Reconcile the pending registration with setup resume before confirming."));
            }
            result["registration"]["state"] = record["state"].clone();
            if let Some(workspace) = workspace {
                result["registration"]["workspace"] = json!(workspace);
            }
            store.update_host(profile, &row)?;
        }
        Ok(metadata(result))
    })()
    .map_err(|e| e.context("run_command", command, &root, source))
}

fn record_backup(row: &mut Value, id: &str, path: &Value, sha256: &str) {
    let saved = &mut row["setup_backups"];
    if saved["package_id"] != id || !saved["items"].is_array() {
        *saved = json!({"package_id":id,"items":[]});
    }
    let items = saved["items"].as_array_mut().unwrap();
    let backup = json!({"path":path,"sha256":sha256});
    if !items.contains(&backup) {
        items.push(backup);
    }
}

fn finish_backups(store: &Store, host: &str, profile: &str, row: &mut Value) -> Result<()> {
    let Some(saved) = row.get("setup_cleanup") else {
        return Ok(());
    };
    if !automatic_profile(host, profile) {
        return Ok(());
    }
    let Some(items) = saved.as_array() else {
        return Err("Invalid setup backup record".into());
    };
    let remaining: Vec<_> = items
        .iter()
        .filter(|backup| !setup_host::backup::remove(host, backup))
        .cloned()
        .collect();
    let blocked = !remaining.is_empty();
    if !blocked || remaining.len() < items.len() {
        let mut cleaned = row.clone();
        if blocked {
            cleaned["setup_cleanup"] = json!(remaining);
        } else {
            cleaned.as_object_mut().unwrap().remove("setup_cleanup");
        }
        store.update_host(profile, &cleaned)?;
        *row = cleaned;
    }
    if blocked {
        return Err("Could not safely remove a recorded setup backup".into());
    }
    Ok(())
}

fn metadata(mut value: Value) -> Value {
    value["setup_schema"] = json!(SETUP_SCHEMA);
    value["manager_version"] = json!(env!("CARGO_PKG_VERSION"));
    value["store_schema"] = json!(SCHEMA);
    value
}

fn prepared_state(result: &Value) -> Result<()> {
    match result["state"].as_str() {
        Some("verify" | "restart_required" | "host_action_required") => Ok(()),
        _ => Err("Invalid setup host result state".into()),
    }
}

fn delegate(
    root: &Path,
    host: &str,
    profile: &str,
    install: &Value,
    command: &str,
) -> Result<Value> {
    let id = install["package_id"]
        .as_str()
        .ok_or("Missing installed package identity")?;
    let binary = install["executable"]
        .as_str()
        .ok_or("Missing installed executable")?;
    let mut child = Command::new(binary);
    child.args(["setup", command, host, profile]);
    if command == "resume" {
        // A different pending package can win the locks during process handoff.
        child.env(DELEGATED_RESUME_ID, id);
    } else {
        child.arg(id);
    }
    let output = child.arg("--store").arg(root).output().map_err(io_error)?;
    if !output.status.success() {
        let receipt: Value = serde_json::from_slice(&output.stderr).unwrap_or_default();
        let message = receipt["error"]["message"]
            .as_str()
            .unwrap_or("no setup error receipt");
        return Err(format!(
            "Selected managed executable could not {command} package {id}: {message}"
        )
        .into());
    }
    let receipt: Value = serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())?;
    prepared_state(&receipt)?;
    if receipt["setup_schema"] != SETUP_SCHEMA
        || receipt["host"] != host
        || receipt["profile"] != profile
        || receipt["package_id"] != id
        || receipt["install"] != *install
    {
        return Err("Selected managed executable returned a mismatched setup receipt".into());
    }
    Ok(receipt)
}
