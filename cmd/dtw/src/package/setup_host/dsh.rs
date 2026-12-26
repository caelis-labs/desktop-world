use super::{package_path, DirectoryLock, Mode};
use serde_json::{json, Value};
use std::{collections::HashSet, ffi::OsString, path::Path};

const REVIEW_PROFILE: &str = "Back up the active DSH Desktop profile's cordis.patch.yml (default ~/.dsh/profiles/desktop/cordis.patch.yml). Review existing DTW rows, then set the name of the single inserted desktop-world-plugin row to install.cordis_url. Save your work and reopen DSH normally.";
const VERIFY: &str = "In a fresh DSH Desktop context, verify the live DTW connection and bundled Skill resolve to this managed package. If DSH still uses the old package, save your work and reopen DSH normally.";

fn default_scope(home: &Path, env: impl Fn(&str) -> Option<OsString>) -> bool {
    let value = |name| env(name).filter(|value| !value.is_empty());
    let matches_directory = |name, default: &Path| {
        value(name).is_none_or(|configured| {
            let configured = Path::new(&configured);
            configured.is_absolute()
                && (configured == default
                    || configured
                        .canonicalize()
                        .ok()
                        .zip(default.canonicalize().ok())
                        .is_some_and(|(configured, default)| configured == default))
        })
    };
    let dsh = home.join(".dsh");
    value("DSH_PROFILE").is_none_or(|profile| profile == "desktop")
        && value("DSH_CONFIG_DIR").is_none()
        && matches_directory("DSH_HOME", &dsh)
        && matches_directory("DSH_PROFILE_DIR", &dsh.join("profiles/desktop"))
}

fn manual(reason_code: &str) -> Value {
    super::manual_registration(json!({
        "state":"host_action_required",
        "reason_code":reason_code,
        "next_action":"register",
        "next":REVIEW_PROFILE,
    }))
}

fn registered() -> Value {
    json!({"state":"verify","next_action":"verify_live","next":VERIFY})
}

pub(super) fn register(install: &Value, previous: &[Value], mode: Mode) -> Value {
    let Some(home) = super::home() else {
        return manual("dsh_home_unavailable");
    };
    if !default_scope(&home, |name| std::env::var_os(name)) {
        return manual("custom_dsh_profile");
    }
    let Some(url) = cordis_url(install) else {
        return json!({
            "state":"host_action_required",
            "reason_code":"missing_cordis_adapter",
            "next_action":"repair_package",
            "next":"Reimport a complete verified package with its Cordis adapter, then rerun setup.",
        });
    };
    let Some(previous_urls) = previous.iter().map(cordis_url).collect::<Option<Vec<_>>>() else {
        return manual("unknown_dsh_registration");
    };
    let previous_urls: Vec<_> = previous_urls.iter().map(String::as_str).collect();
    #[cfg(unix)]
    if let Some(result) = edit_profile(&home, &url, &previous_urls, mode) {
        return result;
    }
    #[cfg(windows)]
    if exact_default_patch(&home, &url).unwrap_or(false) {
        return registered();
    }
    let _ = (url, previous_urls, mode);
    manual("dsh_patch_needs_review")
}

fn cordis_url(recipe: &Value) -> Option<String> {
    let path = package_path(recipe).ok()?.join("cordis/index.mjs");
    let url = super::super::files::file_url(&path).ok()?;
    (recipe["cordis_url"] == url && scalar(&url) && !url.contains('\'')).then_some(url)
}

#[derive(Debug, PartialEq, Eq)]
enum Edit {
    Exact,
    Write(String),
}

