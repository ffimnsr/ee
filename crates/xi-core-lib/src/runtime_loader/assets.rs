use std::collections::HashMap;
use std::fs;
use std::path::Path;

use tree_sitter_loader::Loader;

use super::grammar::{
    cargo_fetch_locked, cargo_fetch_runtime_crates, compile_runtime_grammar,
    copy_all_bundled_runtime_queries_to_runtime, copy_bundled_ee_owned_queries_to_runtime,
    copy_bundled_standard_queries_to_runtime, copy_standard_queries_to_runtime,
    dedupe_grammar_crate_specs, fetch_git_grammar_source, grammar_fetch_plan_for_language,
    locate_grammar_crate_source, resolve_staged_grammar_build_dir, validate_built_grammar_symbol,
};
use super::helpers::shared_library_filename;
use super::loader::RuntimeLoader;
use super::types::{
    GRAMMARS_DIR_NAME, GrammarFetchPlan, RuntimeBuiltGrammar, RuntimeFetchedGrammar,
    RuntimeGrammarFailure, RuntimeOperationError,
};

impl RuntimeLoader {
    pub fn fetch_grammar_sources(
        &self,
        requested_languages: &[String],
        include_all: bool,
        source_root: &Path,
        force: bool,
    ) -> Result<(Vec<RuntimeFetchedGrammar>, Vec<RuntimeGrammarFailure>), RuntimeOperationError>
    {
        let selected_languages =
            self.resolve_languages_for_operation(requested_languages, include_all)?;
        fs::create_dir_all(source_root).map_err(|error| {
            RuntimeOperationError::grammar_source(format!(
                "failed creating grammar source root {}: {error}",
                source_root.display()
            ))
        })?;

        let mut fetch_plans = Vec::new();
        let mut failures = Vec::new();
        for language in &selected_languages {
            match grammar_fetch_plan_for_language(language) {
                Ok(plan) => fetch_plans.push(plan),
                Err(error) => failures.push(RuntimeGrammarFailure {
                    language_id: language.canonical_id().to_string(),
                    stage: String::from("fetch"),
                    message: error.to_string(),
                }),
            }
        }

        let crate_specs = fetch_plans
            .iter()
            .filter_map(|plan| match plan {
                GrammarFetchPlan::Crate(spec) => Some(spec.clone()),
                GrammarFetchPlan::Git(_) => None,
            })
            .collect::<Vec<_>>();

        let mut source_dirs = HashMap::new();
        let mut missing = Vec::new();
        for spec in dedupe_grammar_crate_specs(crate_specs.iter())? {
            match locate_grammar_crate_source(&spec.crate_name, spec.version.as_deref()) {
                Ok(path) => {
                    source_dirs.insert(spec.crate_name.clone(), path);
                }
                Err(_) => missing.push(spec),
            }
        }
        if !missing.is_empty() {
            let (versioned, unversioned): (Vec<_>, Vec<_>) =
                missing.into_iter().partition(|spec| spec.version.is_some());
            if !versioned.is_empty() {
                cargo_fetch_runtime_crates(&versioned)?;
                for spec in versioned {
                    let path =
                        locate_grammar_crate_source(&spec.crate_name, spec.version.as_deref())?;
                    source_dirs.insert(spec.crate_name, path);
                }
            }
            if !unversioned.is_empty() {
                cargo_fetch_locked()?;
                for spec in unversioned {
                    let path = locate_grammar_crate_source(&spec.crate_name, None)?;
                    source_dirs.insert(spec.crate_name, path);
                }
            }
        }

        let mut results = Vec::new();
        for (language, plan) in selected_languages.into_iter().zip(fetch_plans) {
            let language_id = language.canonical_id().to_string();
            let outcome = (|| -> Result<RuntimeFetchedGrammar, RuntimeOperationError> {
                let crate_name = plan.crate_name(&language);
                let source_pin = plan.source_pin();
                let source_dir = source_root.join(plan.stage_dir_name(&language));
                if force && source_dir.exists() {
                    fs::remove_dir_all(&source_dir).map_err(|error| {
                        RuntimeOperationError::grammar_source(format!(
                            "failed clearing grammar source {}: {error}",
                            source_dir.display()
                        ))
                    })?;
                }
                let resolved_rev = match &plan {
                    GrammarFetchPlan::Crate(spec) => {
                        if !source_dir.exists() {
                            let registry_source =
                                source_dirs.get(&spec.crate_name).ok_or_else(|| {
                                    RuntimeOperationError::grammar_source(format!(
                                        "grammar crate source for `{}` not found in cargo registry",
                                        spec.crate_name
                                    ))
                                })?;
                            super::helpers::copy_dir_recursive(registry_source, &source_dir)
                                .map_err(|error| {
                                    RuntimeOperationError::grammar_source(format!(
                                        "failed copying grammar source from {} to {}: {error}",
                                        registry_source.display(),
                                        source_dir.display()
                                    ))
                                })?;
                        }
                        None
                    }
                    GrammarFetchPlan::Git(spec) => {
                        Some(fetch_git_grammar_source(&language_id, spec, &source_dir)?)
                    }
                };
                Ok(RuntimeFetchedGrammar {
                    language_id: language_id.clone(),
                    crate_name,
                    source_pin,
                    resolved_rev,
                    source_dir,
                })
            })();
            match outcome {
                Ok(grammar) => results.push(grammar),
                Err(error) => failures.push(RuntimeGrammarFailure {
                    language_id: language_id.clone(),
                    stage: String::from("fetch"),
                    message: error.to_string(),
                }),
            }
        }

        Ok((results, failures))
    }

