//! `ee runtime` report/fetch/build commands.
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use xi_core_lib::runtime_loader::{
    RuntimeGrammarFailure, RuntimeGrammarHealth, RuntimeGrammarSource, RuntimeHealthReport,
    RuntimeLanguageDetectionSource, RuntimeOperationError, RuntimeOperationErrorKind,
    RuntimeQueryHealth, with_default_runtime_loader_mut,
};

use super::language_cmd::query_kind_label;
use super::*;

use std::io::IsTerminal;

pub(crate) fn read_runtime_probe(path: &Path) -> io::Result<(Option<String>, Option<String>)> {
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(RUNTIME_REPORT_READ_BYTES).read_to_end(&mut bytes)?;
    let sample = String::from_utf8_lossy(&bytes).into_owned();
    let first_line = sample.lines().next().map(str::to_string);
    Ok((first_line, (!sample.is_empty()).then_some(sample)))
}

pub(crate) fn detection_source_label(source: RuntimeLanguageDetectionSource) -> &'static str {
    match source {
        RuntimeLanguageDetectionSource::Explicit => "explicit",
        RuntimeLanguageDetectionSource::Shebang => "shebang",
        RuntimeLanguageDetectionSource::Glob => "glob",
        RuntimeLanguageDetectionSource::FileType => "file-type",
        RuntimeLanguageDetectionSource::FirstLineRegex => "first-line-regex",
        RuntimeLanguageDetectionSource::ContentRegex => "content-regex",
    }
}

pub(crate) fn grammar_health_label(status: &RuntimeGrammarHealth) -> String {
    match status {
        RuntimeGrammarHealth::Unresolved => String::from("unresolved"),
        RuntimeGrammarHealth::Loaded => String::from("loaded"),
        RuntimeGrammarHealth::Missing => String::from("missing"),
        RuntimeGrammarHealth::Error(error) => format!("error: {error}"),
    }
}

pub(crate) fn query_health_label(status: &RuntimeQueryHealth) -> String {
    match status {
        RuntimeQueryHealth::Unsupported => String::from("unsupported"),
        RuntimeQueryHealth::Missing => String::from("missing"),
        RuntimeQueryHealth::Loaded => String::from("loaded"),
        RuntimeQueryHealth::Error(error) => format!("error: {error}"),
    }
}

pub(crate) fn runtime_operation_exit_code(kind: RuntimeOperationErrorKind) -> i32 {
    match kind {
        RuntimeOperationErrorKind::ConfigMerge => EXIT_RUNTIME_CONFIG_MERGE,
        RuntimeOperationErrorKind::GrammarSource => EXIT_RUNTIME_GRAMMAR_SOURCE,
        RuntimeOperationErrorKind::RuntimeAsset => EXIT_RUNTIME_ASSET,
    }
}

pub(crate) fn runtime_report_exit_code(report: &RuntimeHealthReport) -> i32 {
    if report.language_id.is_none() {
        return EXIT_RUNTIME_CONFIG_MERGE;
    }
    if matches!(
        report.grammar_status,
        RuntimeGrammarHealth::Missing | RuntimeGrammarHealth::Error(_)
    ) {
        return EXIT_RUNTIME_ASSET;
    }
    if report.query_reports.iter().any(|query| {
        matches!(query.status, RuntimeQueryHealth::Missing | RuntimeQueryHealth::Error(_))
    }) {
        return EXIT_RUNTIME_ASSET;
    }
    0
}

pub(crate) fn exit_with_runtime_operation_error(context: &str, error: RuntimeOperationError) -> ! {
    eprintln!("{}", render_cli_error_context(context, &error));
    std::process::exit(runtime_operation_exit_code(error.kind()));
}

/// Log per-grammar fetch/build failures on stderr; the overall command still
/// succeeds so remaining grammars and later build steps are not blocked.
pub(crate) fn report_runtime_failures(failures: &[RuntimeGrammarFailure]) {
    if failures.is_empty() {
        return;
    }
    let paint = CliColor::new();
    for failure in failures {
        eprintln!(
            "{} runtime grammar `{}` {} failed: {}",
            paint.yellow("warning:"),
            paint.bold(&terminal_runtime_language_name(&failure.language_id)),
            paint.red(&failure.stage),
            failure.message
        );
    }
    eprintln!(
        "{} {} runtime grammar(s) not built; fix or configure them to proceed",
        paint.yellow("warning:"),
        paint.bold(&failures.len().to_string())
    );
}

