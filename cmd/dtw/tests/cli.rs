use serde_json::Value;
use std::process::{Command, Output};

fn cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dtw"))
        .args(args)
        .output()
        .expect("run dtw")
}

#[test]
fn default_entry_exits_with_app_scoped_help() {
    for args in [&[][..], &["--help"], &["app", "--help"]] {
        let output = cli(args);
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("dtw app catalog"));
        assert!(text.contains("dtw mcp"));
        assert!(text.contains("dtw setup resume|prepare|confirm"));
        assert!(!text.contains("--atomic"));
        assert!(output.stderr.is_empty());
    }
}

#[test]
fn version_is_available_without_worker_or_bundle() {
    let output = cli(&["--version"]);
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        concat!("dtw ", env!("CARGO_PKG_VERSION"))
    );
}

#[cfg(unix)]
#[test]
fn metadata_probes_do_not_open_an_unavailable_managed_store() {
    use std::fs;

    let store =
        std::env::temp_dir().join(format!("dtw-unavailable-store-{}", uuid::Uuid::new_v4()));
    let package = store.join("packages").join("a".repeat(64));
    let bin = package.join("payload/bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(package.join("PACKAGE.json"), "{}").unwrap();
    fs::write(store.join("STORE.json"), "{}").unwrap();
    let managed = bin.join("dtw");
    assert!(Command::new("/bin/cp")
        .args(["-p", env!("CARGO_BIN_EXE_dtw")])
        .arg(&managed)
        .status()
        .unwrap()
        .success());
    for args in [&["--version"][..], &["--help"], &["setup", "--help"]] {
        let output = Command::new(&managed).args(args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
    }
    let output = Command::new(&managed).arg("mcp").output().unwrap();
    fs::remove_dir_all(store).unwrap();
    assert_eq!(output.status.code(), Some(2));
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["code"], "package_unavailable");
}

#[cfg(unix)]
#[test]
fn untagged_worker_roles_are_rejected_before_dispatch() {
    let parent = std::process::id().to_string();
    for args in [
        &["--dtw-native-worker", parent.as_str()][..],
        &["--dtw-scene-worker"],
        &["--dtw-overlay-worker"],
    ] {
        let output = cli(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["error"]["code"], "invalid_arguments", "{args:?}");
    }
}

#[cfg(unix)]
#[test]
fn worker_rechecks_its_mapped_image_after_exec() {
    use std::{fs, os::unix::fs::MetadataExt};
    let root = std::env::temp_dir().join(format!("dtw-worker-image-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root).unwrap();
    let path = root.join("dtw");
    let binary = env!("CARGO_BIN_EXE_dtw");
    let copy_worker = || {
        // Keep the writable descriptor in the copy process. A parallel CLI
        // test could otherwise inherit it and make the next exec fail with ETXTBSY.
        let output = Command::new("/bin/cp")
            .args(["-p", binary])
            .arg(&path)
            .output()
            .expect("launch worker fixture copy");
        assert!(output.status.success(), "copy worker fixture: {output:?}");
    };
    copy_worker();
    let expected = fs::metadata(&path).unwrap();
    let args = [
        format!("--dtw-native-worker@{}:{}", expected.dev(), expected.ino()),
        std::process::id().to_string(),
    ];
    let start = || {
        Command::new(&path)
            .args(&args)
            .env_remove("DISPLAY")
            .output()
            .unwrap()
    };
    let accepted = start();
    assert!(accepted.status.success(), "{accepted:?}");

    // Force the exact interleaving: resolve the old image, publish a different
    // inode at its path, then exec with the previously issued worker command.
    fs::rename(&path, root.join("displaced")).unwrap();
    copy_worker();
    let rejected = start();
    fs::remove_dir_all(root).unwrap();
    assert_eq!(rejected.status.code(), Some(2));
    assert!(rejected.stdout.is_empty());
    let error: Value = serde_json::from_slice(&rejected.stderr).unwrap();
    assert_eq!(error["error"]["code"], "invalid_arguments");
}

#[test]
fn legacy_commands_are_rejected() {
    for args in [
        &["install", "plugin"][..],
        &["--stdio"],
        &["--serve"],
        &["api"],
    ] {
        let output = cli(args);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["error"]["code"], "invalid_arguments");
    }
}

#[test]
fn removed_mcp_options_are_rejected_without_native_provider() {
    for args in [
        &["mcp", "--toolset", "unknown"][..],
        &["mcp", "--toolset"],
        &["mcp", "--toolset", "script"],
        &["mcp", "--toolset", "atomic"],
        &["mcp", "--toolset", "all"],
        &["mcp", "--atomic"],
        &["mcp", "--atomic", "extra"],
        &["mcp", "--atomic", "--atomic"],
        &["mcp", "--atomic", "--toolset", "atomic"],
    ] {
        let output = cli(args);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["error"]["code"], "invalid_arguments");
    }
}

#[test]
fn package_help_and_argument_errors_are_json_without_store_access() {
    let root = std::env::temp_dir().join(format!("dtw-cli-package-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    let blocker = root.join("not-a-directory");
    std::fs::write(&blocker, b"preserve me").unwrap();
    for store in [root.join("absent-store"), blocker.join("unwritable-store")] {
        let path = store.to_str().unwrap();
        for help in ["--help", "-h"] {
            let output = cli(&["package", help, "--store", path]);
            assert!(output.status.success(), "{:?}", output);
            assert!(output.stderr.is_empty());
            let value: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert!(value["usage"].as_str().unwrap().contains("dtw package"));
            assert_eq!(value["manager_version"], env!("CARGO_PKG_VERSION"));
            assert_eq!(value["store_schema"], 1);
            assert!(!store.exists());
        }
        for command in [
            &["unknown"][..],
            &["import"][..],
            &["status", "extra"][..],
            &["bind", "host", "invalid"][..],
            &["activate", "../invalid"][..],
        ] {
            let mut args = vec!["package"];
            args.extend_from_slice(command);
            args.extend_from_slice(&["--store", path]);
            let output = cli(&args);
            assert_eq!(output.status.code(), Some(2));
            assert!(output.stdout.is_empty());
            let error: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(error["version"], 1);
            assert_eq!(error["error"]["code"], "package_error");
            assert!(!store.exists());
        }
    }
    assert_eq!(std::fs::read(&blocker).unwrap(), b"preserve me");
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
    std::fs::remove_dir_all(root).unwrap();

    // Even default-store environment resolution must wait until dispatch.
    for command in ["--help", "unknown"] {
        let output = Command::new(env!("CARGO_BIN_EXE_dtw"))
            .args(["package", command])
            .env_remove("LOCALAPPDATA")
            .env_remove("HOME")
            .env_remove("XDG_DATA_HOME")
            .output()
            .unwrap();
        if command == "--help" {
            assert!(output.status.success());
            let help: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert!(help["usage"].is_string());
        } else {
            assert_eq!(output.status.code(), Some(2));
            let error: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert!(error["error"]["message"]
                .as_str()
                .unwrap()
                .starts_with("Usage:"));
        }
    }
}

#[test]
fn setup_help_and_wrong_arguments_leave_store_unopened() {
    let root = std::env::temp_dir().join(format!("dtw-cli-setup-{}", uuid::Uuid::new_v4()));
    let path = root.to_str().unwrap();
    let output = cli(&["setup", "--help", "--store", path]);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty());
    let help: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(help["setup_schema"], 1);
    assert!(help["usage"]
        .as_str()
        .unwrap()
        .contains("dtw setup confirm HOST PROFILE PACKAGE_ID"));
    assert!(!root.exists());

    for args in [
        [
            "setup",
            "resume",
            "unknown-host",
            "profile",
            "--store",
            path,
        ],
        ["setup", "resume", "pi", "../profile", "--store", path],
        ["setup", "resume", "pi", "pi", "--store", "relative"],
    ] {
        let output = cli(&args);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["error"]["code"], "setup_error");
        assert!(!root.exists());
    }

    let output = cli(&["setup", "resume", "pi", "pi", "--store", path]);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty());
    let resume: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(resume["state"], "no_pending");
    assert_eq!(resume["host"], "pi");
    assert_eq!(resume["profile"], "pi");
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn removed_grant_entry_is_rejected() {
    let output = cli(&["app", "serve", "--grant", "relative.json"]);
    assert_eq!(output.status.code(), Some(2));
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["code"], "invalid_arguments");
}

#[cfg(target_os = "linux")]
#[test]
fn tty_catalog_needs_explicit_selection_and_preserves_wayland_errors() {
    for (selector, wayland, code) in [
        (None, "", "display_unavailable"),
        (Some("auto"), "", "display_unavailable"),
        (Some("1,2"), "", "display_unavailable"),
        (Some("17"), "wayland-0", "wayland_unsupported"),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_dtw"));
        command
            .env_clear()
            .env("XDG_SESSION_TYPE", "tty")
            .env("WAYLAND_DISPLAY", wayland);
        if let Some(id) = selector {
            command.env("DTW_X11_SESSION", id);
        }
        let output = command.args(["app", "catalog"]).output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let reply: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(reply["error"]["code"], code);
        if code == "display_unavailable" {
            assert!(reply["error"]["message"]
                .as_str()
                .unwrap()
                .contains("DTW_X11_SESSION"));
        }
    }
}
