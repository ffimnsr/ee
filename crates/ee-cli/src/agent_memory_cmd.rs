//! `ee do agent memory` — unified inspection and lifecycle for the durable
//! workspace store plus the adjacent notes, curated-memory, and experience
//! stores the agent prompt uses.

use std::sync::Arc;

use ee_agent_host::{
    AgentManager, AgentManagerConfig, DenyAllHandler, WorkspaceMemoryMutationApproval,
};

use crate::args::{
    AgentMemoryClearArgs, AgentMemoryCommands, AgentMemoryCuratedAction, AgentMemoryCuratedArgs,
    AgentMemoryExperienceAction, AgentMemoryExperienceArgs, AgentMemoryExportArgs,
    AgentMemoryForgetArgs, AgentMemoryImportArgs, AgentMemoryListArgs, AgentMemoryNotesAction,
    AgentMemoryNotesArgs, AgentMemoryShowArgs,
};
use crate::config::WorkspaceMemorySettings;

pub(crate) fn run(command: AgentMemoryCommands) -> Result<(), String> {
    let config = crate::config::load_config(None);
    let settings = config.agents.workspace_memory.clone();
    let manager = build_manager(&settings)?;
    let notes = notes_status(&settings);
    run_with_manager(command, &manager, &settings, notes)
}

fn build_manager(settings: &WorkspaceMemorySettings) -> Result<AgentManager, String> {
    let roots = std::env::current_dir()
        .ok()
        .and_then(|path| crate::workspace_root::resolve_existing_workspace_root(&path).ok())
        .into_iter()
        .collect::<Vec<_>>();
    let host_config = settings.to_host_config(roots);
    let (events, _events_rx) = tokio::sync::mpsc::unbounded_channel();
    Ok(AgentManager::new(
        AgentManagerConfig { workspace_memory: host_config, ..AgentManagerConfig::default() },
        Arc::new(DenyAllHandler),
        events,
    ))
}

fn notes_status(settings: &WorkspaceMemorySettings) -> crate::app::agent_knowledge::NotesStatus {
    crate::app::agent_knowledge::ProjectKnowledge::new(
        crate::app::agent_knowledge::notes_persist_path(settings.persist_notes),
    )
    .status()
}

fn run_with_manager(
    command: AgentMemoryCommands,
    manager: &AgentManager,
    settings: &WorkspaceMemorySettings,
    notes: crate::app::agent_knowledge::NotesStatus,
) -> Result<(), String> {
    match command {
        AgentMemoryCommands::Status { json } => status(manager, settings, notes, json),
        AgentMemoryCommands::List(args) => list(manager, args),
        AgentMemoryCommands::Prune => {
            let result = manager
                .workspace_memory_prune_approved(WorkspaceMemoryMutationApproval::Approved)
                .map_err(|error| error.to_string())?;
            println!("pruned {} expired or retained record(s)", result.affected);
            Ok(())
        }
        AgentMemoryCommands::Clear(args) => clear(manager, args),
        AgentMemoryCommands::Show(args) => show(manager, args),
        AgentMemoryCommands::Forget(args) => forget(manager, args),
        AgentMemoryCommands::Retract(args) => retract(manager, args),
        AgentMemoryCommands::Export(args) => export(manager, args),
        AgentMemoryCommands::Import(args) => import(manager, args),
        AgentMemoryCommands::Notes(args) => notes_store(args, settings),
        AgentMemoryCommands::Curated(args) => curated(args),
        AgentMemoryCommands::Experience(args) => experience(args),
    }
}