pub(crate) fn render_runtime_report(report: &RuntimeHealthReport) -> String {
    let mut out = String::from("ee runtime\n──────────\n");
    if let Some(requested_language) = &report.requested_language {
        out.push_str(&format!(
            "requested language: {}\n",
            terminal_runtime_language_name(requested_language)
        ));
    }
    if let Some(requested_injection_language) = &report.requested_injection_language {
        out.push_str(&format!("requested injection language: {requested_injection_language}\n"));
    }
    if let Some(file_path) = &report.file_path {
        out.push_str(&format!("file: {}\n", file_path.display()));
    }

    match &report.injection_match {
        Some(injection_match) => out.push_str(&format!(
            "injection language: {} [{}]\n",
            terminal_runtime_language_name(&injection_match.display_name),
            terminal_runtime_language_name(&injection_match.canonical_id)
        )),
        None if report.requested_injection_language.is_some() => {
            out.push_str("injection language: <none>\n")
        }
        None => {}
    }

    match (&report.language_id, &report.display_name, report.detection_source) {
        (Some(language_id), Some(display_name), Some(source)) => {
            out.push_str(&format!(
                "resolved language: {} [{}] via {}\n",
                terminal_runtime_language_name(display_name),
                terminal_runtime_language_name(language_id),
                detection_source_label(source)
            ));
        }
        _ => out.push_str("resolved language: <none>\n"),
    }

    out.push_str("runtime roots:\n");
    out.push_str(&format!("  bundled: {}\n", report.runtime_roots.bundled_root().display()));
    out.push_str(&format!("  user: {}\n", report.runtime_roots.user_root().display()));
    match report.runtime_roots.workspace_root() {
        Some(root) => out.push_str(&format!("  workspace: {}\n", root.display())),
        None => out.push_str("  workspace: <disabled>\n"),
    }

    if let Some(asset_source) = report.asset_source {
        out.push_str(&format!("asset source: {:?}\n", asset_source));
    }
    if let Some(root) = &report.effective_runtime_root {
        out.push_str(&format!("effective runtime root: {}\n", root.display()));
    }
    if let Some(grammar_path) = &report.grammar_path {
        out.push_str(&format!("grammar path: {}\n", grammar_path.display()));
    }
    out.push_str(&format!("grammar: {}\n", grammar_health_label(&report.grammar_status)));
    if matches!(report.grammar_status, RuntimeGrammarHealth::Missing)
        && let Some(language_id) = &report.language_id
    {
        out.push_str(&format!("install with: ee runtime install {language_id}\n"));
    }
    out.push_str("queries:\n");
    for query_report in &report.query_reports {
        out.push_str(&format!(
            "  {:<11} {}",
            query_kind_label(query_report.kind),
            query_health_label(&query_report.status)
        ));
        if !query_report.source_paths.is_empty() {
            let joined = query_report
                .source_paths
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!(" [{}]", joined));
        }
        out.push('\n');
    }

    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EffectiveRuntimeLanguageRow {
    pub(crate) canonical_id: String,
    pub(crate) display_name: String,
    pub(crate) asset_source: String,
    pub(crate) fetch_status: String,
    pub(crate) grammar_status: String,
    pub(crate) query_status: String,
    pub(crate) file_types: Vec<String>,
    pub(crate) globs: Vec<String>,
    pub(crate) shebangs: Vec<String>,
    pub(crate) query_language: String,
    pub(crate) scope: Option<String>,
    pub(crate) grammar_library: Option<String>,
    pub(crate) grammar_symbol: Option<String>,
    pub(crate) grammar_source: Option<String>,
    pub(crate) injection_regex: Option<String>,
    pub(crate) match_priority: i32,
}

pub(crate) fn summarize_query_status(report: &RuntimeHealthReport) -> String {
    let loaded = report
        .query_reports
        .iter()
        .filter(|query| matches!(query.status, RuntimeQueryHealth::Loaded))
        .count();
    let missing = report
        .query_reports
        .iter()
        .filter(|query| matches!(query.status, RuntimeQueryHealth::Missing))
        .count();
    let unsupported = report
        .query_reports
        .iter()
        .filter(|query| matches!(query.status, RuntimeQueryHealth::Unsupported))
        .count();
    let errored = report
        .query_reports
        .iter()
        .filter(|query| matches!(query.status, RuntimeQueryHealth::Error(_)))
        .count();
    format!("loaded {loaded}, missing {missing}, unsupported {unsupported}, errors {errored}")
}