// Recognize only flat overrides and insert blocks with plain two-field rows.
// Reject unsupported constructs before classifying a missing row as safe to insert.
fn plan_edit(text: &str, url: &str, previous: &[&str], mode: Mode) -> Option<Edit> {
    let mut offset = 0;
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines = Vec::new();
    for line in text.split_inclusive('\n') {
        let without_ending = line.strip_suffix(newline).unwrap_or(line);
        if without_ending.chars().any(char::is_control) {
            return None;
        }
        let body = uncomment(without_ending);
        if !body.is_empty() {
            lines.push((offset, body));
        }
        offset += line.len();
    }

    let mut ids = HashSet::new();
    let mut found = None;
    let mut empty_list = None;
    let mut lines = lines.into_iter().peekable();
    while let Some((offset, header)) = lines.next() {
        if ids.is_empty() && header == "[]" && lines.peek().is_none() {
            empty_list = Some(offset..offset + header.len());
            break;
        }
        if header != "- insert:" {
            let id = unquote(header.strip_prefix("- id: ")?)?;
            let (_, name) = lines.next()?;
            let name = unquote(name.strip_prefix("  name: ")?)?;
            if !ids.insert(id) || legacy_id(id) || id == "desktop-world-plugin" || plugin_name(name)
            {
                return None;
            }
            if lines.next_if(|(_, body)| *body == "  config:").is_some() {
                let mut keys = HashSet::new();
                while let Some((_, field)) = lines.next_if(|(_, body)| body.starts_with(' ')) {
                    let (key, value) = field.strip_prefix("    ")?.split_once(": ")?;
                    let value = config_scalar(value)?;
                    if !scalar(key)
                        || !keys.insert(key)
                        || plugin_name(value)
                        || ((key == "serverName" || key == "command" || key == "providerName")
                            && (value == "dtw"
                                || value.ends_with("/dtw")
                                || value.ends_with("\\dtw.exe")))
                    {
                        return None;
                    }
                }
                if keys.is_empty() {
                    return None;
                }
            }
            continue;
        }
        let mut rows = 0;
        while let Some((_, body)) = lines.next_if(|(_, body)| body.starts_with(' ')) {
            let id = unquote(body.strip_prefix("    - id: ")?)?;
            let (offset, body) = lines.next()?;
            let name = body.strip_prefix("      name: ")?;
            let value = unquote(name)?;
            if !ids.insert(id) || legacy_id(id) {
                return None;
            }
            if id == "desktop-world-plugin" {
                found = Some((value, offset + body.len() - name.len()..offset + body.len()));
            } else if plugin_name(value) {
                return None;
            }
            rows += 1;
        }
        if rows == 0 {
            return None;
        }
    }

    if let Some((existing, span)) = found {
        if existing == url {
            return Some(Edit::Exact);
        }
        if mode == Mode::Current || !previous.contains(&existing) {
            return None;
        }
        let mut patched = text.to_owned();
        patched.replace_range(span, &format!("'{url}'"));
        return Some(Edit::Write(patched));
    }
    if mode == Mode::Current || !previous.is_empty() {
        return None;
    }
    let row =
        format!("- insert:{newline}    - id: desktop-world-plugin{newline}      name: '{url}'");
    if let Some(span) = empty_list {
        let mut patched = text.to_owned();
        patched.replace_range(span, &row);
        return Some(Edit::Write(patched));
    }
    let separator = if text.is_empty() || text.ends_with('\n') {
        ""
    } else {
        newline
    };
    Some(Edit::Write(format!("{text}{separator}{row}{newline}")))
}

fn plugin_name(value: &str) -> bool {
    value.contains("desktop-world") || value.ends_with("/cordis/index.mjs")
}

fn config_scalar(value: &str) -> Option<&str> {
    match value.as_bytes().first()? {
        b'\'' => value[1..]
            .strip_suffix('\'')
            .filter(|text| !text.contains('\'')),
        b'"' => value[1..]
            .strip_suffix('"')
            .filter(|text| !text.contains(['"', '\\'])),
        _ => unquote(value),
    }
}

fn uncomment(line: &str) -> &str {
    if line.trim_start().starts_with('#') {
        return "";
    }
    let comment = line.find(" #").unwrap_or(line.len());
    line[..comment].trim_end()
}

