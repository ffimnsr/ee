use super::*;
use crate::runtime_loader::{
    RuntimeLanguageConfig, RuntimeLanguageOverrides, RuntimeQueryKind,
    configure_default_runtime_loader_overrides, ensure_default_runtime_loader_has_test_grammars,
    with_default_runtime_loader_mut,
};
use std::collections::BTreeSet;

fn runtime_loader_test_guard() -> MutexGuard<'static, ()> {
    crate::runtime_loader::runtime_loader_test_guard()
}

struct RuntimeLoaderOverrideGuard;

impl RuntimeLoaderOverrideGuard {
    fn install(languages: &[&str]) -> Self {
        Self::install_with_query_language(languages, None)
    }

    fn install_with_query_language(languages: &[&str], query_language: Option<&str>) -> Self {
        let mut overrides = RuntimeLanguageOverrides::new();
        for language in languages {
            overrides.insert(
                (*language).to_string(),
                RuntimeLanguageConfig {
                    supported_query_kinds: Some(BTreeSet::from([RuntimeQueryKind::Indents])),
                    query_language: query_language.map(str::to_string),
                    ..RuntimeLanguageConfig::default()
                },
            );
        }
        configure_default_runtime_loader_overrides(
            overrides,
            RuntimeLanguageOverrides::new(),
            false,
        )
        .expect("configure runtime loader overrides");
        ensure_default_runtime_loader_has_test_grammars();
        Self
    }
}

impl Drop for RuntimeLoaderOverrideGuard {
    fn drop(&mut self) {
        let _ = configure_default_runtime_loader_overrides(
            RuntimeLanguageOverrides::new(),
            RuntimeLanguageOverrides::new(),
            false,
        );
        ensure_default_runtime_loader_has_test_grammars();
        with_default_runtime_loader_mut(|loader| {
            for language in ["rust", "json", "python", "yaml"] {
                loader.invalidate_language(language);
            }
        });
    }
}

fn install_indent_query(language: &str, query: &str) {
    with_default_runtime_loader_mut(|loader| {
        loader.invalidate_language(language);
        loader.record_query_artifact(
            language,
            RuntimeQueryKind::Indents,
            query.to_string(),
            Vec::new(),
            Vec::new(),
        );
    });
}

const BUNDLED_YAML_INDENTS_QUERY: &str = include_str!("../../../runtime/queries/yaml/indents.scm");
const BUNDLED_PYTHON_INDENTS_QUERY: &str =
    include_str!("../../../runtime/queries/python/indents.scm");

#[test]
fn yaml_indent_outcome_indents_after_key_without_value() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["yaml"]);
    install_indent_query("yaml", BUNDLED_YAML_INDENTS_QUERY);

    // `a:` (value vacant) must indent; `- a` single-line must not.
    let text = "a:\n";
    let anchor = text.find(':').expect("find colon") + 1;
    let outcome = syntax_indent_outcome_for_text(
        "yaml",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::IndentOneLevel));
}

#[test]
fn yaml_indent_outcome_does_not_indent_single_line_pair() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["yaml"]);
    install_indent_query("yaml", BUNDLED_YAML_INDENTS_QUERY);

    // `key`/`value` on the same line fails `#not-same-line?`.
    let text = "a: b\n";
    let anchor = text.find('b').expect("find value") + 1;
    let outcome = syntax_indent_outcome_for_text(
        "yaml",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::Inherit));
}

#[test]
fn yaml_indent_outcome_indents_on_multiline_pair_key_line() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["yaml"]);
    install_indent_query("yaml", BUNDLED_YAML_INDENTS_QUERY);

    let text = "a:\n  b: c\n";
    let anchor = text.find(':').expect("find colon") + 1;
    let outcome = syntax_indent_outcome_for_text(
        "yaml",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::IndentOneLevel));
}

#[test]
fn yaml_indent_outcome_keeps_indent_inside_multiline_pair() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["yaml"]);
    install_indent_query("yaml", BUNDLED_YAML_INDENTS_QUERY);

    // A new line inside the pair's body (after `b: c`) inherits the line's
    // own level; `@indent.always` must not over-indent it.
    let text = "a:\n  b: c\n";
    let anchor = text.find('c').expect("find value") + 1;
    let outcome = syntax_indent_outcome_for_text(
        "yaml",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::Inherit));
}

#[test]
fn yaml_indent_outcome_does_not_indent_single_line_sequence_item() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["yaml"]);
    install_indent_query("yaml", BUNDLED_YAML_INDENTS_QUERY);

    // `- a` fits on one line, so `#not-one-line?` rejects the match.
    let text = "- a\n";
    let anchor = text.find('a').expect("find item") + 1;
    let outcome = syntax_indent_outcome_for_text(
        "yaml",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::Inherit));
}

#[test]
fn yaml_indent_outcome_indents_on_multiline_sequence_item_key_line() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["yaml"]);
    install_indent_query("yaml", BUNDLED_YAML_INDENTS_QUERY);

    let text = "- a:\n  b: c\n";
    let anchor = text.find(':').expect("find colon") + 1;
    let outcome = syntax_indent_outcome_for_text(
        "yaml",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::IndentOneLevel));
}