pub(crate) fn language_fetch_status(
    asset_source: &str,
    staged_source_dir: Option<&Path>,
) -> String {
    if asset_source == "Bundled" {
        return String::from("bundled");
    }
    match staged_source_dir {
        Some(path) if path.exists() => format!("fetched ({})", path.display()),
        Some(path) => format!("missing ({})", path.display()),
        None => String::from("not fetchable"),
    }
}

pub(crate) fn grammar_source_summary(source: Option<&RuntimeGrammarSource>) -> Option<String> {
    match source {
        Some(RuntimeGrammarSource::Crate(source)) => {
            Some(format!("crate {}@{}", source.name, source.version))
        }
        Some(RuntimeGrammarSource::Git(source)) => {
            let pin = source
                .branch
                .as_deref()
                .map(|branch| format!("branch {branch}"))
                .or_else(|| source.tag.as_deref().map(|tag| format!("tag {tag}")))
                .or_else(|| source.rev.as_deref().map(|rev| format!("rev {rev}")))
                .unwrap_or_else(|| String::from("unresolved pin"));
            Some(format!("git {pin}"))
        }
        None => None,
    }
}

pub(crate) fn effective_runtime_language_rows() -> Vec<EffectiveRuntimeLanguageRow> {
    with_default_runtime_loader_mut(|loader| {
        let language_ids = loader
            .languages()
            .map(|language| language.canonical_id().to_string())
            .collect::<Vec<_>>();

        language_ids
            .into_iter()
            .filter_map(|language_id| {
                let report =
                    loader.runtime_health_report(Some(&language_id), None, None, None, None);
                let language = loader.language_for_name(&language_id)?;
                let asset_source = format!("{:?}", language.asset_source());
                Some(EffectiveRuntimeLanguageRow {
                    canonical_id: language.canonical_id().to_string(),
                    display_name: language.display_name().to_string(),
                    asset_source: asset_source.clone(),
                    fetch_status: language_fetch_status(
                        &asset_source,
                        language.staged_source_dir(loader.runtime_roots()).as_deref(),
                    ),
                    grammar_status: grammar_health_label(&report.grammar_status),
                    query_status: summarize_query_status(&report),
                    file_types: language.file_types().to_vec(),
                    globs: language.globs().to_vec(),
                    shebangs: language.shebangs().to_vec(),
                    query_language: language.query_language().to_string(),
                    scope: language.scope().map(str::to_string),
                    grammar_library: language.grammar_library_name().map(str::to_string),
                    grammar_symbol: language.grammar_symbol_name().map(str::to_string),
                    grammar_source: grammar_source_summary(language.grammar_source()),
                    injection_regex: language.injection_regex().map(str::to_string),
                    match_priority: language.match_priority(),
                })
            })
            .collect()
    })
}

pub(crate) fn render_runtime_languages_report(
    title: &str,
    rows: &[EffectiveRuntimeLanguageRow],
) -> String {
    let mut out = format!("{title}\n{}\n", "─".repeat(title.chars().count()));
    if rows.is_empty() {
        out.push_str("<no runtime languages loaded>\n");
        return out;
    }

    for row in rows {
        out.push_str(&format!(
            "{} [{}]\n",
            terminal_runtime_language_name(&row.display_name),
            terminal_runtime_language_name(&row.canonical_id)
        ));
        out.push_str(&format!("  source: {}\n", row.asset_source));
        out.push_str(&format!("  fetch status: {}\n", row.fetch_status));
        out.push_str(&format!("  grammar status: {}\n", row.grammar_status));
        out.push_str(&format!("  queries: {}\n", row.query_status));
        out.push_str(&format!("  file types: {}\n", row.file_types.join(", ")));
        if !row.globs.is_empty() {
            out.push_str(&format!("  globs: {}\n", row.globs.join(", ")));
        }
        if !row.shebangs.is_empty() {
            out.push_str(&format!("  shebangs: {}\n", row.shebangs.join(", ")));
        }
        out.push_str(&format!(
            "  query language: {}\n",
            terminal_runtime_language_name(&row.query_language)
        ));
        if let Some(scope) = &row.scope {
            out.push_str(&format!("  scope: {scope}\n"));
        }
        if let Some(grammar_library) = &row.grammar_library {
            out.push_str(&format!("  grammar library: {grammar_library}\n"));
        }
        if let Some(grammar_symbol) = &row.grammar_symbol {
            out.push_str(&format!("  grammar symbol: {grammar_symbol}\n"));
        }
        if let Some(grammar_source) = &row.grammar_source {
            out.push_str(&format!("  grammar source: {grammar_source}\n"));
        }
        if let Some(injection_regex) = &row.injection_regex {
            out.push_str(&format!("  injection regex: {injection_regex}\n"));
        }
        out.push_str(&format!("  match priority: {}\n", row.match_priority));
    }

    out
}

