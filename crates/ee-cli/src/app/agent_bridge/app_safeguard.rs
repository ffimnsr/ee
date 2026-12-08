//! `impl App`: built-in approval safeguards.
//!
//! Typed request-field checks stay the primary authority for destructive
//! commands and protected paths. The shared summary block adds credential
//! detection plus a simple-command destructive fallback; protected-path
//! prompts stay overridable so a deliberate one-off external write is not
//! turned into a permanent hard denial.

use std::path::Path;

use ee_agent_protocol::{ApprovalRiskClass, HardBlockCategory, inspect_arguments};

use crate::policy::{
    ARGUMENT_SUMMARY_RULE_ID, CATASTROPHIC_DELETE_RULE_ID, SafeguardCategory, SafeguardMatch,
    inspect_path_escape, inspect_protected_state_path, inspect_special_file,
    inspect_terminal_command,
};

use super::approval::ApprovalKind;
use super::prompt::ApprovalPrompt;

use super::super::*;

/// Whether the approval carries one unquoted terminal command with no shell
/// composition characters.
fn is_simple_command(prompt: &ApprovalPrompt) -> bool {
    let ApprovalKind::TerminalCreate { request } = &prompt.kind else {
        return false;
    };
    let composed =
        request.command.chars().chain(request.args.iter().flat_map(|argument| argument.chars()));
    !composed.into_iter().any(|ch| {
        matches!(
            ch,
            '\'' | '"' | '\\' | '|' | '&' | ';' | '<' | '>' | '(' | ')' | '`' | '$' | '\n' | '\r'
        )
    })
}

impl App {
    /// Runs application-owned safeguards against raw typed request fields before
    /// configurable policy. Returned metadata is redacted and versioned.
    pub(super) fn built_in_safeguard_for_prompt(
        &self,
        prompt: &ApprovalPrompt,
    ) -> Option<SafeguardMatch> {
        self.typed_built_in_safeguard_for_prompt(prompt)
            .or_else(|| self.argument_summary_safeguard(prompt))
    }

    /// Shared summary hard block used by both the editor bridge and the
    /// orchestrator approval classifier. It is a fallback behind the typed
    /// checks so the more specific safeguard reason always wins.
    fn argument_summary_safeguard(&self, prompt: &ApprovalPrompt) -> Option<SafeguardMatch> {
        let (class, arguments) = match &prompt.kind {
            ApprovalKind::TerminalCreate { request } => {
                let mut command = vec![serde_json::Value::String(request.command.clone())];
                command.extend(request.args.iter().cloned().map(serde_json::Value::String));
                (ApprovalRiskClass::Execute, serde_json::json!({ "command": command }))
            }
            ApprovalKind::Write { path, .. } => {
                (ApprovalRiskClass::Write, serde_json::json!({ "path": path }))
            }
            ApprovalKind::WriteBatch { writes, .. } => (
                ApprovalRiskClass::Write,
                serde_json::json!({ "paths": writes.iter().map(|write| &write.path).collect::<Vec<_>>() }),
            ),
            ApprovalKind::Filesystem { operation } => {
                use crate::app::agent_filesystem::FilesystemOperation;
                let paths: Vec<&Path> = match operation {
                    FilesystemOperation::CreateDirectory { path }
                    | FilesystemOperation::DeletePath { path } => vec![path],
                    FilesystemOperation::CopyPath { source, destination }
                    | FilesystemOperation::MovePath { source, destination } => {
                        vec![source, destination]
                    }
                };
                (ApprovalRiskClass::Write, serde_json::json!({ "paths": paths }))
            }
            ApprovalKind::WorkspaceMemoryApproval { .. }
            | ApprovalKind::Network { .. }
            | ApprovalKind::ExternalRead { .. } => return None,
        };
        let block = inspect_arguments(class, &arguments)?;
        match block.category {
            HardBlockCategory::CredentialAssignment => Some(SafeguardMatch::new(
                ARGUMENT_SUMMARY_RULE_ID,
                SafeguardCategory::ArgumentSummary,
            )),
            // The typed path checks own protected-path prompts and preserves
            // the user's ability to approve a one-off external mutation; the
            // shared summary catalog is quote-unaware and must not turn those
            // prompts into non-overridable denials.
            HardBlockCategory::ProtectedPath => None,
            // The shared destructive matcher is substring based. Trust it only
            // for a single simple command, where the quote-aware typed parser
            // has nothing more specific to say; complex shell text keeps
            // prompting instead of being denied on a quoted phrase.
            HardBlockCategory::DestructiveCommand => {
                is_simple_command(prompt).then_some(SafeguardMatch::new(
                    CATASTROPHIC_DELETE_RULE_ID,
                    SafeguardCategory::CatastrophicDeletion,
                ))
            }
        }
    }

    fn typed_built_in_safeguard_for_prompt(
        &self,
        prompt: &ApprovalPrompt,
    ) -> Option<SafeguardMatch> {
        match &prompt.kind {
            ApprovalKind::TerminalCreate { request } => {
                let default_cwd = self.current_workspace_root();
                let cwd = request.cwd.as_deref().unwrap_or(&default_cwd);
                inspect_terminal_command(
                    &request.command,
                    &request.args,
                    cwd,
                    &self.canonical_workspace_roots(),
                    dirs::home_dir().as_deref(),
                    &self.protected_state_paths(),
                )
            }
            ApprovalKind::Write { path, .. } => self.inspect_mutation_path(path),
            ApprovalKind::WriteBatch { writes, .. } => {
                writes.iter().find_map(|write| self.inspect_mutation_path(&write.path))
            }
            ApprovalKind::Filesystem { operation } => {
                use crate::app::agent_filesystem::FilesystemOperation;
                let roots = self.canonical_workspace_roots();
                let paths: Vec<&Path> = match operation {
                    FilesystemOperation::CreateDirectory { path }
                    | FilesystemOperation::DeletePath { path } => vec![path],
                    FilesystemOperation::CopyPath { source, destination }
                    | FilesystemOperation::MovePath { source, destination } => {
                        vec![source, destination]
                    }
                };
                if matches!(operation, FilesystemOperation::DeletePath { .. })
                    && paths.iter().any(|path| {
                        std::fs::canonicalize(path)
                            .ok()
                            .is_some_and(|candidate| roots.contains(&candidate))
                    })
                {
                    return Some(SafeguardMatch::new(
                        CATASTROPHIC_DELETE_RULE_ID,
                        SafeguardCategory::CatastrophicDeletion,
                    ));
                }
                paths.into_iter().find_map(|path| self.inspect_mutation_path(path))
            }
            ApprovalKind::WorkspaceMemoryApproval { .. }
            | ApprovalKind::Network { .. }
            | ApprovalKind::ExternalRead { .. } => None,
        }
    }

    fn inspect_mutation_path(&self, path: &Path) -> Option<SafeguardMatch> {
        inspect_protected_state_path(path, &self.protected_state_paths())
            .or_else(|| inspect_special_file(path))
            .or_else(|| inspect_path_escape(path, &self.canonical_workspace_roots()))
    }
}