#[test]
fn yaml_indent_outcome_indents_after_anchored_pair_value() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["yaml"]);
    install_indent_query("yaml", BUNDLED_YAML_INDENTS_QUERY);

    // `foo: &anchor` with a block beneath matches the anchor/tag rule.
    let text = "a: &x\n  b: 1\n";
    let anchor = text.find('x').expect("find anchor") + 1;
    let outcome = syntax_indent_outcome_for_text(
        "yaml",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::IndentOneLevel));
}

#[test]
fn yaml_indent_outcome_indents_after_tagged_pair_value() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["yaml"]);
    install_indent_query("yaml", BUNDLED_YAML_INDENTS_QUERY);

    let text = "a: !!str\n  b: 1\n";
    let anchor = text.find('r').expect("find tag end") + 1;
    let outcome = syntax_indent_outcome_for_text(
        "yaml",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::IndentOneLevel));
}

#[test]
fn yaml_indent_outcome_indents_after_block_scalar_opener() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["yaml"]);
    install_indent_query("yaml", BUNDLED_YAML_INDENTS_QUERY);

    let text = "a: |\n  x\n";
    let anchor = text.find('|').expect("find pipe") + 1;
    let outcome = syntax_indent_outcome_for_text(
        "yaml",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::IndentOneLevel));
}

#[test]
fn yaml_indent_outcome_keeps_block_scalar_content_indent() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["yaml"]);
    install_indent_query("yaml", BUNDLED_YAML_INDENTS_QUERY);

    // Lines inside the scalar are literal content: a newline there inherits
    // the line's current indent.
    let text = "a: |\n  x\n";
    let anchor = text.find('x').expect("find content") + 1;
    let outcome = syntax_indent_outcome_for_text(
        "yaml",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::Inherit));
}

#[test]
fn syntax_indent_outcome_uses_outdent_capture_before_closer() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["rust"]);
    install_indent_query("rust", "(_) @outdent");

    let text = "    }";
    let outcome =
        syntax_indent_outcome_for_text("rust", None, text, 4, DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT);

    assert_eq!(outcome, Some(IndentOutcome::DedentOneLevel));
}

#[test]
fn syntax_indent_outcome_uses_outdent_always_capture_before_closer() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["rust"]);
    install_indent_query("rust", "(_) @outdent.always");

    let text = "    }";
    let outcome =
        syntax_indent_outcome_for_text("rust", None, text, 4, DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT);

    assert_eq!(outcome, Some(IndentOutcome::DedentOneLevel));
}

#[test]
fn syntax_indent_outcome_same_line_predicate_passes_for_single_line_pair() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["yaml"]);
    install_indent_query(
        "yaml",
        "((block_mapping_pair key: (_) @key value: (_) @val (#same-line? @key @val)) @indent)",
    );

    // Positive form: key and value on the same line satisfy `#same-line?`.
    let text = "a: b\n";
    let anchor = text.find('b').expect("find value") + 1;
    let outcome = syntax_indent_outcome_for_text(
        "yaml",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::IndentOneLevel));
}

#[test]
fn syntax_indent_outcome_one_line_predicate_passes_for_single_line_item() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["yaml"]);
    install_indent_query("yaml", "((block_sequence_item) @indent (#one-line? @indent))");

    // Positive form: a single-line item satisfies `#one-line?`.
    let text = "- a\n";
    let anchor = text.find('a').expect("find item") + 1;
    let outcome = syntax_indent_outcome_for_text(
        "yaml",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::IndentOneLevel));

    // Control: the same query must reject the multi-line variant.
    let text = "- a:\n  b: c\n";
    let anchor = text.find(':').expect("find colon") + 1;
    let outcome = syntax_indent_outcome_for_text(
        "yaml",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::Inherit));
}

#[test]
fn syntax_indent_outcome_error_node_capture_indents_opening_line() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["rust"]);
    install_indent_query("rust", "(ERROR) @indent");

    // `foo(` does not recover in the rust grammar: the whole span becomes
    // one ERROR node starting on the caret line, so `@indent` fires.
    let text = "  foo(";
    let anchor = text.len();
    let outcome = syntax_indent_outcome_for_text(
        "rust",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::IndentOneLevel));
}

#[test]
fn python_indent_outcome_error_recovery_rule_indents_incomplete_def() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["python"]);
    install_indent_query("python", BUNDLED_PYTHON_INDENTS_QUERY);

    // Mid-typing `def foo(` the grammar folds everything into an ERROR
    // node; the `(ERROR . "def") @indent @extend` recovery rule keeps the
    // newline indenting.
    let text = "def foo(";
    let anchor = text.len();
    let outcome = syntax_indent_outcome_for_text(
        "python",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::IndentOneLevel));
}