fn status(
    manager: &AgentManager,
    settings: &WorkspaceMemorySettings,
    notes: crate::app::agent_knowledge::NotesStatus,
    json: bool,
) -> Result<(), String> {
    let cwd = std::env::current_dir()
        .ok()
        .map(|path| crate::workspace_root::resolve_existing_workspace_root(&path).unwrap_or(path))
        .unwrap_or_default();
    let roots = canonical_roots(&cwd);
    let config_root = crate::config::xi_core_config_dir();
    if json {
        let status = manager.workspace_memory_status();
        let memories = ee_agent_orchestrator::user_memories::UserMemoryRegistry::discover(
            &cwd,
            &roots,
            config_root.as_deref(),
        );
        let (user_memories, workspace_memories) =
            memories.iter().fold((0usize, 0usize), |(user, workspace), entry| match entry.scope {
                ee_agent_orchestrator::user_memories::UserMemoryScope::User => {
                    (user + 1, workspace)
                }
                ee_agent_orchestrator::user_memories::UserMemoryScope::Workspace => {
                    (user, workspace + 1)
                }
            });
        let experience = ee_agent_orchestrator::user_experience::ExperienceRegistry::discover(
            &cwd,
            &roots,
            config_root.as_deref(),
        );
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "workspace": cwd.display().to_string(),
                "enabled": status.enabled,
                "availability": format!("{:?}", status.availability),
                "active_facts": status.active_facts,
                "active_bytes": status.active_bytes,
                "retention": {
                    "expiry_days": settings.default_expiry_days,
                    "candidate_days": settings.candidate_retention_days,
                    "stale_days": settings.stale_retention_days,
                    "superseded_days": settings.superseded_retention_days,
                },
                "session_notes": {
                    "notes": notes.notes,
                    "scopes": notes.scopes,
                    "persisted": notes.persisted,
                },
                "curated": {
                    "user": user_memories,
                    "workspace": workspace_memories,
                },
                "experience": experience.len(),
            }))
            .map_err(|error| error.to_string())?
        );
        return Ok(());
    }
    println!("{}", status_text(manager, settings, notes, &cwd, &roots, config_root.as_deref()));
    Ok(())
}

fn status_text(
    manager: &AgentManager,
    settings: &WorkspaceMemorySettings,
    notes: crate::app::agent_knowledge::NotesStatus,
    cwd: &std::path::Path,
    roots: &[std::path::PathBuf],
    config_root: Option<&std::path::Path>,
) -> String {
    let status = manager.workspace_memory_status();
    let memories =
        ee_agent_orchestrator::user_memories::UserMemoryRegistry::discover(cwd, roots, config_root);
    let mut user_memories = 0usize;
    let mut workspace_memories = 0usize;
    for entry in memories.iter() {
        match entry.scope {
            ee_agent_orchestrator::user_memories::UserMemoryScope::User => user_memories += 1,
            ee_agent_orchestrator::user_memories::UserMemoryScope::Workspace => {
                workspace_memories += 1;
            }
        }
    }
    let experience = ee_agent_orchestrator::user_experience::ExperienceRegistry::discover(
        cwd,
        roots,
        config_root,
    );
    format!(
        "workspace memory: enabled={} · availability={:?}\nactive: {} facts / {} bytes\nretention: expiry={} days · candidates={} days · stale/retracted={} days · superseded={} days\nstores: session notes: {} notes / {} scopes (persistence={}); curated markdown: {} user + {} workspace; experience: {} entries\npersistence: local ee state database keyed by canonical workspace identity; transcript content is never stored",
        status.enabled,
        status.availability,
        status.active_facts,
        status.active_bytes,
        settings.default_expiry_days,
        settings.candidate_retention_days,
        settings.stale_retention_days,
        settings.superseded_retention_days,
        notes.notes,
        notes.scopes,
        if notes.persisted { "enabled" } else { "off" },
        user_memories,
        workspace_memories,
        experience.len()
    )
}

fn canonical_roots(cwd: &std::path::Path) -> Vec<std::path::PathBuf> {
    std::fs::canonicalize(cwd).ok().into_iter().collect()
}

fn list(manager: &AgentManager, args: AgentMemoryListArgs) -> Result<(), String> {
    let limit = args.limit.max(1);
    let result = match args.query.as_deref().map(str::trim).filter(|query| !query.is_empty()) {
        Some(query) => {
            manager.workspace_memory_recall(query, limit).map_err(|error| error.to_string())?
        }
        None => manager.workspace_memory_list(limit).map_err(|error| error.to_string())?,
    };
    for fact in &result.facts {
        if args.json {
            continue;
        }
        println!(
            "{}\t{}\t{}\t{}\t{}",
            fact.key,
            fact.state,
            fact.authority,
            fact.freshness,
            bounded_value(&fact.value)
        );
    }
    if args.json {
        println!("{}", serde_json::to_string_pretty(&result).map_err(|error| error.to_string())?);
    } else {
        println!(
            "{} shown · {} total · {} omitted",
            result.facts.len(),
            result.total,
            result.omitted
        );
    }
    Ok(())
}

