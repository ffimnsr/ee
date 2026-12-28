use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tree_sitter_loader::{Config as LoaderConfig, Loader};

use crate::syntax::Languages;

use super::errors::RuntimeLoaderError;
use super::grammar::grammar_fetch_plan_for_language;
use super::helpers::{
    canonicalize_or_original, default_symbol_name, grammar_handle_is_fresh, normalize_lookup_key,
    normalize_lookup_key_cow, runtime_loading_disabled_reason, runtime_query_dir_name,
};
use super::injection::InjectionMatchers;
use super::languages::apply_runtime_language_config;
use super::types::{
    CompiledQueryArtifact, FileTypeOwner, GRAMMARS_DIR_NAME, GrammarHandle, QUERIES_DIR_NAME,
    QueryArtifactCacheEntry, ResolvedQuerySource, RuntimeConfigSource, RuntimeInjectionMatch,
    RuntimeLanguage, RuntimeLanguageDetectionSource, RuntimeLanguageMatch, RuntimeOperationError,
    RuntimeQueryKind, RuntimeRoots, RuntimeStandardQueryPaths, WorkspaceRuntimeOverrides,
};

pub struct RuntimeLoader {
    pub(crate) runtime_roots: RuntimeRoots,
    loader_config: LoaderConfig,
    loader: Loader,
    workspace_runtime_trusted: bool,
    languages: BTreeMap<String, RuntimeLanguage>,
    alias_index: HashMap<String, String>,
    file_type_index: HashMap<String, FileTypeOwner>,
    globs_index: Vec<(String, Vec<String>)>,
    injection_matchers: InjectionMatchers,
    pub(crate) preloaded_grammars: HashMap<String, GrammarHandle>,
    pub(crate) loaded_grammars: HashMap<String, GrammarHandle>,
    pub(crate) grammar_cache: HashMap<PathBuf, GrammarHandle>,
    pub(crate) query_cache: HashMap<(String, RuntimeQueryKind), QueryArtifactCacheEntry>,
    pub(crate) compiled_query_cache:
        HashMap<String, HashMap<RuntimeQueryKind, Arc<CompiledQueryArtifact>>>,
}

impl RuntimeLoader {
    pub fn new(
        runtime_roots: RuntimeRoots,
        parser_directories: Vec<PathBuf>,
    ) -> Result<Self, RuntimeLoaderError> {
        let parser_lib_path = runtime_roots
            .grammar_dir_for(RuntimeConfigSource::User)
            .unwrap_or_else(|| runtime_roots.user_root().join(GRAMMARS_DIR_NAME));
        let loader_config = LoaderConfig { parser_directories };
        Ok(Self {
            runtime_roots,
            loader_config,
            loader: Loader::with_parser_lib_path(parser_lib_path),
            workspace_runtime_trusted: false,
            languages: BTreeMap::new(),
            alias_index: HashMap::new(),
            file_type_index: HashMap::new(),
            globs_index: Vec::new(),
            injection_matchers: InjectionMatchers::new(),
            preloaded_grammars: HashMap::new(),
            loaded_grammars: HashMap::new(),
            grammar_cache: HashMap::new(),
            query_cache: HashMap::new(),
            compiled_query_cache: HashMap::new(),
        })
    }

    pub fn runtime_roots(&self) -> &RuntimeRoots {
        &self.runtime_roots
    }

    pub fn default_user_source_root(&self) -> PathBuf {
        self.runtime_roots
            .source_dir_for(RuntimeConfigSource::User)
            .unwrap_or_else(|| self.runtime_roots.user_root().join("sources"))
    }

    pub fn loader_config(&self) -> &LoaderConfig {
        &self.loader_config
    }

    pub fn upstream_loader(&self) -> &Loader {
        &self.loader
    }

    pub fn upstream_loader_mut(&mut self) -> &mut Loader {
        &mut self.loader
    }

    pub fn languages(&self) -> impl Iterator<Item = &RuntimeLanguage> {
        self.languages.values()
    }

