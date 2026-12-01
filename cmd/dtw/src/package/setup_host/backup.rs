//! Cleanup is limited to backups recorded by a successful native registration write.
use serde_json::Value;
#[cfg(unix)]
use std::path::Path;

#[cfg(all(test, unix))]
pub(super) use unix::remove_at;

#[cfg(unix)]
pub(super) fn config_hash(original: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(original.as_bytes()))
}

#[cfg(unix)]
pub(super) fn with_proof(mut receipt: Value, path: &Path, sha256: &str) -> Value {
    if let Some(path) = path.to_str() {
        receipt["backup"] = path.into();
        receipt["backup_sha256"] = sha256.into();
    }
    receipt
}

pub(in crate::package) fn remove(host: &str, recorded: &Value) -> bool {
    #[cfg(unix)]
    {
        super::home()
            .and_then(|home| unix::remove_at(&home.canonicalize().ok()?, host, recorded))
            .is_some()
    }
    #[cfg(not(unix))]
    {
        let _ = (host, recorded);
        false
    }
}

#[cfg(unix)]
mod unix {
    use super::{Path, Value};
    use crate::package::{files, package_id};
    use std::{
        fs,
        io::ErrorKind,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };

    pub(in crate::package::setup_host) fn remove_at(
        home: &Path,
        host: &str,
        recorded: &Value,
    ) -> Option<()> {
        let path = Path::new(recorded["path"].as_str()?);
        let sha256 = recorded["sha256"].as_str()?;
        package_id(sha256).ok()?;
        let (dirs, config_name): (&[&str], _) = match host {
            "agy-app" | "agy-cli" => (&[".gemini", "config"], None),
            "dsh-desktop" => (&[".dsh", "profiles", "desktop"], Some("cordis.patch.yml")),
            "opencode" => (&[".config", "opencode"], Some("opencode.jsonc")),
            "pi" => (&[".pi", "agent"], Some("settings.json")),
            _ => return None,
        };
        let dir = dirs
            .iter()
            .fold(home.to_path_buf(), |dir, part| dir.join(part));
        let name = path.file_name()?.to_str()?;
        let stage = path.parent()?;
        match config_name {
            Some(config) if stage == dir => {
                let id = name
                    .strip_prefix(config)?
                    .strip_prefix(".dtw-")?
                    .strip_suffix(".bak")?;
                uuid::Uuid::parse_str(id).ok()?;
            }
            None if name == "desktop-world" && stage.parent()? == dir => {
                let id = stage.file_name()?.to_str()?.strip_prefix(".dtw-setup-")?;
                uuid::Uuid::parse_str(id).ok()?;
            }
            _ => return None,
        }

        let uid = unsafe { libc::geteuid() };
        let mut checked = home.to_path_buf();
        for part in dirs {
            checked.push(part);
            let Some(metadata) = metadata(&checked)? else {
                return Some(());
            };
            if !owned_dir(&metadata, uid) {
                return None;
            }
        }
        if config_name.is_some() {
            // Coordinate backup cleanup for this default directory across stores.
            let lock = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(dir)
                .ok()?;
            lock.try_lock().ok()?;
            if let Some(attr) = metadata(path)? {
                if !attr.is_file()
                    || attr.uid() != uid
                    || attr.nlink() != 1
                    || attr.mode() & 0o7777 != 0o600
                    || files::digest(path).ok()?.as_str() != sha256
                {
                    return None;
                }
                fs::remove_file(path).ok()?;
            }
        } else {
            let lock = files::open_lock_file(&dir.join(".dtw-setup.lock")).ok()?;
            lock.try_lock().ok()?;
            let Some(attr) = metadata(stage)? else {
                return Some(());
            };
            if !owned_dir(&attr, uid) || attr.mode() & 0o077 != 0 {
                return None;
            }
            if let Some(attr) = metadata(path)? {
                if !owned_dir(&attr, uid) || files::verify_exact(path).ok()?.id != sha256 {
                    return None;
                }
                fs::remove_dir_all(path).ok()?;
            }
            // Removing just the empty wrapper leaves any unexpected siblings in place.
            let _ = fs::remove_dir(stage);
        }
        Some(())
    }

    fn metadata(path: &Path) -> Option<Option<fs::Metadata>> {
        match fs::symlink_metadata(path) {
            Ok(metadata) => Some(Some(metadata)),
            Err(error) if error.kind() == ErrorKind::NotFound => Some(None),
            Err(_) => None,
        }
    }

    fn owned_dir(attr: &fs::Metadata, uid: u32) -> bool {
        attr.is_dir() && attr.uid() == uid && attr.mode() & 0o022 == 0
    }
}
