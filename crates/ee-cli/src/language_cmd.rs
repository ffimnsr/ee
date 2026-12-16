//! Language-list diagnostics helpers.

use serde::Serialize;
use xi_core_lib::runtime_loader::{
    RuntimeGrammarHealth, RuntimeLanguageQuerySummary, RuntimeQueryHealth, RuntimeQueryKind,
    with_default_runtime_loader_mut,
};

/// One currently available (loaded) tree-sitter grammar and its query state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct AvailableGrammar {
    pub(crate) language_id: String,
    pub(crate) display_name: String,
    pub(crate) loaded_queries: Vec<String>,
    pub(crate) errored_queries: Vec<String>,
}

/// Filter runtime language diagnostics down to grammars that are actually
/// available right now (hiding missing/unresolved entries and missing queries).
pub(crate) fn collect_available_grammars(
    diagnostics: &[RuntimeLanguageQuerySummary],
) -> Vec<AvailableGrammar> {
    let mut available: Vec<AvailableGrammar> = diagnostics
        .iter()
        .filter(|lang| matches!(lang.grammar_status, RuntimeGrammarHealth::Loaded))
        .map(|lang| {
            let mut loaded_queries = Vec::new();
            let mut errored_queries = Vec::new();
            for qr in &lang.query_reports {
                let kind = query_kind_label(qr.kind).to_string();
                match qr.status {
                    RuntimeQueryHealth::Loaded => loaded_queries.push(kind),
                    RuntimeQueryHealth::Error(_) => errored_queries.push(kind),
                    RuntimeQueryHealth::Missing | RuntimeQueryHealth::Unsupported => {}
                }
            }
            AvailableGrammar {
                language_id: lang.language_name.clone(),
                display_name: lang.display_name.clone(),
                loaded_queries,
                errored_queries,
            }
        })
        .collect();
    available.sort_by(|left, right| {
        left.display_name
            .to_ascii_lowercase()
            .cmp(&right.display_name.to_ascii_lowercase())
            .then_with(|| left.language_id.cmp(&right.language_id))
    });
    available
}

/// Inspect the default runtime loader and return only currently loaded grammars.
pub(crate) fn available_grammars() -> Vec<AvailableGrammar> {
    let diagnostics = with_default_runtime_loader_mut(|loader| loader.language_query_diagnostics());
    collect_available_grammars(&diagnostics)
}

pub(crate) fn query_kind_label(kind: RuntimeQueryKind) -> &'static str {
    match kind {
        RuntimeQueryKind::Highlights => "highlights",
        RuntimeQueryKind::Injections => "injections",
        RuntimeQueryKind::Locals => "locals",
        RuntimeQueryKind::Tags => "tags",
        RuntimeQueryKind::Textobjects => "textobjects",
        RuntimeQueryKind::Indents => "indents",
        RuntimeQueryKind::Folds => "folds",
        RuntimeQueryKind::Rainbows => "rainbows",
    }
}