    pub fn language_for_name(&self, name: &str) -> Option<&RuntimeLanguage> {
        let key = normalize_lookup_key_cow(name);
        self.alias_index.get(key.as_ref()).and_then(|canonical_id| self.languages.get(canonical_id))
    }

    pub fn language_for_path(&self, path: &Path) -> Option<&RuntimeLanguage> {
        // Precedence: glob > exact basename > extension.
        if let Some(file_name) = path.file_name().and_then(|segment| segment.to_str()) {
            if let Some((canonical_id, _)) = self.globs_index.iter().find(|(_, patterns)| {
                patterns.iter().any(|pattern| crate::syntax::glob_matches(pattern, path))
            }) {
                return self.languages.get(canonical_id);
            }
            if let Some(owner) = self.file_type_index.get(&file_name.to_ascii_lowercase()) {
                return self.languages.get(&owner.canonical_id);
            }
        }
        path.extension()
            .and_then(|segment| segment.to_str())
            .and_then(|extension| self.file_type_index.get(&extension.to_ascii_lowercase()))
            .and_then(|owner| self.languages.get(&owner.canonical_id))
    }

    pub fn detect_language(
        &self,
        file_path: Option<&Path>,
        first_line: Option<&str>,
        content: Option<&str>,
    ) -> Option<RuntimeLanguageMatch> {
        if let Some((language, source)) =
            self.detect_language_with_source(file_path, first_line, content)
        {
            return Some(RuntimeLanguageMatch {
                canonical_id: language.canonical_id().to_string(),
                display_name: language.display_name().to_string(),
                detection_source: source,
            });
        }
        None
    }

    pub fn match_injection_language(
        &self,
        injection_language: &str,
    ) -> Option<RuntimeInjectionMatch> {
        self.injection_matchers.find_match(injection_language)
    }

    pub fn canonical_language_id(&self, requested: &str) -> Option<&str> {
        self.language_for_name(requested).map(|language| language.canonical_id())
    }

    pub fn canonical_language_name(&self, requested: &str) -> Option<String> {
        self.canonical_language_id(requested).map(str::to_owned)
    }

    pub fn supports_query_kind(&self, language_name: &str, kind: RuntimeQueryKind) -> bool {
        self.language_for_name(language_name)
            .is_some_and(|language| language.supported_query_kinds().contains(&kind))
    }

    pub fn supports_any_query_kind(&self, language_name: &str, kinds: &[RuntimeQueryKind]) -> bool {
        kinds.iter().copied().any(|kind| self.supports_query_kind(language_name, kind))
    }

    pub fn preload_language(&mut self, language_id: &str, handle: GrammarHandle) {
        self.preloaded_grammars.insert(normalize_lookup_key(language_id), handle);
    }

    pub fn load_language_for_name(
        &mut self,
        language_name: &str,
    ) -> Result<GrammarHandle, RuntimeLoaderError> {
        let canonical_id = self
            .language_for_name(language_name)
            .map(|language| language.canonical_id().to_string())
            .ok_or_else(|| RuntimeLoaderError::UnknownLanguage {
                requested: language_name.to_string(),
            })?;
        self.load_language_for_canonical_id(&canonical_id)
    }

    /// Render-path grammar lookup: reuses the already-loaded handle without
    /// re-statting the grammar library on every parse. Cache invalidation
    /// (`invalidate_*` / reload) drops these entries, so explicit reloads still
    /// observe replaced grammars.
    pub fn load_language_for_name_fast(
        &mut self,
        language_name: &str,
    ) -> Result<GrammarHandle, RuntimeLoaderError> {
        let canonical_id = {
            let Some(language) = self.language_for_name(language_name) else {
                return Err(RuntimeLoaderError::UnknownLanguage {
                    requested: language_name.to_string(),
                });
            };
            if let Some(handle) = self.loaded_grammars.get(language.canonical_id()) {
                return Ok(handle.clone());
            }
            language.canonical_id().to_string()
        };
        self.load_language_for_canonical_id(&canonical_id)
    }

