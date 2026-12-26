//! Native X11 provider with bounded window, capture and foreground input support.
use super::native_client::{self, Platform as PlatformContract};
use crate::computer::{Capability, Error};
mod client_pid;
mod native;
pub(super) mod session;
mod worker;
pub use native_client::AppInfo;
pub use worker::worker_entry;
pub struct Platform;
pub type NativeBackend = native_client::NativeBackend<Platform>;
impl PlatformContract for Platform {
    const ID: &'static str = "dtw-linux-x11-experimental";
    const SINGLE_WINDOW_SELECTOR_WRITES: bool = cfg!(feature = "next-native");
    const COVERAGE: &'static str = if cfg!(feature = "next-native") {
        "local X11/EWMH inventory with XRes PID proof, visible client pixels, XTest foreground input, single-window AT-SPI actions, optional two-window AT-SPI reads and restricted XDG application startup"
    } else {
        "local X11/EWMH window inventory with XRes PID proof, visible client pixels, XTest foreground input, bounded single-window AT-SPI semantics and restricted XDG application startup"
    };
    const CONDITIONS: &'static [&'static str] = &[
        "requires a local X11 DISPLAY, EWMH window manager, XRes 1.2, XInput 2 and XTest",
        "Wayland and XWayland are unsupported",
        "capture requires an unobstructed client window; app quit is unsupported",
        "launch is limited to trusted absolute ELF paths in XDG entries; trusted /usr/share/applications entries also allow /usr/bin bare names and one trailing %f/%F/%u/%U",
        "text uses keyboard group zero and may temporarily borrow empty non-modifier keycodes for Unicode; verify insertion",
        "input establishes foreground focus and uses the shared pointer and keyboard",
        if cfg!(feature = "next-native") {
            "AT-SPI writes require a matching single X11 window. A proven pair permits only semantic inspection and readText on the local accessibility bus"
        } else {
            "AT-SPI semantics require a matching single X11 window, local accessibility bus, and toolkit support"
        },
        "pointer gestures stay within one visible client window",
    ];
    const CAPABILITIES: &'static [Capability] = &[
        Capability::Windows,
        Capability::Launch,
        Capability::Observe,
        Capability::ReadText,
        Capability::Press,
        Capability::SetValue,
        Capability::Capture,
        Capability::Click,
        Capability::Move,
        Capability::Drag,
        Capability::TypeText,
        Capability::Keypress,
        Capability::Scroll,
        Capability::Focus,
    ];
    fn worker_args() -> Result<Vec<String>, Error> {
        Ok(vec![
            "--dtw-native-worker".into(),
            std::process::id().to_string(),
        ])
    }
}