fn unquote(value: &str) -> Option<&str> {
    let value = if let Some(quoted) = value.strip_prefix('\'') {
        quoted.strip_suffix('\'')?
    } else if let Some(quoted) = value.strip_prefix('"') {
        quoted.strip_suffix('"')?
    } else {
        if !value.starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '.')) {
            return None;
        }
        value
    };
    scalar(value).then_some(value)
}

fn scalar(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_@-/.:+%~()".contains(&b))
}

fn legacy_id(id: &str) -> bool {
    matches!(
        id,
        "desktop-world" | "dtw" | "mcp-desktop-world" | "mcp-dtw"
    )
}

#[cfg(windows)]
fn exact_default_patch(home: &Path, url: &str) -> Option<bool> {
    use std::{fs, io::Read};
    let mut path = fs::canonicalize(home).ok()?;
    for component in [".dsh", "profiles", "desktop"] {
        path.push(component);
        super::super::files::regular(&path, true).ok()?;
    }
    path.push("cordis.patch.yml");
    super::super::files::regular(&path, false).ok()?;
    let mut content = String::new();
    fs::File::open(path)
        .ok()?
        .take(1024 * 1024 + 1)
        .read_to_string(&mut content)
        .ok()?;
    Some(
        content.len() <= 1024 * 1024
            && plan_edit(&content, url, &[], Mode::Current) == Some(Edit::Exact),
    )
}

#[cfg(unix)]
fn edit_profile(home: &Path, url: &str, previous: &[&str], mode: Mode) -> Option<Value> {
    use std::{
        fs::{self, OpenOptions},
        io::Write,
        os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    };

    let (path, directory_lock) = open_profile_patch(home, url)?;
    let Some(_guard) = DirectoryLock::acquire(directory_lock) else {
        return Some(super::host_action(
            "dsh_patch_lock_unavailable",
            "check_host_access",
            "Wait for the DSH profile operation to finish and check access to its configuration directory, then run setup resume.",
        ));
    };
    let dir = path.parent()?;
    let (original, metadata) = read_patch(&path)?;
    let Edit::Write(updated) = plan_edit(&original, url, previous, mode)? else {
        let mut receipt = registered();
        receipt["config_path"] = json!(path.to_str()?);
        return Some(receipt);
    };
    let patch_path = path.to_str()?;
    let id = uuid::Uuid::new_v4();
    let backup = dir.join(format!("cordis.patch.yml.dtw-{id}.bak"));
    let temporary = dir.join(format!(".cordis.patch.yml.dtw-{id}.tmp"));
    let write_new = |path: &std::path::Path, content: &str, permissions: u32| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .ok()?;
        let written = file
            .write_all(content.as_bytes())
            .and_then(|_| file.set_permissions(fs::Permissions::from_mode(permissions)))
            .and_then(|_| file.sync_all());
        if written.is_err() {
            let _ = fs::remove_file(path);
        }
        written.ok()
    };
    write_new(&backup, &original, 0o600)?;
    // A replacement must never broaden access if the original had a private ACL.
    if write_new(&temporary, &updated, metadata.mode() & 0o700).is_none() {
        let _ = fs::remove_file(&backup);
        return None;
    }
    let unchanged = read_patch(&path).is_some_and(|(content, current)| {
        content == original
            && current.dev() == metadata.dev()
            && current.ino() == metadata.ino()
            && current.mode() == metadata.mode()
    });
    if !unchanged || fs::rename(&temporary, &path).is_err() {
        let _ = fs::remove_file(&temporary);
        let _ = fs::remove_file(&backup);
        return None;
    }
    let receipt = json!({
        "state":"restart_required",
        "next_action":"restart_host",
        "next":"Save your work, quit and reopen DSH Desktop normally, then verify the new package in the reopened host.",
        "config_path":patch_path,
    });
    Some(super::backup::with_proof(
        receipt,
        &backup,
        &super::backup::config_hash(&original),
    ))
}