    pub fn load_language_for_path(
        &mut self,
        path: &Path,
    ) -> Result<GrammarHandle, RuntimeLoaderError> {
        let canonical_id = self
            .language_for_path(path)
            .map(|language| language.canonical_id().to_string())
            .ok_or_else(|| RuntimeLoaderError::UnknownLanguage {
                requested: path.display().to_string(),
            })?;
        self.load_language_for_canonical_id(&canonical_id)
    }

    pub fn reload_merged_languages(
        &mut self,
        languages: &Languages,
        user_overrides: &super::types::RuntimeLanguageOverrides,
        workspace_overrides: Option<WorkspaceRuntimeOverrides<'_>>,
    ) -> Result<(), RuntimeLoaderError> {
        self.workspace_runtime_trusted =
            workspace_overrides.is_some_and(|workspace| workspace.trusted);
        let upstream_standard_query_paths = self.discover_upstream_standard_query_paths();
        let mut merged = BTreeMap::new();
        let mut alias_index = HashMap::new();
        let mut file_type_index = HashMap::new();
        let mut globs_index = Vec::new();

        let mut configured_ids = languages
            .iter()
            .map(|definition| normalize_lookup_key(definition.name.as_ref()))
            .collect::<BTreeSet<_>>();
        configured_ids.extend(user_overrides.keys().map(|id| normalize_lookup_key(id)));
        if let Some(workspace) = workspace_overrides.filter(|workspace| workspace.trusted) {
            configured_ids.extend(workspace.overrides.keys().map(|id| normalize_lookup_key(id)));
        }

        for language_id in configured_ids {
            let definition = languages
                .iter()
                .find(|definition| normalize_lookup_key(definition.name.as_ref()) == language_id);
            let mut language =
                definition.map(|definition| RuntimeLanguage::from_definition(definition));

            if let Some(user_config) =
                super::languages::lookup_runtime_language_config(user_overrides, &language_id)
            {
                language = apply_runtime_language_config(
                    language,
                    &language_id,
                    user_config,
                    RuntimeConfigSource::User,
                );
            }

            if let Some(workspace) = workspace_overrides.filter(|workspace| workspace.trusted)
                && let Some(workspace_config) = super::languages::lookup_runtime_language_config(
                    workspace.overrides,
                    &language_id,
                )
            {
                language = apply_runtime_language_config(
                    language,
                    &language_id,
                    workspace_config,
                    RuntimeConfigSource::Workspace,
                );
            }

            let Some(mut language) = language else {
                continue;
            };

            if let Some(standard_query_paths) =
                upstream_standard_query_paths.get(&normalize_lookup_key(language.query_language()))
            {
                language.standard_query_paths = standard_query_paths.clone();
            }

            language.validate_configured()?;
            self.index_language_aliases(&language, &mut alias_index)?;
            self.index_language_file_types(&language, &mut file_type_index)?;
            if !language.globs.is_empty() {
                globs_index.push((language.canonical_id.clone(), language.globs.clone()));
            }
            merged.insert(language.canonical_id.clone(), language);
        }

        self.languages = merged;
        self.alias_index = alias_index;
        self.file_type_index = file_type_index;
        self.globs_index = globs_index;
        self.loaded_grammars.clear();
        self.injection_matchers.rebuild(&self.languages);
        Ok(())
    }

    pub fn record_grammar_handle(&mut self, handle: GrammarHandle) {
        self.grammar_cache.insert(handle.canonical_library_path().to_path_buf(), handle);
    }

    pub fn cached_grammar_handle(&self, library_path: &Path) -> Option<&GrammarHandle> {
        self.grammar_cache
            .get(&canonicalize_or_original(library_path.to_path_buf()))
            .filter(|handle| grammar_handle_is_fresh(handle))
    }

    // -----------------------------------------------------------------------
    // Private methods
    // -----------------------------------------------------------------------
    fn load_language_for_canonical_id(
        &mut self,
        canonical_id: &str,
    ) -> Result<GrammarHandle, RuntimeLoaderError> {
        let handle = self.load_language_for_canonical_id_uncached(canonical_id)?;
        self.loaded_grammars.insert(canonical_id.to_string(), handle.clone());
        Ok(handle)
    }

