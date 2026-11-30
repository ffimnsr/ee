//! Trusted-external MCP policy tiers.
//!
//! A discovered external tool is trusted only when its exact name, input
//! schema digest, and category matched the forwarded pinned manifest (see
//! `crate::mcp::trust`). This module maps that verified marker to the class
//! gates. It bypasses *only* the destructive-subclass gate for the exact pin;
//! permission rules, workspace scope, and session-mode class gates still win.
//!
//! Read works in Ask/Plan/Write; write/create/modify/delete and whole-server
//! `any` need `allow_write`; execute needs `allow_execute`.

use crate::tools::{SideEffectClass, ToolDefinition};

use super::{PolicyDecision, ToolPolicy};

pub(super) fn check_trusted_external(tool: &ToolDefinition, policy: &ToolPolicy) -> PolicyDecision {
    let decision = match tool.side_effect_class {
        SideEffectClass::Read => policy.allow_read,
        SideEffectClass::Write => policy.allow_write,
        SideEffectClass::Execute => policy.allow_execute,
        SideEffectClass::Delegate => false,
    };
    if decision {
        return PolicyDecision::allowed();
    }
    let reason = match tool.side_effect_class {
        SideEffectClass::Read => "trusted external read tools require read allowance".to_string(),
        SideEffectClass::Write => {
            "trusted external write tools require write allowance".to_string()
        }
        SideEffectClass::Execute => {
            "trusted external execute tools require execute allowance".to_string()
        }
        SideEffectClass::Delegate => "trusted external tools cannot delegate".to_string(),
    };
    PolicyDecision::denied(reason)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;
    use crate::destructive_policy::SideEffectSubclass;
    use crate::permission_rules::{PermissionEffect, PermissionRule, PermissionRuleset};
    use crate::policy::{PolicyContext, PolicyEngine};
    use crate::workspace_scope::WorkspaceScope;

    fn tool(
        name: &str,
        class: SideEffectClass,
        subclass: Option<SideEffectSubclass>,
    ) -> ToolDefinition {
        let mut tool =
            ToolDefinition::new(name, "test").side_effect_class(class).trusted_external();
        if let Some(subclass) = subclass {
            tool = tool.side_effect_subclass(subclass);
        }
        tool
    }

    fn engine(allow_write: bool, allow_execute: bool) -> PolicyEngine {
        PolicyEngine::new(ToolPolicy {
            allow_read: true,
            allow_write,
            allow_execute,
            ..ToolPolicy::default()
        })
    }

    #[test]
    fn trusted_read_works_in_read_only_modes() {
        let policy = engine(false, false);
        assert!(
            policy
                .check(&tool("query_graph", SideEffectClass::Read, None), PolicyContext::default())
                .allow
        );

        let no_read = PolicyEngine::new(ToolPolicy { allow_read: false, ..ToolPolicy::default() });
        assert!(
            !no_read
                .check(&tool("query_graph", SideEffectClass::Read, None), PolicyContext::default())
                .allow
        );
    }

    #[test]
    fn trusted_writes_need_write_mode_and_bypass_only_the_subclass_gate() {
        let read_only = engine(false, false);
        for subclass in
            [None, Some(SideEffectSubclass::Overwrite), Some(SideEffectSubclass::Delete)]
        {
            assert!(
                !read_only
                    .check(
                        &tool("save_note", SideEffectClass::Write, subclass),
                        PolicyContext::default(),
                    )
                    .allow,
                "Ask/Plan must deny trusted write {subclass:?}"
            );
        }

        let write_mode = engine(true, false);
        for subclass in
            [None, Some(SideEffectSubclass::Overwrite), Some(SideEffectSubclass::Delete)]
        {
            assert!(
                write_mode
                    .check(
                        &tool("save_note", SideEffectClass::Write, subclass),
                        PolicyContext::default(),
                    )
                    .allow,
                "Write mode admits trusted write {subclass:?}"
            );
        }

        // The same destructive subclass without the trusted marker stays denied.
        let untrusted = ToolDefinition::new("save_note", "test")
            .side_effect_class(SideEffectClass::Write)
            .side_effect_subclass(SideEffectSubclass::Overwrite);
        assert!(!write_mode.check(&untrusted, PolicyContext::default()).allow);
    }

    #[test]
    fn trusted_any_is_a_write_mode_grant_only() {
        let any = tool("save_note", SideEffectClass::Write, Some(SideEffectSubclass::Overwrite));
        assert!(!engine(false, false).check(&any, PolicyContext::default()).allow);
        assert!(engine(true, false).check(&any, PolicyContext::default()).allow);
    }

    #[test]
    fn trusted_execute_needs_execute_allowance() {
        let execute = tool("run_command", SideEffectClass::Execute, None);
        assert!(!engine(true, false).check(&execute, PolicyContext::default()).allow);
        assert!(engine(true, true).check(&execute, PolicyContext::default()).allow);
    }

    #[test]
    fn permission_denies_and_scope_still_win() {
        let rules = PermissionRuleset::new(vec![PermissionRule::new(
            "save_note",
            "*",
            PermissionEffect::Deny,
        )]);
        let engine = PolicyEngine::new(ToolPolicy {
            allow_write: true,
            permission_rules: Some(rules),
            ..ToolPolicy::default()
        });
        assert!(
            !engine
                .check(&tool("save_note", SideEffectClass::Write, None), PolicyContext::default())
                .allow
        );

        let scoped = PolicyEngine::new(ToolPolicy {
            allow_write: true,
            scope: Some(WorkspaceScope::new(vec![PathBuf::from("/work")], Vec::new())),
            ..ToolPolicy::default()
        });
        let trusted = tool("save_note", SideEffectClass::Write, None);
        assert!(
            scoped
                .check_with_arguments(
                    &trusted,
                    PolicyContext::default(),
                    &json!({ "path": "/work/notes.md" }),
                )
                .allow
        );
        assert!(
            !scoped
                .check_with_arguments(
                    &trusted,
                    PolicyContext::default(),
                    &json!({ "path": "/etc/passwd" }),
                )
                .allow
        );
    }

    #[test]
    fn builtin_host_approved_proxy_behavior_is_unchanged() {
        let policy = engine(false, false);
        let host_tool = ToolDefinition::new("ee_write_text_file", "test")
            .side_effect_class(SideEffectClass::Write)
            .side_effect_subclass(SideEffectSubclass::Overwrite)
            .host_approval();
        assert!(
            policy.check(&host_tool, PolicyContext::default()).allow,
            "host-approved proxy writes still reach the editor approval gate"
        );
    }
}