pub(crate) fn cmd_runtime(
    file_path: Option<&Path>,
    explicit_language: Option<&str>,
    injection_language: Option<&str>,
) {
    if let Err(error) = config::configure_runtime_loader_for_file(
        file_path,
        crate::workspace_trust::runtime_workspace_trusted(file_path),
    ) {
        eprintln!("{}", render_cli_error_context("runtime config failed", &error));
        std::process::exit(EXIT_RUNTIME_CONFIG_MERGE);
    }
    let (first_line, content) = match file_path {
        Some(path) => match read_runtime_probe(path) {
            Ok(probe) => probe,
            Err(error) => {
                exit_cli_error_context(
                    &format!("cannot inspect runtime inputs for {}", path.display()),
                    &error,
                );
            }
        },
        None => (None, None),
    };

    let report = with_default_runtime_loader_mut(|loader| {
        loader.runtime_health_report(
            explicit_language,
            file_path,
            first_line.as_deref(),
            content.as_deref(),
            injection_language,
        )
    });
    print!("{}", render_runtime_report(&report));
    let exit_code = runtime_report_exit_code(&report);
    if exit_code != 0 {
        std::process::exit(exit_code);
    }
}

pub(crate) fn cmd_runtime_languages(file_path: Option<&Path>) {
    if let Err(error) = config::configure_runtime_loader_for_file(
        file_path,
        crate::workspace_trust::runtime_workspace_trusted(file_path),
    ) {
        eprintln!("{}", render_cli_error_context("runtime config failed", &error));
        std::process::exit(EXIT_RUNTIME_CONFIG_MERGE);
    }
    print!(
        "{}",
        render_runtime_languages_report("ee runtime languages", &effective_runtime_language_rows(),)
    );
}

pub(crate) fn default_runtime_source_root() -> PathBuf {
    with_default_runtime_loader_mut(|loader| loader.default_user_source_root())
}

pub(crate) fn default_runtime_output_root() -> PathBuf {
    with_default_runtime_loader_mut(|loader| loader.runtime_roots().user_root().to_path_buf())
}

/// Minimal ANSI coloring for CLI output. Colors are only emitted when writing
/// to a terminal and `NO_COLOR` is unset, so piped output stays plain.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CliColor(bool);

impl CliColor {
    pub(crate) fn new() -> Self {
        Self(
            std::env::var_os("NO_COLOR").is_none()
                && (std::io::stdout().is_terminal() || std::io::stderr().is_terminal()),
        )
    }

    pub(crate) fn for_stdout() -> Self {
        Self(std::env::var_os("NO_COLOR").is_none() && std::io::stdout().is_terminal())
    }

    #[cfg(test)]
    pub(crate) const fn with_enabled(enabled: bool) -> Self {
        Self(enabled)
    }

    pub(crate) const fn plain() -> Self {
        Self(false)
    }

    pub(crate) fn bold(&self, text: &str) -> String {
        self.paint("1", text)
    }

    pub(crate) fn dim(&self, text: &str) -> String {
        self.paint("2", text)
    }

    pub(crate) fn cyan(&self, text: &str) -> String {
        self.paint("36", text)
    }

    pub(crate) fn bold_cyan(&self, text: &str) -> String {
        self.paint("1;36", text)
    }

    pub(crate) fn blue(&self, text: &str) -> String {
        self.paint("34", text)
    }

    pub(crate) fn magenta(&self, text: &str) -> String {
        self.paint("35", text)
    }