    fn load_language_for_canonical_id_uncached(
        &mut self,
        canonical_id: &str,
    ) -> Result<GrammarHandle, RuntimeLoaderError> {
        let normalized = normalize_lookup_key_cow(canonical_id);
        let Some(language) = self.languages.get(canonical_id) else {
            return Err(RuntimeLoaderError::UnknownLanguage {
                requested: canonical_id.to_string(),
            });
        };

        if let Some(reason) = runtime_loading_disabled_reason() {
            return self
                .preloaded_grammars
                .get(normalized.as_ref())
                .cloned()
                .ok_or(RuntimeLoaderError::RuntimeDisabled { reason });
        }

        if let Some(library_path) = language.grammar_library_path(&self.runtime_roots) {
            if library_path.exists() {
                let canonical_library_path = canonicalize_or_original(library_path.clone());
                self.ensure_library_within_runtime_roots(&canonical_library_path)?;
                if let Some(handle) = self
                    .grammar_cache
                    .get(&canonical_library_path)
                    .filter(|handle| grammar_handle_is_fresh(handle))
                {
                    return Ok(handle.clone());
                }
                self.grammar_cache.remove(&canonical_library_path);
                let symbol_name = language
                    .grammar_symbol_name()
                    .map(str::to_owned)
                    .unwrap_or_else(|| default_symbol_name(language.grammar_id()));
                let loaded = match Loader::load_language(&canonical_library_path, &symbol_name) {
                    Ok(loaded) => loaded,
                    Err(error) => {
                        // An installed grammar the host cannot load (stale, or
                        // built by an incompatible toolchain) must not shadow the
                        // in-process grammar that test and `test-grammars` builds
                        // preload, or tree-sitter tests would depend on whatever
                        // grammar artifacts happen to be present on the host.
                        // Outside those builds the preload map is empty, so the
                        // original error still surfaces.
                        if let Some(handle) = self.preloaded_grammars.get(normalized.as_ref()) {
                            return Ok(handle.clone());
                        }
                        return Err(error.into());
                    }
                };
                let handle =
                    GrammarHandle::from_loaded(loaded, canonical_library_path.clone(), symbol_name);
                self.grammar_cache.insert(canonical_library_path, handle.clone());
                return Ok(handle);
            }
        }

        self.preloaded_grammars.get(normalized.as_ref()).cloned().ok_or_else(|| {
            RuntimeLoaderError::MissingGrammar {
                language_id: canonical_id.to_string(),
                path: language.grammar_library_path(&self.runtime_roots),
            }
        })
    }

    fn ensure_library_within_runtime_roots(&self, path: &Path) -> Result<(), RuntimeLoaderError> {
        let allowed_roots = [
            self.runtime_roots.grammar_dir_for(RuntimeConfigSource::Bundled),
            self.runtime_roots.grammar_dir_for(RuntimeConfigSource::User),
            self.workspace_runtime_root().map(|root| root.join(GRAMMARS_DIR_NAME)),
        ]
        .into_iter()
        .flatten()
        .map(canonicalize_or_original)
        .collect::<Vec<_>>();

        if allowed_roots.iter().any(|root| path.starts_with(root)) {
            Ok(())
        } else {
            Err(RuntimeLoaderError::GrammarOutsideRuntimeRoot {
                path: path.to_path_buf(),
                allowed_roots,
            })
        }
    }

    fn discover_upstream_standard_query_paths(&self) -> HashMap<String, RuntimeStandardQueryPaths> {
        let parser_lib_path = self
            .runtime_roots
            .grammar_dir_for(RuntimeConfigSource::User)
            .unwrap_or_else(|| self.runtime_roots.user_root().join(GRAMMARS_DIR_NAME));
        let mut loader = Loader::with_parser_lib_path(parser_lib_path);
        let _ = loader.find_all_languages(&self.loader_config);

        let mut query_paths = HashMap::new();
        for (configuration, _) in loader.get_all_language_configurations() {
            let paths = RuntimeStandardQueryPaths::from_loader_configuration(configuration);
            if paths.is_empty() {
                continue;
            }
            query_paths.insert(normalize_lookup_key(&configuration.language_name), paths);
        }
        query_paths
    }