#[cfg(unix)]
fn open_profile_patch(home: &Path, url: &str) -> Option<(std::path::PathBuf, std::fs::File)> {
    use std::{
        fs,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };

    let uid = unsafe { libc::geteuid() };
    let mut dir = fs::canonicalize(home).ok()?;
    for component in [".dsh", "profiles", "desktop"] {
        dir.push(component);
        let metadata = fs::symlink_metadata(&dir).ok()?;
        if !metadata.is_dir() || metadata.uid() != uid || metadata.mode() & 0o022 != 0 {
            return None;
        }
        if component == ".dsh" {
            // The home-level overlay must also be known to have no DTW registration.
            let overlay = dir.join("cordis.patch.yml");
            match fs::symlink_metadata(&overlay) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Ok(_)
                    if read_patch(&overlay).is_some_and(|(content, _)| {
                        matches!(
                            plan_edit(&content, url, &[], Mode::New),
                            Some(Edit::Write(_))
                        )
                    }) => {}
                _ => return None,
            }
        }
    }
    let lock = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(&dir)
        .ok()?;
    Some((dir.join("cordis.patch.yml"), lock))
}

#[cfg(unix)]
fn read_patch(path: &Path) -> Option<(String, std::fs::Metadata)> {
    use std::{
        fs::OpenOptions,
        io::Read,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };

    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.nlink() != 1
        || metadata.mode() & 0o022 != 0
    {
        return None;
    }
    let mut content = String::new();
    file.take(1024 * 1024 + 1)
        .read_to_string(&mut content)
        .ok()?;
    (content.len() <= 1024 * 1024).then_some((content, metadata))
}

#[cfg(unix)]
fn check_patch(home: &Path, path: &Path, url: &str) -> Option<DirectoryLock> {
    let (current, file) = open_profile_patch(home, url)?;
    let lock = DirectoryLock::acquire(file)?;
    if current != path {
        return None;
    }
    let (content, _) = read_patch(path)?;
    (plan_edit(&content, url, &[], Mode::Current) == Some(Edit::Exact)).then_some(lock)
}