    pub(crate) fn green(&self, text: &str) -> String {
        self.paint("32", text)
    }

    pub(crate) fn bold_green(&self, text: &str) -> String {
        self.paint("1;32", text)
    }

    pub(crate) fn yellow(&self, text: &str) -> String {
        self.paint("33", text)
    }

    pub(crate) fn red(&self, text: &str) -> String {
        self.paint("31", text)
    }

    pub(crate) fn bold_red(&self, text: &str) -> String {
        self.paint("1;31", text)
    }

    fn paint(&self, code: &str, text: &str) -> String {
        if self.0 { format!("\x1b[{code}m{text}\x1b[0m") } else { text.to_string() }
    }
}

/// Paint the `crate:` / `github:` / `git:` prefix of a short source reference
/// so source kinds are distinguishable at a glance.
pub(crate) fn paint_source_reference(paint: &CliColor, reference: &str) -> String {
    let Some((prefix, rest)) = reference.split_once(':') else {
        return reference.to_string();
    };
    let colored_prefix = match prefix {
        "crate" => paint.blue(prefix),
        "github" | "git" => paint.magenta(prefix),
        _ => paint.bold(prefix),
    };
    format!("{colored_prefix}:{rest}")
}

/// Short human-readable source reference for one grammar:
/// `crate:tree-sitter-ruby@0.23.1`, `github:owner/repo@<sha>`, or
/// `git:<host>/path@<ref>` for non-github hosts.
pub(crate) fn short_source_reference(source_pin: &str) -> String {
    if let Some(crate_pin) = source_pin.strip_prefix("crate:") {
        return format!("crate:{crate_pin}");
    }
    if let Some(git_pin) = source_pin.strip_prefix("git:") {
        let (url, ref_part) = git_pin.split_once('#').unwrap_or((git_pin, ""));
        let ref_label = match ref_part.strip_prefix("rev:") {
            Some(rev) => rev.to_string(),
            None => ref_part.to_string(),
        };
        let host_path = url
            .trim_end_matches('/')
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .trim_start_matches("git://")
            .trim_start_matches("ssh://");
        if let Some(repo) = host_path.strip_prefix("github.com/") {
            return format!("github:{repo}@{ref_label}");
        }
        return format!("git:{host_path}@{ref_label}");
    }
    source_pin.to_string()
}

pub(crate) fn cmd_runtime_fetch(
    languages: &[String],
    include_all: bool,
    source_root: Option<&Path>,
    force: bool,
    verbose: bool,
    trust_workspace: bool,
) {
    if let Err(error) = config::configure_runtime_loader_for_file(
        None,
        trust_workspace || crate::workspace_trust::runtime_workspace_trusted(None),
    ) {
        eprintln!("{}", render_cli_error_context("runtime config failed", &error));
        std::process::exit(EXIT_RUNTIME_CONFIG_MERGE);
    }
    let source_root =
        source_root.map(Path::to_path_buf).unwrap_or_else(default_runtime_source_root);
    let (fetched, failures) = with_default_runtime_loader_mut(|loader| {
        loader.fetch_grammar_sources(languages, include_all, &source_root, force)
    })
    .unwrap_or_else(|error| exit_with_runtime_operation_error("runtime fetch failed", error));
    report_runtime_failures(&failures);

    let paint = CliColor::new();
    println!(
        "{} {} grammar source trees into {}",
        paint.green("fetched"),
        paint.bold(&fetched.len().to_string()),
        source_root.display()
    );
    for grammar in fetched {
        if verbose {
            println!(
                "  {} {} {} ({})",
                paint.bold(&terminal_runtime_language_name(&grammar.language_id)),
                paint.dim("->"),
                grammar.source_dir.display(),
                grammar.source_pin
            );
        } else {
            println!(
                "  {} {} {}",
                paint.bold(&terminal_runtime_language_name(&grammar.language_id)),
                paint.dim("->"),
                paint_source_reference(&paint, &short_source_reference(&grammar.source_pin))
            );
        }
    }
}

pub(crate) struct RuntimeBuildRequest<'a> {
    pub(crate) languages: &'a [String],
    pub(crate) include_all: bool,
    pub(crate) source_root: Option<&'a Path>,
    pub(crate) output_root: Option<&'a Path>,
    pub(crate) force: bool,
    pub(crate) skip_load: bool,
    pub(crate) strict: bool,
    pub(crate) verbose: bool,
    pub(crate) trust_workspace: bool,
}

