//! `impl App`: built-in approval safeguards.
//!
//! Typed request-field checks stay the primary authority for destructive
//! commands and protected paths. The shared summary block only adds credential
//! detection, which the typed checks do not cover; running the whole summary
//! here would deny harmless quoted text such as `echo 'rm -rf /'`.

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
        // Typed checks above are quote/argv aware for catastrophic commands and
        // protected paths. Only the credential summary is additive here.
        match block.category {
            HardBlockCategory::CredentialAssignment => Some(SafeguardMatch::new(
                ARGUMENT_SUMMARY_RULE_ID,
                SafeguardCategory::ArgumentSummary,
            )),
            HardBlockCategory::ProtectedPath | HardBlockCategory::DestructiveCommand => None,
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