    pub(crate) fn resolve_query_source_uncached(
        &self,
        canonical_id: &str,
        kind: RuntimeQueryKind,
        stack: &mut Vec<String>,
    ) -> Result<Option<ResolvedQuerySource>, RuntimeLoaderError> {
        let Some(language) = self.languages.get(canonical_id) else {
            return Err(RuntimeLoaderError::UnknownLanguage {
                requested: canonical_id.to_string(),
            });
        };

        let visit_key = format!("{}:{:?}", language.canonical_id(), kind);
        if stack.iter().any(|entry| entry == &visit_key) {
            let mut chain = stack.clone();
            chain.push(visit_key);
            return Err(RuntimeLoaderError::QueryInheritanceCycle { kind, chain });
        }
        stack.push(visit_key);

        let mut source = String::new();
        let mut paths = Vec::new();
        let mut ranges = Vec::new();

        for path in self.query_source_paths(language, kind) {
            let content = fs::read_to_string(&path)
                .map_err(|error| RuntimeLoaderError::QueryIo { kind, path: path.clone(), error })?;
            let inherited = super::queries::inherited_languages(&content);
            for inherited_language in inherited {
                let parent_canonical = self
                    .language_for_name(&inherited_language)
                    .map(|language| language.canonical_id().to_string());
                // `_typescript`/`_javascript` style bases normalize to the
                // language itself (aliases strip leading underscores);
                // inheriting from yourself is a no-op.
                if parent_canonical.as_deref() == Some(language.canonical_id()) {
                    continue;
                }
                let parent_source = match parent_canonical {
                    Some(parent_canonical) => {
                        self.resolve_query_source_uncached(&parent_canonical, kind, stack)?
                    }
                    // Unknown language: the bundled runtime also targets
                    // shared query directories (e.g. `ecma` for the JS/TS
                    // family); read the directory directly and skip when it
                    // has no file for this kind.
                    None => self.resolve_query_dir_source(&inherited_language, kind)?,
                };
                if let Some((parent_source, parent_paths, parent_ranges)) = parent_source {
                    let offset = source.len();
                    source.push_str(&parent_source);
                    paths.extend(parent_paths);
                    ranges.extend(
                        parent_ranges.into_iter().map(|(path, range)| {
                            (path, (range.start + offset)..(range.end + offset))
                        }),
                    );
                }
            }
            let start = source.len();
            source.push_str(&content);
            if !content.ends_with('\n') {
                source.push('\n');
            }
            let end = source.len();
            paths.push(path.clone());
            ranges.push((path, start..end));
        }

        stack.pop();

        if paths.is_empty() { Ok(None) } else { Ok(Some((source, paths, ranges))) }
    }

    /// Reads `<runtime>/queries/<dir>/<kind>` across the bundled, user, and
    /// workspace roots for inheritance targets that are query directories
    /// rather than languages (e.g. `ecma` shared by the JS/TS family).
    ///
    /// Returns `Ok(None)` when no root ships a file for this kind; missing
    /// directories are not errors because the query dir is shared and each
    /// kind is optional.
    fn resolve_query_dir_source(
        &self,
        query_dir: &str,
        kind: RuntimeQueryKind,
    ) -> Result<Option<ResolvedQuerySource>, RuntimeLoaderError> {
        let mut source = String::new();
        let mut paths = Vec::new();
        let mut ranges = Vec::new();
        for root in [
            self.runtime_roots.root_for(RuntimeConfigSource::Bundled),
            self.runtime_roots.root_for(RuntimeConfigSource::User),
            self.workspace_runtime_root(),
        ]
        .into_iter()
        .flatten()
        {
            let path = root
                .join(QUERIES_DIR_NAME)
                .join(runtime_query_dir_name(query_dir))
                .join(kind.file_name());
            if !path.exists() {
                continue;
            }
            let content = fs::read_to_string(&path)
                .map_err(|error| RuntimeLoaderError::QueryIo { kind, path: path.clone(), error })?;
            let start = source.len();
            source.push_str(&content);
            if !content.ends_with('\n') {
                source.push('\n');
            }
            let end = source.len();
            paths.push(path.clone());
            ranges.push((path, start..end));
        }
        if paths.is_empty() { Ok(None) } else { Ok(Some((source, paths, ranges))) }
    }

