//! Dependency-free entry for the same Computer/Runtime modules shipped by DTW.
#[path = "../../cmd/dtw/src/computer/mod.rs"]
pub mod computer;
// The dependency-free checkpoint has no supervisor or JSON sink.
mod acceptance_trace {
    use crate::computer::{ActionOutcome, Error, WindowTarget};
    pub(crate) fn read<T>(
        _: &'static str,
        f: impl FnOnce() -> Result<T, Error>,
    ) -> Result<T, Error> {
        f()
    }
    pub(crate) fn now_us() -> u64 {
        0
    }
    pub(crate) struct Stage;
    pub(crate) fn stage(_: &'static str) -> Stage {
        Stage
    }
    pub(crate) fn dispatch(_: u64, _: &str, _: Option<&WindowTarget>, _: &ActionOutcome) {}
}

#[path = "../../cmd/dtw/src/runtime/mod.rs"]
pub mod runtime;
