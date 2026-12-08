//! Session-local tool approval behavior shared by the editor bridge and the
//! host-side ACP policy.
//!
//! This controls only whether the UI approval dialog is shown. It never
//! bypasses request validation, workspace boundaries, revision checks, or ACP
//! permission and elicitation prompts, and it is distinct from the orchestrator
//! host-approval capability (`ask`/`never`) and the approval classifier setting
//! (`off`/`auto`).

use serde::{Deserialize, Serialize};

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

/// Whether the approval classifier is enabled.
///
/// Disabled by default. `off`, `none`, `disabled`, and an empty value are all
/// accepted as disabled; unknown values fail closed to `Off` through
/// [`Self::parse_or_off`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalClassifierMode {
    /// Disabled; the host prompt always decides.
    #[default]
    Off,
    /// Enabled; low-risk calls may auto-approve.
    Auto,
}

impl ApprovalClassifierMode {
    /// Parses `off`, `none`, `disabled`, or `auto`. Unknown values are `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "disabled" | "" => Some(Self::Off),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }

    /// Parses with a fail-closed default: any unknown or empty value is `Off`.
    #[must_use]
    pub fn parse_or_off(value: &str) -> Self {
        Self::parse(value).unwrap_or(Self::Off)
    }

    /// Whether classification is enabled.
    #[must_use]
    pub const fn is_enabled(self) -> bool {
        matches!(self, Self::Auto)
    }

    /// Stable lowercase label for status output and config comments.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
        }
    }
}
