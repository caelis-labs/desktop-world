//! The supervisor chooses a process ceiling before MCP initialization. The
//! script can only tighten it (after unresolved verification). The ceiling
//! blocks admission, never paired releases or existing worker cleanup.
use super::*;

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Impact {
    #[default]
    Standard,
    NoForeground,
    ObserveOnly,
}

impl Impact {
    pub(super) fn parse(flags: &[&str]) -> Result<Self, WireError> {
        let mut limit = Self::Standard;
        for flag in flags {
            match *flag {
                "--observe-only" => limit = Self::ObserveOnly,
                "--no-foreground" if limit != Self::ObserveOnly => limit = Self::NoForeground,
                "--no-foreground" => {}
                _ => {
                    return Err(WireError {
                        code: "invalid_arguments".into(),
                        message: "Usage: dtw mcp [--observe-only] [--no-foreground]".into(),
                        details: None,
                    })
                }
            }
        }
        Ok(limit)
    }
}

impl<B: Backend + 'static> Coordinator<B> {
    pub(super) fn input_denial(&self, id: &str, stage: &'static str) -> Option<Error> {
        let fenced = self
            .state
            .lock()
            .unwrap()
            .jobs
            .iter()
            .find(|job| job.submitted.request_id == id)
            .and_then(|job| job.script.as_ref())
            .is_some_and(|run| run.read_only);
        // Until a route is proven directed through preparation *and* commit
        // on an approved native matrix, the write allowlist stays empty.
        let (code, reason) = match (fenced, self.impact) {
            (true, _) => (
                "observation_only",
                "A prior verification is unresolved. Only non-activating reads are permitted",
            ),
            (_, Impact::ObserveOnly) => (
                "observation_only",
                "This connection permits only non-activating reads",
            ),
            (_, Impact::NoForeground) => (
                "foreground_required",
                "This connection requires proof of a non-foreground route",
            ),
            (_, Impact::Standard) => return None,
        };
        self.record_resolution(
            id,
            json!({"kind":"input_policy","stage":stage,"status":"refused"}),
        );
        Some(Error::NativeFailure {
            code: code.into(),
            message: format!("{reason} ({stage})"),
        })
    }
}
