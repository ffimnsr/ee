//! Session-local tool approval behavior shared by the editor bridge and the
//! host-side ACP policy.
//!
//! This controls only whether the UI approval dialog is shown. It never
//! bypasses request validation, workspace boundaries, revision checks, or ACP
//! permission and elicitation prompts, and it is distinct from the orchestrator
//! host-approval capability (`ask`/`never`) and the approval classifier setting
//! (`off`/`auto`).

/// How the active session answers tool approval prompts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ToolApprovalMode {
    /// Prompt for approvals normally.
    #[default]
    Default,
    /// Auto-approve eligible low-risk operations while still prompting for
    /// writes and terminal execution.
    Autopilot,
    /// Skip interactive approval; every other gate still applies.
    Bypass,
}

impl ToolApprovalMode {
    /// Stable label used by `/approval` and status output.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Autopilot => "autopilot",
            Self::Bypass => "bypass",
        }
    }
}