fn clear(manager: &AgentManager, args: AgentMemoryClearArgs) -> Result<(), String> {
    if !crate::setup_prompt::destructive_confirmed(
        args.yes,
        "Clear every stored fact in this workspace? [y/N]: ",
    )? {
        println!("cancelled");
        return Ok(());
    }
    let result = manager
        .workspace_memory_clear_approved(WorkspaceMemoryMutationApproval::Approved)
        .map_err(|error| error.to_string())?;
    println!("cleared {} fact(s) in this workspace", result.affected);
    Ok(())
}

fn show(manager: &AgentManager, args: AgentMemoryShowArgs) -> Result<(), String> {
    let fact = manager.workspace_memory_read(args.key).map_err(|error| error.to_string())?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&fact).map_err(|error| error.to_string())?);
        return Ok(());
    }
    println!("key {}", fact.key);
    println!("state {} authority {} freshness {}", fact.state, fact.authority, fact.freshness);
    println!("updated {}", fact.updated_at);
    println!("{}", bounded_value(&fact.value));
    Ok(())
}

fn forget(manager: &AgentManager, args: AgentMemoryForgetArgs) -> Result<(), String> {
    if !crate::setup_prompt::destructive_confirmed(
        args.yes,
        &format!("Delete every stored version of {}? [y/N]: ", args.key),
    )? {
        println!("cancelled");
        return Ok(());
    }
    let result = manager
        .workspace_memory_forget_approved(
            args.key.clone(),
            WorkspaceMemoryMutationApproval::Approved,
        )
        .map_err(|error| error.to_string())?;
    println!("forgot {} version(s) of {}", result.affected, args.key);
    Ok(())
}

fn retract(manager: &AgentManager, args: AgentMemoryForgetArgs) -> Result<(), String> {
    if !crate::setup_prompt::destructive_confirmed(
        args.yes,
        &format!("Retract {}? [y/N]: ", args.key),
    )? {
        println!("cancelled");
        return Ok(());
    }
    let result = manager
        .workspace_memory_retract_approved(
            args.key.clone(),
            WorkspaceMemoryMutationApproval::Approved,
        )
        .map_err(|error| error.to_string())?;
    println!("retracted {} fact(s) for {}", result.affected, args.key);
    Ok(())
}

fn export(manager: &AgentManager, args: AgentMemoryExportArgs) -> Result<(), String> {
    let export = manager
        .workspace_memory_export_approved(
            args.with_values,
            WorkspaceMemoryMutationApproval::Approved,
        )
        .map_err(|error| error.to_string())?;
    let text = serde_json::to_string_pretty(&export).map_err(|error| error.to_string())?;
    match args.output {
        Some(path) => {
            std::fs::write(&path, text.as_bytes())
                .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
            println!("exported memory to {}", path.display());
        }
        None => println!("{text}"),
    }
    Ok(())
}

fn import(manager: &AgentManager, args: AgentMemoryImportArgs) -> Result<(), String> {
    if !crate::setup_prompt::destructive_confirmed(
        args.yes,
        &format!("Import {} into this workspace? [y/N]: ", args.path.display()),
    )? {
        println!("cancelled");
        return Ok(());
    }
    let text = std::fs::read_to_string(&args.path)
        .map_err(|error| format!("cannot read {}: {error}", args.path.display()))?;
    let export = serde_json::from_str(&text)
        .map_err(|error| format!("invalid memory export {}: {error}", args.path.display()))?;
    let result = manager
        .workspace_memory_import_approved(export, WorkspaceMemoryMutationApproval::Approved)
        .map_err(|error| error.to_string())?;
    println!("imported {} fact(s) into this workspace", result.affected);
    Ok(())
}