#[test]
fn python_indent_outcome_regular_rules_still_fire_with_recovery_query() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["python"]);
    install_indent_query("python", BUNDLED_PYTHON_INDENTS_QUERY);

    // Regression: the added recovery rules must not disturb the normal
    // `@indent` path on a well-formed construct.
    let text = "if ok:\n    pass\n";
    let anchor = text.find(':').expect("find colon") + 1;
    let outcome = syntax_indent_outcome_for_text(
        "python",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::IndentOneLevel));
}

#[test]
fn syntax_indent_outcome_aligns_to_anchor_column() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["rust"]);
    install_indent_query("rust", "(call_expression (identifier) @anchor) @align");

    let text = "  foo()";
    let anchor = text.len(); // caret at end of the line
    let outcome = syntax_indent_outcome_for_text(
        "rust",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::AlignTo(2)));
}

#[test]
fn syntax_indent_outcome_ignores_align_without_anchor() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["rust"]);
    install_indent_query("rust", "(call_expression) @align");

    let text = "foo()";
    let anchor = text.len();
    let outcome = syntax_indent_outcome_for_text(
        "rust",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::Inherit));
}

#[test]
fn syntax_indent_outcome_indents_inside_block_without_opaque() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["rust"]);
    install_indent_query("rust", "(_) @indent");

    // The `a` node starts on the caret line, so plain `@indent` fires.
    let text = "{\n  a\n}\n";
    let anchor = text.find('a').expect("find node") + 1;
    let outcome = syntax_indent_outcome_for_text(
        "rust",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::IndentOneLevel));
}

#[test]
fn syntax_indent_outcome_opaque_suppresses_signals_inside_block() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["rust"]);
    install_indent_query("rust", "(block) @opaque\n(_) @indent");

    // Same node layout as above, but the caret line lies strictly inside
    // the opaque `block`: all signals are suppressed.
    let text = "{\n  a\n}\n";
    let anchor = text.find('a').expect("find node") + 1;
    let outcome = syntax_indent_outcome_for_text(
        "rust",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::Inherit));
}

#[test]
fn syntax_indent_outcome_opaque_does_not_suppress_opening_line() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["rust"]);
    install_indent_query("rust", "(block) @opaque\n(_) @indent");

    // The caret sits on the block's own first line: not opaque-interior,
    // so `@indent` still fires.
    let text = "{}\n";
    let anchor = 1;
    let outcome = syntax_indent_outcome_for_text(
        "rust",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::IndentOneLevel));
}

#[test]
fn syntax_indent_outcome_uses_indent_capture_for_block_open_line() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["rust"]);
    install_indent_query("rust", "(_) @indent");

    let text = "fn main() {}";
    let anchor = text.find('{').expect("find opener") + 1;
    let outcome = syntax_indent_outcome_for_text(
        "rust",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::IndentOneLevel));
}

#[test]
fn syntax_indent_outcome_uses_dedent_capture_before_closer() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["rust"]);
    install_indent_query("rust", "(_) @dedent");

    let text = "    }";
    let outcome =
        syntax_indent_outcome_for_text("rust", None, text, 4, DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT);

    assert_eq!(outcome, Some(IndentOutcome::DedentOneLevel));
}

#[test]
fn syntax_indent_outcome_returns_none_when_mode_disables_whole_doc_syntax_work() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["rust"]);
    install_indent_query("rust", "(_) @indent");

    let text: Rope = "fn main() {}".into();
    let region = SelRegion::caret(10);
    let context = SyntaxIndentContext::new("rust", None, DocumentMode::ConstrainedNormal);

    assert_eq!(syntax_indent_outcome(&text, &region, &context), None);
}

#[test]
fn syntax_indent_outcome_returns_none_when_query_missing() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install_with_query_language(
        &["rust"],
        Some("rust-missing-indent-query"),
    );
    with_default_runtime_loader_mut(|loader| loader.invalidate_language("rust"));

    let text = "fn main() {}";
    let anchor = text.find('{').expect("find opener") + 1;

    assert_eq!(
        syntax_indent_outcome_for_text(
            "rust",
            None,
            text,
            anchor,
            DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
        ),
        None
    );
}

#[test]
fn syntax_indent_outcome_supports_json_indent_query() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["json"]);
    install_indent_query("json", "(_) @indent");

    let text = "{}";
    let anchor = 1;
    let outcome = syntax_indent_outcome_for_text(
        "json",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::IndentOneLevel));
}

#[test]
fn syntax_indent_outcome_supports_python_indent_query_when_semantics_ready() {
    let _guard = runtime_loader_test_guard();
    let _override_guard = RuntimeLoaderOverrideGuard::install(&["python"]);
    install_indent_query("python", "(_) @indent");

    let text = "if ok:\n    pass\n";
    let anchor = text.find(':').expect("find colon") + 1;
    let outcome = syntax_indent_outcome_for_text(
        "python",
        None,
        text,
        anchor,
        DEFAULT_NEWLINE_INDENT_PARSE_TIMEOUT,
    );

    assert_eq!(outcome, Some(IndentOutcome::IndentOneLevel));
}
