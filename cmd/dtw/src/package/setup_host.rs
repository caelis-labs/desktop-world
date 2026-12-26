//! Native host registration for an already verified immutable setup package.
pub(super) mod backup;
mod cli;
#[cfg(unix)]
mod config;
pub(super) mod dsh;
mod opencode;
mod pi;
mod plugins;

use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    New,
    Resume,
    Current,
}

pub(super) fn register(
    host: &str,
    install: &Value,
    previous: &[Value],
    mode: &str,
) -> Result<Value, String> {
    let mode = match mode {
        "new" => Mode::New,
        "resume" => Mode::Resume,
        "current" => Mode::Current,
        _ => return Err("Unknown setup registration mode".into()),
    };
    let package = package_path(install)?;
    let result = match host {
        "dsh-desktop" => dsh::register(install, previous, mode),
        "caelis" => cli::register_caelis(package, install, previous.first(), mode),
        "pi" => pi::register(
            package,
            previous
                .first()
                .and_then(|recipe| package_path(recipe).ok()),
            mode,
        ),
        "opencode" => opencode::register(package, install, previous.first(), mode),
        "agy-app" => plugins::register_agy_app(package, install, previous.first(), mode),
        "agy-cli" => plugins::register_agy_cli(package, install, previous.first(), mode),
        "grok-build" => plugins::register_grok(package, install, previous.first(), mode),
        _ => return Err("Unknown native setup host".into()),
    };
    Ok(result)
}

pub(in crate::package) struct DirectoryLock(std::fs::File);

impl Drop for DirectoryLock {
    fn drop(&mut self) {
        // A concurrent fork may retain the same open file description until
        // exec. Release our lock now, even if that child hasn't closed it yet.
        let _ = self.0.unlock();
    }
}

#[cfg(unix)]
impl DirectoryLock {
    fn acquire(file: std::fs::File) -> Option<Self> {
        file.try_lock().ok()?;
        Some(Self(file))
    }
}

pub(super) enum ConfigLock {
    Directory {
        _lock: DirectoryLock,
    },
    #[cfg(unix)]
    Pi {
        _lock: pi::SettingsLock,
    },
}

pub(super) fn check_config(
    host: &str,
    registered: &Value,
    workspace: Option<&Path>,
    install: &Value,
) -> Option<ConfigLock> {
    match host {
        "dsh-desktop" => dsh::check_registration(registered, install)
            .map(|_lock| ConfigLock::Directory { _lock }),
        "opencode" => opencode::check_registration(registered, workspace?, install)
            .map(|_lock| ConfigLock::Directory { _lock }),
        #[cfg(unix)]
        "pi" => pi::check_registration(registered, workspace?, install)
            .map(|_lock| ConfigLock::Pi { _lock }),
        _ => None,
    }
}

fn package_path(install: &Value) -> Result<&Path, String> {
    install["package_path"]
        .as_str()
        .map(Path::new)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| "Setup registration requires an absolute managed package path".into())
}

fn home() -> Option<PathBuf> {
    let path = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
    let path = PathBuf::from(path);
    path.is_absolute().then_some(path)
}

fn variable_set(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| !value.is_empty())
}

fn shell_path(path: &Path) -> String {
    let Some(path) = path
        .to_str()
        .filter(|path| !path.chars().any(char::is_control))
    else {
        return "<package path from setup output>".into();
    };
    if cfg!(windows) {
        format!("'{}'", path.replace('\'', "''"))
    } else {
        format!("'{}'", path.replace('\'', "'\\''"))
    }
}

fn action(next: &str) -> Value {
    json!({"state":"host_action_required","next":next})
}

fn manual_registration(mut outcome: Value) -> Value {
    outcome["manual_registration"] = json!(true);
    outcome
}

fn verify(next: &str) -> Value {
    json!({"state":"verify","next":next})
}

fn host_action(reason_code: &str, next_action: &str, next: &str) -> Value {
    json!({"state":"host_action_required","reason_code":reason_code,"next_action":next_action,"next":next})
}

fn verify_live(next: &str) -> Value {
    json!({"state":"verify","next_action":"verify_live","next":next})
}