fn notes_store(
    args: AgentMemoryNotesArgs,
    settings: &WorkspaceMemorySettings,
) -> Result<(), String> {
    let mut knowledge = crate::app::agent_knowledge::ProjectKnowledge::new(
        crate::app::agent_knowledge::notes_persist_path(settings.persist_notes),
    );
    match args.action {
        AgentMemoryNotesAction::List { json } => {
            let scopes = knowledge.scopes();
            let mut shown = 0usize;
            let mut entries = Vec::new();
            for scope in &scopes {
                let result = knowledge.read_notes(scope).map_err(|error| error.to_string())?;
                for note in &result.notes {
                    if json {
                        entries.push(serde_json::json!({
                            "scope": scope,
                            "key": note.key,
                            "bytes": note.bytes,
                            "content": note.content,
                        }));
                    } else {
                        println!(
                            "{}\t{}\t{}\t{}",
                            scope,
                            note.key,
                            note.bytes,
                            bounded_value(&note.content)
                        );
                    }
                    shown += 1;
                }
                if result.omitted_note_count > 0 && !json {
                    println!(
                        "{}\t{} more note(s) omitted by the read limit",
                        scope, result.omitted_note_count
                    );
                }
            }
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "notes": entries,
                        "scopes": scopes.len(),
                        "shown": shown,
                    }))
                    .map_err(|error| error.to_string())?
                );
            } else {
                println!("{shown} note(s) across {} scope(s)", scopes.len());
            }
            Ok(())
        }
        AgentMemoryNotesAction::Show { scope, key } => {
            let note = knowledge.read_note(&scope, &key).map_err(|error| error.to_string())?;
            println!("{scope}\t{}\t{} byte(s)", note.key, note.bytes);
            println!("{}", note.content);
            Ok(())
        }
        AgentMemoryNotesAction::Delete { scope, key, yes } => {
            if !crate::setup_prompt::destructive_confirmed(
                yes,
                &format!("Delete note {scope}/{key}? [y/N]: "),
            )? {
                println!("cancelled");
                return Ok(());
            }
            knowledge.delete_note(&scope, &key).map_err(|error| error.to_string())?;
            println!("deleted note {scope}/{key}");
            Ok(())
        }
    }
}

fn curated(args: AgentMemoryCuratedArgs) -> Result<(), String> {
    let (cwd, roots, config_root) = workspace_context();
    let registry = ee_agent_orchestrator::user_memories::UserMemoryRegistry::discover(
        &cwd,
        &roots,
        config_root.as_deref(),
    );
    match args.action {
        AgentMemoryCuratedAction::List { json } => {
            let mut entries: Vec<_> = registry.iter().collect();
            entries.sort_by(|left, right| left.name.cmp(&right.name));
            if json {
                let values = entries
                    .iter()
                    .map(|entry| {
                        serde_json::json!({
                            "name": entry.name,
                            "scope": entry.scope.as_str(),
                            "importance": entry.importance.as_str(),
                            "description": entry.description,
                        })
                    })
                    .collect::<Vec<_>>();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "entries": values,
                        "total": entries.len(),
                    }))
                    .map_err(|error| error.to_string())?
                );
                return Ok(());
            }
            for entry in &entries {
                println!(
                    "{}\t{}\t{}\t{}",
                    entry.name,
                    entry.scope.as_str(),
                    entry.importance.as_str(),
                    bounded_value(&entry.description)
                );
            }
            println!("{} curated memory entr(ies)", entries.len());
            Ok(())
        }
        AgentMemoryCuratedAction::Delete { name, scope, yes } => {
            if !crate::setup_prompt::destructive_confirmed(
                yes,
                &format!("Delete curated memory {name}? [y/N]: "),
            )? {
                println!("cancelled");
                return Ok(());
            }
            let scope = scope.as_deref().map(parse_memory_scope).transpose()?;
            let entry = ee_agent_orchestrator::user_memory_write::delete_any(
                &cwd,
                &roots,
                config_root.as_deref(),
                &name,
                scope,
            )?;
            println!("deleted curated memory {} ({})", entry.name, entry.scope.as_str());
            Ok(())
        }
    }
}