pub(in crate::package) fn check_registration(
    registered: &Value,
    install: &Value,
) -> Option<DirectoryLock> {
    #[cfg(unix)]
    {
        let home = super::home()?.canonicalize().ok()?;
        let path = Path::new(registered.as_str()?);
        if path == home.join(".dsh/profiles/desktop/cordis.patch.yml")
            && default_scope(&home, |name| std::env::var_os(name))
        {
            return check_patch(&home, path, &cordis_url(install)?);
        }
    }
    let _ = (registered, install);
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEW: &str = "file:///new/cordis/index.mjs";
    const OLD: &str = "file:///old/cordis/index.mjs";

    #[test]
    fn dsh_shell_can_export_the_default_profile_paths() {
        let temp = std::env::temp_dir();
        let dsh = temp.join(".dsh");
        let profile = dsh.join("profiles/desktop");
        let default_env = |name: &str| match name {
            "DSH_HOME" => Some(dsh.clone().into_os_string()),
            "DSH_PROFILE" => Some("desktop".into()),
            "DSH_PROFILE_DIR" => Some(profile.clone().into_os_string()),
            _ => None,
        };
        assert!(default_scope(&temp, default_env));
        assert!(!default_scope(&temp, |name| match name {
            "DSH_HOME" => Some(temp.join("custom").into_os_string()),
            _ => default_env(name),
        }));
        assert!(!default_scope(&temp, |name| match name {
            "DSH_PROFILE" => Some("another".into()),
            _ => default_env(name),
        }));
    }

    #[test]
    fn replaces_only_prior_exact_url_and_resumes() {
        let original = format!("# private profile\r\n- id: ui-chat\r\n  name: '@deepseek-ai/dsh-client-ui-chat'\r\n  config:\r\n    enabled: true\r\n    purpose: ''\r\n- insert:\r\n    - id: desktop-world-plugin\r\n      name: '{OLD}' # old DTW\r\n    - id: other\r\n      name: '@example/other'\r\n");
        let expected = original.replace(OLD, NEW);
        assert_eq!(
            plan_edit(
                &original,
                NEW,
                &["file:///older/cordis/index.mjs", OLD],
                Mode::New
            ),
            Some(Edit::Write(expected.clone()))
        );
        assert_eq!(
            plan_edit(&expected, NEW, &[OLD], Mode::Resume),
            Some(Edit::Exact)
        );
        assert_eq!(plan_edit(&original, NEW, &[], Mode::New), None);
        assert_eq!(plan_edit(&original, NEW, &[OLD], Mode::Current), None);
    }

    #[test]
    fn appends_documented_row_without_rewriting_other_lines() {
        let original = "- insert:\n    - id: other\n      name: '@example/other' # retain";
        let Some(Edit::Write(updated)) = plan_edit(original, NEW, &[], Mode::New) else {
            panic!("expected one insertion")
        };
        assert!(updated.starts_with(original));
        assert_eq!(
            plan_edit(&updated, NEW, &[], Mode::Resume),
            Some(Edit::Exact)
        );
    }

    #[test]
    fn rejects_legacy_duplicates_overrides_and_unsupported_yaml() {
        for text in [
            "- insert:\n    - id: mcp-desktop-world\n      name: '@deepseek-ai/dsh-mcp-client'\n".to_owned(),
            "- insert: [{ id: desktop-world-plugin }]\n".to_owned(),
            "- id: another-mcp\n  name: '@deepseek-ai/dsh-mcp-client'\n  config:\n    serverName: dtw\n".to_owned(),
            "- id: settings\n  name: '@example/settings'\n  config:\n    <<: *other\n".to_owned(),
            format!("- id: desktop-world-plugin\n  name: '{NEW}'\n"),
            format!("- insert:\n    - id: desktop-world-plugin\n      name: '{NEW}'\n    - id: desktop-world-plugin\n      name: '{OLD}'\n"),
        ] {
            assert_eq!(plan_edit(&text, NEW, &[OLD], Mode::Resume), None);
        }
    }

    #[cfg(unix)]
    #[test]
    fn writes_private_backup_in_disposable_profile_once() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let profile = home.join(".dsh/profiles/desktop");
        fs::create_dir_all(&profile).unwrap();
        let path = profile.join("cordis.patch.yml");
        fs::write(&path, "[]\n").unwrap();
        let (_, lock) = open_profile_patch(&home, NEW).unwrap();
        let lock = DirectoryLock::acquire(lock).unwrap();
        let blocked = edit_profile(&home, NEW, &[], Mode::New).unwrap();
        assert_eq!(blocked["reason_code"], "dsh_patch_lock_unavailable");
        assert_eq!(blocked["manual_registration"], Value::Null);
        assert_eq!(fs::read_to_string(&path).unwrap(), "[]\n");
        drop(lock);
        let first = edit_profile(&home, NEW, &[], Mode::New).unwrap();
        assert_eq!(first["state"], "restart_required");
        let backup = first["backup"].as_str().unwrap();
        assert_eq!(fs::read_to_string(backup).unwrap(), "[]\n");
        assert_eq!(
            fs::metadata(backup).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            edit_profile(&home, NEW, &[], Mode::Resume).unwrap()["state"],
            "verify"
        );
        assert_eq!(fs::read_dir(profile).unwrap().count(), 2);
        let home = home.canonicalize().unwrap();
        let path = path.canonicalize().unwrap();
        let held = check_patch(&home, &path, NEW).unwrap();
        // A concurrent child can inherit this open file description until exec.
        let inherited = held.0.try_clone().unwrap();
        assert!(check_patch(&home, &path, NEW).is_none());
        drop(held);
        assert!(check_patch(&home, &path, NEW).is_some());
        drop(inherited);
        assert!(check_patch(&home, &path, OLD).is_none());
        let overlay = home.join(".dsh/cordis.patch.yml");
        fs::write(&overlay, "[]\n").unwrap();
        assert!(check_patch(&home, &path, NEW).is_some());
        fs::copy(&path, overlay).unwrap();
        assert!(check_patch(&home, &path, NEW).is_none());
        fs::remove_dir_all(home).unwrap();
    }
}