    fn query_overlay_paths(
        &self,
        language: &RuntimeLanguage,
        kind: RuntimeQueryKind,
    ) -> Vec<PathBuf> {
        [
            self.runtime_roots
                .query_dir_for(RuntimeConfigSource::Bundled, language.query_language()),
            self.runtime_roots.query_dir_for(RuntimeConfigSource::User, language.query_language()),
            self.workspace_runtime_root().map(|root| {
                root.join(QUERIES_DIR_NAME).join(runtime_query_dir_name(language.query_language()))
            }),
        ]
        .into_iter()
        .flatten()
        .map(|dir| dir.join(kind.file_name()))
        .filter(|path| path.exists())
        .collect()
    }

    pub(crate) fn query_source_paths(
        &self,
        language: &RuntimeLanguage,
        kind: RuntimeQueryKind,
    ) -> Vec<PathBuf> {
        let overlay_paths = self.query_overlay_paths(language, kind);
        if !overlay_paths.is_empty() {
            return overlay_paths;
        }

        language
            .standard_query_paths(kind)
            .into_iter()
            .flatten()
            .filter(|path| path.exists())
            .cloned()
            .collect()
    }

    fn detect_language_with_source(
        &self,
        file_path: Option<&Path>,
        first_line: Option<&str>,
        content: Option<&str>,
    ) -> Option<(&RuntimeLanguage, RuntimeLanguageDetectionSource)> {
        let ordered_languages = self.ordered_languages();

        if let Some(first_line) = first_line {
            if let Some(language) = ordered_languages.iter().copied().find(|language| {
                language
                    .shebangs()
                    .iter()
                    .any(|marker| super::helpers::shebang_matches(marker, first_line))
            }) {
                return Some((language, RuntimeLanguageDetectionSource::Shebang));
            }
        }

        if let Some(path) = file_path {
            if let Some(language) = ordered_languages.iter().copied().find(|language| {
                language.globs().iter().any(|glob| super::helpers::path_matches_glob(path, glob))
            }) {
                return Some((language, RuntimeLanguageDetectionSource::Glob));
            }
        }

        if let Some(path) = file_path.and_then(|path| self.language_for_path(path)) {
            return Some((path, RuntimeLanguageDetectionSource::FileType));
        }

        if let Some(first_line) = first_line {
            if let Some(language) = ordered_languages.iter().copied().find(|language| {
                language
                    .first_line_regex
                    .as_deref()
                    .is_some_and(|pattern| super::helpers::regex_matches(pattern, first_line))
            }) {
                return Some((language, RuntimeLanguageDetectionSource::FirstLineRegex));
            }
        }

        if let Some(content) = content {
            if let Some(language) = ordered_languages.iter().copied().find(|language| {
                language
                    .content_regex
                    .as_deref()
                    .is_some_and(|pattern| super::helpers::regex_matches(pattern, content))
            }) {
                return Some((language, RuntimeLanguageDetectionSource::ContentRegex));
            }
        }

        None
    }

    fn ordered_languages(&self) -> Vec<&RuntimeLanguage> {
        let mut languages = self.languages.values().collect::<Vec<_>>();
        languages.sort_by(|left, right| {
            right
                .match_priority()
                .cmp(&left.match_priority())
                .then_with(|| left.canonical_id().cmp(right.canonical_id()))
        });
        languages
    }