fn experience(args: AgentMemoryExperienceArgs) -> Result<(), String> {
    let (cwd, roots, config_root) = workspace_context();
    let registry = ee_agent_orchestrator::user_experience::ExperienceRegistry::discover(
        &cwd,
        &roots,
        config_root.as_deref(),
    );
    match args.action {
        AgentMemoryExperienceAction::List { domain, json } => {
            let domain = domain.as_deref();
            let mut entries: Vec<_> = registry
                .iter()
                .filter(|entry| domain.is_none_or(|domain| entry.domain == domain))
                .collect();
            entries.sort_by(|left, right| {
                left.domain.cmp(&right.domain).then_with(|| left.seq.cmp(&right.seq))
            });
            if json {
                let values = entries
                    .iter()
                    .map(|entry| {
                        serde_json::json!({
                            "domain": entry.domain,
                            "seq": entry.seq,
                            "scope": entry.scope.as_str(),
                            "confidence": entry.confidence.as_str(),
                            "task": entry.task,
                        })
                    })
                    .collect::<Vec<_>>();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "entries": values,
                        "total": entries.len(),
                    }))
                    .map_err(|error| error.to_string())?
                );
                return Ok(());
            }
            for entry in &entries {
                println!(
                    "{}\t{}\t{}\t{}\t{}",
                    entry.domain,
                    entry.seq,
                    entry.scope.as_str(),
                    entry.confidence.as_str(),
                    entry.task
                );
            }
            println!("{} experience entr(ies)", entries.len());
            Ok(())
        }
        AgentMemoryExperienceAction::Delete { domain, seq, yes } => {
            if !crate::setup_prompt::destructive_confirmed(
                yes,
                &format!("Delete experience entry {domain}/{seq}? [y/N]: "),
            )? {
                println!("cancelled");
                return Ok(());
            }
            let entry = ee_agent_orchestrator::user_experience::delete_entry(
                &cwd,
                &roots,
                config_root.as_deref(),
                &domain,
                seq,
            )?;
            println!(
                "deleted experience entry {}/{} ({})",
                entry.domain,
                entry.seq,
                entry.scope.as_str()
            );
            Ok(())
        }
    }
}

fn parse_memory_scope(
    scope: &str,
) -> Result<ee_agent_orchestrator::user_memories::UserMemoryScope, String> {
    match scope.trim().to_ascii_lowercase().as_str() {
        "user" => Ok(ee_agent_orchestrator::user_memories::UserMemoryScope::User),
        "workspace" => Ok(ee_agent_orchestrator::user_memories::UserMemoryScope::Workspace),
        other => Err(format!("memory scope must be \"user\" or \"workspace\", got {other:?}")),
    }
}

fn workspace_context() -> (std::path::PathBuf, Vec<std::path::PathBuf>, Option<std::path::PathBuf>)
{
    let cwd = std::env::current_dir()
        .ok()
        .map(|path| crate::workspace_root::resolve_existing_workspace_root(&path).unwrap_or(path))
        .unwrap_or_default();
    let roots = canonical_roots(&cwd);
    (cwd, roots, crate::config::xi_core_config_dir())
}

