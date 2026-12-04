//! Canonical agent-mode vocabulary shared by the host gate, the editor policy,
//! and status output.
//!
//! ACP advertises mode ids without capability flags, so ee classifies the
//! active id into one read-only contract. Built-in `ask` and `plan` are
//! read-only; `write` is writable. Any other advertised id is unclassified and
//! fails closed for implicit side effects until it is listed in
//! `agents.read_only_modes`. An explicit empty list is the documented opt-out:
//! every advertised mode then permits trusted auto-approval.

use std::collections::BTreeSet;

/// Built-in read-only mode id.
pub const ASK_MODE_ID: &str = "ask";
/// Built-in planning mode id (read-only as well).
pub const PLAN_MODE_ID: &str = "plan";
/// Built-in writable mode id.
pub const WRITE_MODE_ID: &str = "write";

/// Modes the built-in orchestrator advertises and ee classifies without
/// configuration.
pub const BUILTIN_MODE_IDS: [&str; 3] = [ASK_MODE_ID, PLAN_MODE_ID, WRITE_MODE_ID];

/// Whether one advertised mode id permits implicit side effects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeReadOnlyClass {
    ReadOnly,
    Writable,
    /// Custom provider id with no capability contract yet.
    Unclassified,
}

impl ModeReadOnlyClass {
    /// Stable label used by status surfaces.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::Writable => "writable",
            Self::Unclassified => "unclassified",
        }
    }
}

/// Where the classification came from; status prints this next to the class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeClassificationSource {
    /// Built-in `ask`/`plan`/`write` contract.
    Builtin,
    /// `agents.read_only_modes` listed this id.
    Config,
    /// `agents.read_only_modes` is explicitly empty: every id is writable.
    EmptyConfig,
    /// Advertised custom id with no matching rule.
    Unclassified,
    /// The provider advertises no mode state; the agent backend decides.
    NotAdvertised,
}

impl ModeClassificationSource {
    /// Stable label used by status surfaces.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Config => "config",
            Self::EmptyConfig => "config empty",
            Self::Unclassified => "unclassified",
            Self::NotAdvertised => "not advertised",
        }
    }
}

/// Single per-session capability descriptor used by every trusted path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeClassification {
    /// Classified read-only contract.
    pub class: ModeReadOnlyClass,
    /// Where the classification came from.
    pub source: ModeClassificationSource,
}

impl ModeClassification {
    /// Trusted write and terminal auto-approval need an explicit writable
    /// contract. Unclassified custom ids fail closed; a provider that
    /// advertises no mode keeps today's behavior because its backend already
    /// decides which tools exist.
    #[must_use]
    pub fn permits_trusted_side_effects(&self) -> bool {
        matches!(self.class, ModeReadOnlyClass::Writable)
    }

    /// Pinned server grants dispatch only after a writable mode is known.
    #[must_use]
    pub fn permits_server_grant(&self) -> bool {
        self.permits_trusted_side_effects()
            && self.source != ModeClassificationSource::NotAdvertised
    }
}

/// Classifies one active mode id against the built-in contract and the
/// configured override list.
#[must_use]
pub fn classify(mode_id: Option<&str>, read_only_modes: &BTreeSet<String>) -> ModeClassification {
    let Some(mode) = mode_id.map(str::trim).filter(|mode| !mode.is_empty()) else {
        return ModeClassification {
            class: ModeReadOnlyClass::Writable,
            source: ModeClassificationSource::NotAdvertised,
        };
    };
    if read_only_modes.is_empty() {
        return ModeClassification {
            class: ModeReadOnlyClass::Writable,
            source: ModeClassificationSource::EmptyConfig,
        };
    }
    let configured = read_only_modes.iter().any(|listed| listed.eq_ignore_ascii_case(mode));
    let (class, source) = match mode.to_ascii_lowercase().as_str() {
        ASK_MODE_ID | PLAN_MODE_ID => {
            (ModeReadOnlyClass::ReadOnly, ModeClassificationSource::Builtin)
        }
        WRITE_MODE_ID if configured => {
            (ModeReadOnlyClass::ReadOnly, ModeClassificationSource::Config)
        }
        WRITE_MODE_ID => (ModeReadOnlyClass::Writable, ModeClassificationSource::Builtin),
        _ if configured => (ModeReadOnlyClass::ReadOnly, ModeClassificationSource::Config),
        _ => (ModeReadOnlyClass::Unclassified, ModeClassificationSource::Unclassified),
    };
    ModeClassification { class, source }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_only(modes: &[&str]) -> BTreeSet<String> {
        modes.iter().map(|mode| (*mode).to_string()).collect()
    }

    #[test]
    fn builtin_modes_classify_by_capability() {
        let configured = read_only(&["ask", "plan"]);
        for mode in [ASK_MODE_ID, PLAN_MODE_ID] {
            let classification = classify(Some(mode), &configured);
            assert_eq!(classification.class, ModeReadOnlyClass::ReadOnly, "{mode}");
            assert_eq!(classification.source, ModeClassificationSource::Builtin, "{mode}");
            assert!(!classification.permits_trusted_side_effects(), "{mode}");
        }
        let write = classify(Some(WRITE_MODE_ID), &configured);
        assert_eq!(write.class, ModeReadOnlyClass::Writable);
        assert_eq!(write.source, ModeClassificationSource::Builtin);
        assert!(write.permits_trusted_side_effects());
        assert!(write.permits_server_grant());
    }

    #[test]
    fn custom_unknown_mode_fails_closed() {
        let classification = classify(Some("review"), &read_only(&["ask", "plan"]));
        assert_eq!(classification.class, ModeReadOnlyClass::Unclassified);
        assert_eq!(classification.source, ModeClassificationSource::Unclassified);
        assert!(!classification.permits_trusted_side_effects());
        assert!(!classification.permits_server_grant());
    }

    #[test]
    fn config_override_admits_custom_read_only_mode() {
        let classification = classify(Some("review"), &read_only(&["review"]));
        assert_eq!(classification.class, ModeReadOnlyClass::ReadOnly);
        assert_eq!(classification.source, ModeClassificationSource::Config);
        assert!(!classification.permits_trusted_side_effects());
    }

    #[test]
    fn explicit_empty_list_is_the_documented_opt_out() {
        let classification = classify(Some("review"), &BTreeSet::new());
        assert_eq!(classification.class, ModeReadOnlyClass::Writable);
        assert_eq!(classification.source, ModeClassificationSource::EmptyConfig);
        assert!(classification.permits_trusted_side_effects());
    }

    #[test]
    fn missing_mode_keeps_agent_backend_deciding_but_blocks_server_grants() {
        let classification = classify(None, &read_only(&["ask", "plan"]));
        assert_eq!(classification.source, ModeClassificationSource::NotAdvertised);
        assert!(classification.permits_trusted_side_effects());
        assert!(
            !classification.permits_server_grant(),
            "a pinned grant never dispatches before the mode is known"
        );
    }
}
