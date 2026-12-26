//! DTW's app-scoped runtime and native providers.
//! Computer/Runtime invariants remain independently testable with std only.

#[cfg(feature = "acceptance-trace")]
mod acceptance_trace;

pub mod computer;
pub mod runtime;

pub mod backends;

pub mod app_protocol;
mod image_wire;

pub mod package;