fn bounded_value(value: &str) -> String {
    const MAX_CHARS: usize = 200;
    if value.chars().count() <= MAX_CHARS {
        return value.replace(['\n', '\r'], " ");
    }
    let mut text = value.chars().take(MAX_CHARS).collect::<String>();
    text.push('…');
    text.replace(['\n', '\r'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::WorkspaceMemorySettings;
    use tempfile::tempdir;

    fn manager_with_memory(temp: &tempfile::TempDir) -> AgentManager {
        use ee_agent_host::WorkspaceMemoryHostConfig;

        let root = temp.path().join("workspace");
        std::fs::create_dir_all(&root).unwrap();
        let (events, _events_rx) = tokio::sync::mpsc::unbounded_channel();
        AgentManager::new(
            AgentManagerConfig {
                workspace_memory: WorkspaceMemoryHostConfig {
                    enabled: true,
                    trusted_roots: vec![root],
                    database_path: Some(temp.path().join("memory.sqlite3")),
                    ..WorkspaceMemoryHostConfig::default()
                },
                ..AgentManagerConfig::default()
            },
            Arc::new(DenyAllHandler),
            events,
        )
    }

    #[test]
    fn status_list_prune_and_clear_cover_every_store() {
        let temp = tempdir().unwrap();
        let manager = manager_with_memory(&temp);
        manager
            .workspace_memory_remember_approved(
                "build.command",
                "cargo test --quiet",
                WorkspaceMemoryMutationApproval::Approved,
            )
            .unwrap();
        let settings = WorkspaceMemorySettings { enabled: true, ..Default::default() };
        let notes = crate::app::agent_knowledge::NotesStatus {
            scopes: 1,
            notes: 2,
            bytes: 12,
            persisted: true,
        };

        run_with_manager(AgentMemoryCommands::Status { json: false }, &manager, &settings, notes)
            .unwrap();
        run_with_manager(
            AgentMemoryCommands::List(AgentMemoryListArgs { limit: 10, query: None, json: false }),
            &manager,
            &settings,
            notes,
        )
        .unwrap();
        run_with_manager(
            AgentMemoryCommands::List(AgentMemoryListArgs {
                limit: 10,
                query: Some(String::from("cargo")),
                json: false,
            }),
            &manager,
            &settings,
            notes,
        )
        .unwrap();
        run_with_manager(AgentMemoryCommands::Prune, &manager, &settings, notes).unwrap();
        run_with_manager(
            AgentMemoryCommands::Clear(AgentMemoryClearArgs { yes: true }),
            &manager,
            &settings,
            notes,
        )
        .unwrap();
        assert_eq!(manager.workspace_memory_status().active_facts, 0);
    }

    #[test]
    fn status_bridges_curated_markdown_memories_and_experience() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let config = temp.path().join("config");
        std::fs::create_dir_all(workspace.join(".agents").join("memories")).unwrap();
        std::fs::create_dir_all(config.join("memories")).unwrap();
        std::fs::write(
            workspace.join(".agents").join("memories").join("project.md"),
            "---\nimportance: high\n---\nUse small diffs.\n",
        )
        .unwrap();
        std::fs::write(
            config.join("memories").join("personal.md"),
            "---\nimportance: normal\n---\nPrefer quiet tests.\n",
        )
        .unwrap();
        let manager = manager_with_memory(&temp);
        let text = status_text(
            &manager,
            &WorkspaceMemorySettings::default(),
            crate::app::agent_knowledge::NotesStatus::default(),
            &workspace,
            std::slice::from_ref(&workspace),
            Some(&config),
        );
        assert!(text.contains("curated markdown: 1 user + 1 workspace"), "{text}");
        assert!(text.contains("experience: 0 entries"), "{text}");
    }

    #[test]
    fn show_export_import_and_forget_cover_cli_crud() {
        let temp = tempdir().unwrap();
        let manager = manager_with_memory(&temp);
        manager
            .workspace_memory_remember_approved(
                "build.command",
                "cargo test --quiet",
                WorkspaceMemoryMutationApproval::Approved,
            )
            .unwrap();
        let settings = WorkspaceMemorySettings { enabled: true, ..Default::default() };
        let notes = crate::app::agent_knowledge::NotesStatus::default();
        run_with_manager(
            AgentMemoryCommands::Show(AgentMemoryShowArgs {
                key: String::from("build.command"),
                json: false,
            }),
            &manager,
            &settings,
            notes,
        )
        .unwrap();
        let export_path = temp.path().join("memory.json");
        run_with_manager(
            AgentMemoryCommands::Export(AgentMemoryExportArgs {
                output: Some(export_path.clone()),
                with_values: true,
            }),
            &manager,
            &settings,
            notes,
        )
        .unwrap();
        run_with_manager(
            AgentMemoryCommands::Clear(AgentMemoryClearArgs { yes: true }),
            &manager,
            &settings,
            notes,
        )
        .unwrap();
        run_with_manager(
            AgentMemoryCommands::Import(AgentMemoryImportArgs { path: export_path, yes: true }),
            &manager,
            &settings,
            notes,
        )
        .unwrap();
        assert_eq!(manager.workspace_memory_status().active_facts, 1);
        run_with_manager(
            AgentMemoryCommands::Forget(AgentMemoryForgetArgs {
                key: String::from("build.command"),
                yes: true,
            }),
            &manager,
            &settings,
            notes,
        )
        .unwrap();
        assert_eq!(manager.workspace_memory_status().active_facts, 0);
    }

    #[test]
    fn clear_requires_explicit_confirmation() {
        let temp = tempdir().unwrap();
        let manager = manager_with_memory(&temp);
        let settings = WorkspaceMemorySettings::default();
        let error = run_with_manager(
            AgentMemoryCommands::Clear(AgentMemoryClearArgs { yes: false }),
            &manager,
            &settings,
            crate::app::agent_knowledge::NotesStatus::default(),
        )
        .unwrap_err();
        assert!(error.contains("--yes"));
    }
}