pub(crate) fn cmd_runtime_build(request: RuntimeBuildRequest<'_>) {
    let RuntimeBuildRequest {
        languages,
        include_all,
        source_root,
        output_root,
        force,
        skip_load,
        strict,
        verbose,
        trust_workspace,
    } = request;
    if let Err(error) = config::configure_runtime_loader_for_file(
        None,
        trust_workspace || crate::workspace_trust::runtime_workspace_trusted(None),
    ) {
        eprintln!("{}", render_cli_error_context("runtime config failed", &error));
        std::process::exit(EXIT_RUNTIME_CONFIG_MERGE);
    }
    let source_root =
        source_root.map(Path::to_path_buf).unwrap_or_else(default_runtime_source_root);
    let output_root =
        output_root.map(Path::to_path_buf).unwrap_or_else(default_runtime_output_root);
    let (built, failures) = with_default_runtime_loader_mut(|loader| {
        loader.build_runtime_assets(
            languages,
            include_all,
            &source_root,
            &output_root,
            force,
            skip_load,
        )
    })
    .unwrap_or_else(|error| exit_with_runtime_operation_error("runtime build failed", error));
    report_runtime_failures(&failures);
    if strict && !failures.is_empty() {
        std::process::exit(EXIT_RUNTIME_ASSET);
    }

    let paint = CliColor::new();
    let built_count = built.iter().filter(|grammar| grammar.built).count();
    let up_to_date = built.len() - built_count;
    println!(
        "{} {} runtime grammars into {} ({} {})",
        paint.green("built"),
        paint.bold(&built_count.to_string()),
        output_root.display(),
        paint.green(&up_to_date.to_string()),
        paint.green("up to date")
    );
    for grammar in built {
        if !grammar.built {
            if verbose {
                println!(
                    "  {} {} {} ({}) at {}",
                    paint.bold(&terminal_runtime_language_name(&grammar.language_id)),
                    paint.dim("->"),
                    paint.green("up to date"),
                    grammar.source_pin,
                    grammar.grammar_path.display()
                );
            } else {
                println!(
                    "  {} {} {} ({})",
                    paint.bold(&terminal_runtime_language_name(&grammar.language_id)),
                    paint.dim("->"),
                    paint.green("up to date"),
                    paint_source_reference(&paint, &short_source_reference(&grammar.source_pin))
                );
            }
            continue;
        }
        let query_summary = if grammar.query_paths.is_empty() {
            String::from("no standard queries copied")
        } else {
            format!("{} query files", grammar.query_paths.len())
        };
        if verbose {
            println!(
                "  {} {} {} ({query_summary}, {})",
                paint.bold(&terminal_runtime_language_name(&grammar.language_id)),
                paint.dim("->"),
                grammar.grammar_path.display(),
                grammar.source_pin
            );
        } else {
            let library_name = grammar
                .grammar_path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| grammar.grammar_path.display().to_string());
            println!(
                "  {} {} {} ({query_summary}, {})",
                paint.bold(&terminal_runtime_language_name(&grammar.language_id)),
                paint.dim("->"),
                paint_source_reference(&paint, &library_name),
                paint_source_reference(&paint, &short_source_reference(&grammar.source_pin))
            );
        }
    }
}

pub(crate) fn cmd_runtime_install(
    languages: &[String],
    all: bool,
    pack: Option<&Path>,
    sha256: Option<&str>,
    force: bool,
    verbose: bool,
) {
    #[cfg(feature = "runtime-packs")]
    {
        if let Err(error) =
            crate::runtime_pack::install(languages, all, pack, sha256, force, verbose)
        {
            eprintln!("{}", render_cli_error_context("runtime install failed", &error));
            if let Some(hint) = error.hint() {
                eprintln!("hint: {hint}");
            }
            std::process::exit(EXIT_RUNTIME_ASSET);
        }
    }
    #[cfg(not(feature = "runtime-packs"))]
    {
        let _ = (languages, all, pack, sha256, force, verbose);
        eprintln!(
            "{}",
            render_cli_error(
                &"runtime install failed (this build was built without the `runtime-packs` feature)"
            )
        );
        std::process::exit(EXIT_RUNTIME_ASSET);
    }
}
