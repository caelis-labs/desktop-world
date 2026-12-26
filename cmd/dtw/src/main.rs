//! Single app-scoped DTW entry. No unrestricted or compatibility runtime.
use desktop_world::app_protocol::{self, wire::WireError, Reply};
use std::process::ExitCode;

const HELP: &str = "\
DTW — app-scoped desktop operations

Usage:
  dtw app catalog
  dtw mcp [--observe-only] [--no-foreground]
  dtw package import|bind|activate|unbind|status|gc [--store <absolute-directory>]
  dtw setup resume|prepare|confirm [--store <absolute-directory>]
  dtw --help
  dtw --version

Every execution names an app identifier, such as com.google.Chrome.
Native providers: macOS, Windows, and Linux X11.
Linux requires a local X11 session (Wayland and XWayland are unsupported).
Headless callers use the active, unlocked, authorized default X11 desktop.";

fn run(args: &[String]) -> Result<(), WireError> {
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] | ["--help" | "-h"] | ["app"] | ["app", "--help" | "-h"] => println!("{HELP}"),
        ["--version" | "-V"] => println!("dtw {}", env!("CARGO_PKG_VERSION")),
        [command @ ("package" | "setup"), ..] => {
            let (result, code) = if *command == "setup" {
                (desktop_world::package::run_setup(&args[1..]), "setup_error")
            } else {
                (desktop_world::package::run(&args[1..]), "package_error")
            };
            let value = result.map_err(|error| WireError {
                code: code.into(),
                message: error.message,
                details: error.details.map(|details| *details),
            })?;
            println!("{value}");
        }
        ["app", ..] => return app_protocol::run(&args[1..]),
        ["mcp", ..] => return app_protocol::run(args),
        _ => {
            return Err(WireError {
                details: None,
                code: "invalid_arguments".into(),
                message: "Unknown command; use dtw --help for the app-scoped entry".into(),
            })
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    #[cfg(unix)]
    desktop_world::backends::record_launch_path();
    // Bootstrap capability discovery and version reporting only read compiled metadata.
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    let metadata_only = match first.as_deref().and_then(std::ffi::OsStr::to_str) {
        Some("--help" | "-h" | "--version" | "-V") => args.next().is_none(),
        Some("setup") => args
            .map(|arg| arg.into_string().ok())
            .collect::<Option<Vec<_>>>()
            .is_some_and(|args| desktop_world::package::setup_wants_help(&args)),
        _ => false,
    };
    // Runtime and worker processes independently protect their own packages.
    let _package_lease = match if metadata_only {
        Ok(None)
    } else {
        desktop_world::package::runtime_lease()
    } {
        Ok(lease) => lease,
        Err(error) => {
            eprintln!(
                "{}",
                Reply::error(WireError {
                    code: "package_unavailable".into(),
                    message: error.message,
                    details: error.details.map(|details| *details)
                })
                .data
            );
            return ExitCode::from(2);
        }
    };
    #[cfg(target_os = "macos")]
    if desktop_world::backends::macos::overlay_worker_entry()
        || desktop_world::backends::macos::worker_entry()
    {
        return ExitCode::SUCCESS;
    }
    #[cfg(target_os = "windows")]
    if desktop_world::backends::windows::worker_entry() {
        return ExitCode::SUCCESS;
    }
    #[cfg(target_os = "linux")]
    if desktop_world::backends::linux::worker_entry() {
        return ExitCode::SUCCESS;
    }
    match run(&std::env::args().skip(1).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}", Reply::error(error).data);
            ExitCode::from(2)
        }
    }
}