    pub(crate) fn resolve_languages_for_operation(
        &self,
        requested_languages: &[String],
        include_all: bool,
    ) -> Result<Vec<RuntimeLanguage>, RuntimeOperationError> {
        if include_all {
            let mut languages = self
                .languages()
                .filter(|language| language.grammar_library_name().is_some())
                .filter(|language| self.language_allowed_for_operation(language).is_ok())
                .cloned()
                .collect::<Vec<_>>();
            languages.sort_by(|left, right| left.canonical_id().cmp(right.canonical_id()));
            return Ok(languages);
        }

        if requested_languages.is_empty() {
            return Err(RuntimeOperationError::config_merge(
                "pass --all or at least one --language for runtime operations",
            ));
        }

        let mut resolved = BTreeMap::new();
        for requested in requested_languages {
            let language = self.language_for_name(requested).ok_or_else(|| {
                RuntimeOperationError::config_merge(format!(
                    "unknown runtime language `{requested}`"
                ))
            })?;
            self.language_allowed_for_operation(language)?;
            resolved.insert(language.canonical_id().to_string(), language.clone());
        }
        Ok(resolved.into_values().collect())
    }

    fn workspace_runtime_root(&self) -> Option<&Path> {
        self.workspace_runtime_trusted.then_some(()).and(self.runtime_roots.workspace_root())
    }

    fn language_allowed_for_operation(
        &self,
        language: &RuntimeLanguage,
    ) -> Result<(), RuntimeOperationError> {
        if language.asset_source() == RuntimeConfigSource::Workspace
            && self.workspace_runtime_root().is_none()
        {
            let plan = grammar_fetch_plan_for_language(language)?;
            return Err(RuntimeOperationError::grammar_source(format!(
                "{} requires trusted workspace runtime config",
                plan.diagnostic_summary(language.canonical_id())
            )));
        }
        Ok(())
    }

    fn index_language_aliases(
        &self,
        language: &RuntimeLanguage,
        alias_index: &mut HashMap<String, String>,
    ) -> Result<(), RuntimeLoaderError> {
        let mut keys = vec![language.display_name.clone(), language.canonical_id.clone()];
        keys.extend(language.aliases.iter().cloned());
        for key in keys {
            let normalized = normalize_lookup_key(&key);
            match alias_index.get(&normalized) {
                Some(existing) if existing != language.canonical_id() => {
                    return Err(RuntimeLoaderError::AmbiguousAlias {
                        alias: key,
                        first_language: existing.clone(),
                        second_language: language.canonical_id.clone(),
                    });
                }
                Some(_) => {}
                None => {
                    alias_index.insert(normalized, language.canonical_id.clone());
                }
            }
        }
        Ok(())
    }

    fn index_language_file_types(
        &self,
        language: &RuntimeLanguage,
        file_type_index: &mut HashMap<String, FileTypeOwner>,
    ) -> Result<(), RuntimeLoaderError> {
        let register = |file_type: &str, index: &mut HashMap<String, FileTypeOwner>| {
            let normalized = file_type.to_ascii_lowercase();
            match index.get(&normalized) {
                Some(existing)
                    if existing.canonical_id != language.canonical_id
                        && existing.priority == language.match_priority =>
                {
                    Err(RuntimeLoaderError::AmbiguousFileType {
                        file_type: normalized,
                        first_language: existing.canonical_id.clone(),
                        second_language: language.canonical_id.clone(),
                    })
                }
                Some(existing) if existing.priority > language.match_priority => Ok(()),
                _ => {
                    index.insert(
                        normalized,
                        FileTypeOwner {
                            canonical_id: language.canonical_id.clone(),
                            priority: language.match_priority,
                        },
                    );
                    Ok(())
                }
            }
        };
        // Extensions first, then exact basenames so a basename wins the
        // shared lowercased key space against another language's extension.
        for file_type in &language.file_types {
            register(file_type, file_type_index)?;
        }
        for filename in &language.filenames {
            register(filename, file_type_index)?;
        }
        Ok(())
    }
}