    pub fn build_runtime_assets(
        &self,
        requested_languages: &[String],
        include_all: bool,
        source_root: &Path,
        output_root: &Path,
        force: bool,
        skip_load: bool,
    ) -> Result<(Vec<RuntimeBuiltGrammar>, Vec<RuntimeGrammarFailure>), RuntimeOperationError> {
        let selected_languages =
            self.resolve_languages_for_operation(requested_languages, include_all)?;
        let (fetched, mut failures) =
            self.fetch_grammar_sources(requested_languages, include_all, source_root, false)?;
        let fetched_by_language = fetched
            .into_iter()
            .map(|grammar| (grammar.language_id.clone(), grammar))
            .collect::<HashMap<_, _>>();

        let grammar_dir = output_root.join(GRAMMARS_DIR_NAME);
        fs::create_dir_all(&grammar_dir).map_err(|error| {
            RuntimeOperationError::runtime_asset(format!(
                "failed creating grammar output dir {}: {error}",
                grammar_dir.display()
            ))
        })?;
        let builder = Loader::with_parser_lib_path(grammar_dir.clone());
        copy_all_bundled_runtime_queries_to_runtime(output_root).map_err(|error| {
            RuntimeOperationError::runtime_asset(format!(
                "failed copying bundled runtime queries: {error}"
            ))
        })?;

        let mut built = Vec::new();
        for language in selected_languages {
            let crate_name = language.grammar_library_name().ok_or_else(|| {
                RuntimeOperationError::config_merge(format!(
                    "language `{}` has no configured grammar package",
                    language.canonical_id()
                ))
            })?;
            let Some(fetched) = fetched_by_language.get(language.canonical_id()) else {
                // Fetch failure for this language is already recorded above.
                continue;
            };
            let language_id = language.canonical_id().to_string();
            let build_source_dir =
                match resolve_staged_grammar_build_dir(&fetched.source_dir, &language) {
                    Ok(dir) => dir,
                    Err(error) => {
                        failures.push(RuntimeGrammarFailure {
                            language_id: language_id.clone(),
                            stage: String::from("build"),
                            message: error.to_string(),
                        });
                        continue;
                    }
                };
            let library = crate_name.to_string();
            let grammar_path = grammar_dir.join(shared_library_filename(&library));
            if force && grammar_path.exists() {
                fs::remove_file(&grammar_path).map_err(|error| {
                    RuntimeOperationError::runtime_asset(format!(
                        "failed clearing grammar asset {}: {error}",
                        grammar_path.display()
                    ))
                })?;
            }

            // Incremental build: skip recompiling when the stamp matches the
            // current pin/rev/staged sources and the library still exists.
            let plan = grammar_fetch_plan_for_language(&language)?;
            let fresh = !force
                && super::build_stamps::load_stamp(output_root, &language_id).is_some_and(
                    |stamp| {
                        stamp.is_fresh(
                            &plan.source_pin(),
                            fetched.resolved_rev.as_deref(),
                            &library,
                            &grammar_path,
                            &build_source_dir,
                        )
                    },
                );
            if fresh {
                built.push(RuntimeBuiltGrammar {
                    language_id: language_id.clone(),
                    source_pin: fetched.source_pin.clone(),
                    resolved_rev: fetched.resolved_rev.clone(),
                    grammar_path,
                    query_paths: Vec::new(),
                    built: false,
                });
                continue;
            }

            let outcome = (|| -> Result<RuntimeBuiltGrammar, RuntimeOperationError> {
                compile_runtime_grammar(
                    &builder,
                    &build_source_dir,
                    &grammar_path,
                    skip_load,
                    &language_id,
                )?;
                if !skip_load {
                    validate_built_grammar_symbol(&grammar_path, &language)?;
                }
                let mut query_paths =
                    copy_standard_queries_to_runtime(&fetched.source_dir, output_root, &language)
                        .map_err(|error| {
                        RuntimeOperationError::runtime_asset(format!(
                            "failed copying queries for `{}`: {error}",
                            language_id
                        ))
                    })?;
                query_paths.extend(
                    copy_bundled_standard_queries_to_runtime(output_root, &language).map_err(
                        |error| {
                            RuntimeOperationError::runtime_asset(format!(
                                "failed copying bundled standard queries for `{}`: {error}",
                                language_id
                            ))
                        },
                    )?,
                );
                query_paths.extend(
                    copy_bundled_ee_owned_queries_to_runtime(output_root, &language).map_err(
                        |error| {
                            RuntimeOperationError::runtime_asset(format!(
                                "failed copying bundled ee-owned queries for `{}`: {error}",
                                language_id
                            ))
                        },
                    )?,
                );
                super::build_stamps::write_stamp(
                    &super::build_stamps::GrammarBuildStamp::capture(
                        &language_id,
                        &fetched.source_pin,
                        fetched.resolved_rev.as_deref(),
                        &library,
                        &build_source_dir,
                    ),
                    output_root,
                )
                .map_err(RuntimeOperationError::runtime_asset)?;
                Ok(RuntimeBuiltGrammar {
                    language_id: language_id.clone(),
                    source_pin: fetched.source_pin.clone(),
                    resolved_rev: fetched.resolved_rev.clone(),
                    grammar_path,
                    query_paths,
                    built: true,
                })
            })();
            match outcome {
                Ok(grammar) => built.push(grammar),
                Err(error) => failures.push(RuntimeGrammarFailure {
                    language_id: language_id.clone(),
                    stage: String::from("build"),
                    message: error.to_string(),
                }),
            }
        }

        Ok((built, failures))
    }
}
