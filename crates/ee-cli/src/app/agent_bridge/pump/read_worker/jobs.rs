//! Background worker job execution for bridge reads, listings, searches, and
//! git reads.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use ee_agent_host::AgentError;
use ignore::WalkBuilder;

use super::{DirectoryOpenBuffer, TextSearchSnapshot, WorkerJobKind, WorkerPayload};
use crate::app::agent_bridge::app_proxy_ops::{
    git_changed_files_result_at, git_diff_file_value_at, git_diff_staged_value_at,
    git_diff_value_at, git_log_value_at, git_status_value_at,
};
use crate::app::agent_bridge::app_search::{
    PROXY_LIST_DIRECTORY_LIMIT, PROXY_SEARCH_FILES_LIMIT, PROXY_SEARCH_REGEX_TIMEOUT,
    PROXY_SEARCH_TEXT_LIMIT, PathMatcher, entry_size, file_kind, is_hidden_path,
    trim_regex_context, trim_search_context, visible_child_paths, visible_descendant_paths,
};
use crate::app::agent_bridge::read::read_disk_text_window_with_cache;
use crate::app::agent_bridge::read_cache::SharedEphemeralFileCache;

pub(super) fn execute_job(
    kind: &WorkerJobKind,
    cache: &SharedEphemeralFileCache,
) -> Result<WorkerPayload, AgentError> {
    match kind {
        WorkerJobKind::ReadWindow { path, line, limit } => {
            read_disk_text_window_with_cache(cache, path, *line, *limit).map(WorkerPayload::Text)
        }
        WorkerJobKind::ListDirectory { canonical, include_hidden_ignored, open_buffers } => {
            run_list_directory(canonical, *include_hidden_ignored, open_buffers)
                .map(WorkerPayload::Json)
        }
        WorkerJobKind::SearchFiles { include_hidden_ignored, roots, matcher, open_buffers } => {
            run_search_files(*include_hidden_ignored, roots, matcher, open_buffers)
                .map(WorkerPayload::Json)
        }
        WorkerJobKind::SearchText { query, snapshot } => {
            run_text_search(snapshot, cache, |path, line_number, line| {
                Ok(line.contains(query.as_str()).then(|| ee_mcp::TextMatch {
                    path: path.display().to_string(),
                    line: line_number,
                    context: trim_search_context(line, query),
                }))
            })
            .and_then(|matches| {
                serde_json::to_value(ee_mcp::SearchTextResult {
                    truncated: matches.len() >= PROXY_SEARCH_TEXT_LIMIT,
                    matches,
                })
                .map(WorkerPayload::Json)
                .map_err(|error| AgentError::HandlerError(error.to_string()))
            })
        }
        WorkerJobKind::SearchTextRegex { regex, file_glob, snapshot, deadline } => {
            let roots = &snapshot.roots;
            run_text_search(snapshot, cache, |path, line_number, line| {
                if Instant::now() >= *deadline {
                    return Err(AgentError::Io(format!(
                        "regex search timed out after {PROXY_SEARCH_REGEX_TIMEOUT:?}"
                    )));
                }
                if let Some(matcher) = file_glob {
                    let rel =
                        roots.iter().find_map(|root| path.strip_prefix(root).ok()).unwrap_or(path);
                    if !matcher(rel, path) {
                        return Ok(None);
                    }
                }
                Ok(regex.is_match(line).then(|| ee_mcp::TextMatch {
                    path: path.display().to_string(),
                    line: line_number,
                    context: trim_regex_context(line, regex),
                }))
            })
            .and_then(|matches| {
                serde_json::to_value(ee_mcp::SearchTextResult {
                    truncated: matches.len() >= PROXY_SEARCH_TEXT_LIMIT,
                    matches,
                })
                .map(WorkerPayload::Json)
                .map_err(|error| AgentError::HandlerError(error.to_string()))
            })
        }
        WorkerJobKind::SearchTextInFiles { query, matcher, snapshot } => {
            let roots = &snapshot.roots;
            run_text_search(snapshot, cache, |path, line_number, line| {
                let rel =
                    roots.iter().find_map(|root| path.strip_prefix(root).ok()).unwrap_or(path);
                if !matcher(rel, path) || !line.contains(query.as_str()) {
                    return Ok(None);
                }
                Ok(Some(ee_mcp::TextMatch {
                    path: path.display().to_string(),
                    line: line_number,
                    context: trim_search_context(line, query),
                }))
            })
            .and_then(|matches| {
                serde_json::to_value(ee_mcp::SearchTextResult {
                    truncated: matches.len() >= PROXY_SEARCH_TEXT_LIMIT,
                    matches,
                })
                .map(WorkerPayload::Json)
                .map_err(|error| AgentError::HandlerError(error.to_string()))
            })
        }
        WorkerJobKind::GitStatus { root } => git_status_value_at(root).map(WorkerPayload::Json),
        WorkerJobKind::GitLog { root, limit } => {
            git_log_value_at(root, *limit).map(WorkerPayload::Json)
        }
        WorkerJobKind::GitDiff { root } => git_diff_value_at(root).map(WorkerPayload::Json),
        WorkerJobKind::GitDiffStaged { root } => {
            git_diff_staged_value_at(root).map(WorkerPayload::Json)
        }
        WorkerJobKind::GitDiffFile { root, path } => {
            git_diff_file_value_at(root, path).map(WorkerPayload::Json)
        }
        WorkerJobKind::ChangedFiles { root, open_buffers } => {
            git_changed_files_result_at(root, open_buffers)
                .and_then(|result| {
                    serde_json::to_value(result)
                        .map_err(|error| AgentError::HandlerError(error.to_string()))
                })
                .map(WorkerPayload::Json)
        }
    }
}

enum SearchFileContent {
    Cached(Arc<crate::app::agent_bridge::read_cache::CachedFile>),
    Owned(String),
}

impl SearchFileContent {
    fn as_str(&self) -> &str {
        match self {
            Self::Cached(file) => &file.content,
            Self::Owned(content) => content,
        }
    }
}

fn search_file_content(cache: &SharedEphemeralFileCache, path: &Path) -> Option<SearchFileContent> {
    if let Some(cached) = cache.get_or_load(path) {
        return Some(SearchFileContent::Cached(cached));
    }
    std::fs::read_to_string(path).ok().map(SearchFileContent::Owned)
}

fn search_text_content(
    path: &Path,
    content: &str,
    match_line: &mut impl FnMut(&Path, u32, &str) -> Result<Option<ee_mcp::TextMatch>, AgentError>,
    matches: &mut Vec<ee_mcp::TextMatch>,
) -> Result<bool, AgentError> {
    for (index, line) in content.lines().enumerate() {
        if let Some(text_match) =
            match_line(path, u32::try_from(index + 1).unwrap_or(u32::MAX), line)?
        {
            matches.push(text_match);
            if matches.len() >= PROXY_SEARCH_TEXT_LIMIT {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn run_text_search(
    snapshot: &TextSearchSnapshot,
    cache: &SharedEphemeralFileCache,
    mut match_line: impl FnMut(&Path, u32, &str) -> Result<Option<ee_mcp::TextMatch>, AgentError>,
) -> Result<Vec<ee_mcp::TextMatch>, AgentError> {
    let mut matches = Vec::new();
    let mut seen_paths = HashSet::new();
    for entry in &snapshot.open_buffers {
        seen_paths.insert(entry.canonical.clone());
        seen_paths.insert(entry.path.clone());
        if let Some(lines) = &entry.lines {
            for (index, line) in lines.iter().enumerate() {
                if let Some(text_match) =
                    match_line(&entry.path, u32::try_from(index + 1).unwrap_or(u32::MAX), line)?
                {
                    matches.push(text_match);
                    if matches.len() >= PROXY_SEARCH_TEXT_LIMIT {
                        return Ok(matches);
                    }
                }
            }
            continue;
        }
        let Some(file) = search_file_content(cache, &entry.path) else {
            continue;
        };
        if search_text_content(&entry.path, file.as_str(), &mut match_line, &mut matches)? {
            return Ok(matches);
        }
    }
    'roots: for root in &snapshot.roots {
        let walker = WalkBuilder::new(root)
            .hidden(true)
            .ignore(true)
            .git_ignore(true)
            .git_exclude(true)
            .parents(true)
            .build();
        for entry in walker.flatten() {
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                continue;
            }
            let path = entry.into_path();
            if !seen_paths.insert(path.clone()) {
                continue;
            }
            let Some(file) = search_file_content(cache, &path) else {
                continue;
            };
            for (index, line) in file.as_str().lines().enumerate() {
                if let Some(text_match) =
                    match_line(&path, u32::try_from(index + 1).unwrap_or(u32::MAX), line)?
                {
                    matches.push(text_match);
                    if matches.len() >= PROXY_SEARCH_TEXT_LIMIT {
                        break 'roots;
                    }
                }
            }
        }
    }
    Ok(matches)
}

fn run_list_directory(
    canonical: &Path,
    include_hidden_ignored: bool,
    open_buffers: &[DirectoryOpenBuffer],
) -> Result<serde_json::Value, AgentError> {
    if !canonical.is_dir() {
        return Err(AgentError::invalid_params(format!(
            "path is not a directory: {}",
            canonical.display()
        )));
    }
    let mut truncated = false;
    let visible =
        if include_hidden_ignored { visible_child_paths(canonical) } else { Default::default() };
    let walker = if include_hidden_ignored {
        WalkBuilder::new(canonical)
            .max_depth(Some(1))
            .hidden(false)
            .ignore(false)
            .git_ignore(false)
            .git_exclude(false)
            .parents(false)
            .build()
    } else {
        WalkBuilder::new(canonical)
            .max_depth(Some(1))
            .hidden(true)
            .ignore(true)
            .git_ignore(true)
            .git_exclude(true)
            .parents(true)
            .build()
    };
    let mut entries = BTreeMap::new();
    for entry in walker.flatten() {
        if entry.depth() == 0 {
            continue;
        }
        let entry_path = entry.into_path();
        if entry_path.parent() != Some(canonical) {
            continue;
        }
        if entries.len() >= PROXY_LIST_DIRECTORY_LIMIT {
            truncated = true;
            break;
        }
        let hidden = is_hidden_path(&entry_path);
        let ignored = !visible.contains(&entry_path);
        let value = if include_hidden_ignored {
            serde_json::to_value(ee_mcp::DirectoryEntryAll {
                path: entry_path.display().to_string(),
                kind: file_kind(&entry_path),
                size: entry_size(&entry_path),
                hidden,
                ignored,
            })
        } else {
            serde_json::to_value(ee_mcp::DirectoryEntry {
                path: entry_path.display().to_string(),
                kind: file_kind(&entry_path),
                size: entry_size(&entry_path),
            })
        }
        .map_err(|error| AgentError::HandlerError(error.to_string()))?;
        entries.insert(entry_path.clone(), value);
    }
    if !truncated {
        for buf in open_buffers {
            if entries.len() >= PROXY_LIST_DIRECTORY_LIMIT {
                truncated = true;
                break;
            }
            entries.entry(buf.path.clone()).or_insert_with(|| {
                if include_hidden_ignored {
                    serde_json::to_value(ee_mcp::DirectoryEntryAll {
                        path: buf.path.display().to_string(),
                        kind: String::from("file"),
                        size: buf.size,
                        hidden: is_hidden_path(&buf.path),
                        ignored: !visible.contains(&buf.path),
                    })
                    .expect("directory entry serializes")
                } else {
                    serde_json::to_value(ee_mcp::DirectoryEntry {
                        path: buf.path.display().to_string(),
                        kind: String::from("file"),
                        size: buf.size,
                    })
                    .expect("directory entry serializes")
                }
            });
        }
    }
    if include_hidden_ignored {
        serde_json::to_value(ee_mcp::ListDirectoryAllResult {
            entries: entries
                .into_values()
                .map(|value| serde_json::from_value(value).expect("directory entry parses"))
                .collect(),
            truncated,
        })
        .map_err(|error| AgentError::HandlerError(error.to_string()))
    } else {
        serde_json::to_value(ee_mcp::ListDirectoryResult {
            entries: entries
                .into_values()
                .map(|value| serde_json::from_value(value).expect("directory entry parses"))
                .collect(),
            truncated,
        })
        .map_err(|error| AgentError::HandlerError(error.to_string()))
    }
}

fn run_search_files(
    include_hidden_ignored: bool,
    roots: &[PathBuf],
    matcher: &PathMatcher,
    open_buffers: &[PathBuf],
) -> Result<serde_json::Value, AgentError> {
    let visible_by_root = if include_hidden_ignored {
        roots
            .iter()
            .cloned()
            .map(|root| {
                let visible = visible_descendant_paths(&root);
                (root, visible)
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let mut matches = BTreeMap::new();
    let mut truncated = false;
    for root in roots {
        let walker = if include_hidden_ignored {
            WalkBuilder::new(root)
                .hidden(false)
                .ignore(false)
                .git_ignore(false)
                .git_exclude(false)
                .parents(false)
                .build()
        } else {
            WalkBuilder::new(root)
                .hidden(true)
                .ignore(true)
                .git_ignore(true)
                .git_exclude(true)
                .parents(true)
                .build()
        };
        for entry in walker.flatten() {
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                continue;
            }
            let path = entry.into_path();
            let rel = path.strip_prefix(root).unwrap_or(&path);
            if !matcher(rel, &path) {
                continue;
            }
            let path_text = path.display().to_string();
            if include_hidden_ignored {
                let visible = visible_by_root
                    .iter()
                    .find(|(candidate, _)| candidate == root)
                    .map(|(_, visible)| visible);
                matches.entry(path_text.clone()).or_insert_with(|| {
                    serde_json::to_value(ee_mcp::FileMatch {
                        path: path_text,
                        hidden: is_hidden_path(&path),
                        ignored: visible.is_some_and(|visible| !visible.contains(&path)),
                    })
                    .expect("file match serializes")
                });
            } else {
                matches.entry(path_text).or_insert(serde_json::Value::Null);
            }
            if matches.len() >= PROXY_SEARCH_FILES_LIMIT {
                truncated = true;
                break;
            }
        }
        if truncated {
            break;
        }
    }
    if !truncated {
        for path in open_buffers {
            let rel = roots.iter().find_map(|root| path.strip_prefix(root).ok()).unwrap_or(path);
            if !matcher(rel, path) {
                continue;
            }
            let path_text = path.display().to_string();
            if include_hidden_ignored {
                let ignored = visible_by_root
                    .iter()
                    .find(|(root, _)| path.starts_with(root))
                    .is_some_and(|(_, visible)| !visible.contains(path));
                matches.entry(path_text.clone()).or_insert_with(|| {
                    serde_json::to_value(ee_mcp::FileMatch {
                        path: path_text,
                        hidden: is_hidden_path(path),
                        ignored,
                    })
                    .expect("file match serializes")
                });
            } else {
                matches.entry(path_text).or_insert(serde_json::Value::Null);
            }
            if matches.len() >= PROXY_SEARCH_FILES_LIMIT {
                truncated = true;
                break;
            }
        }
    }
    if include_hidden_ignored {
        serde_json::to_value(ee_mcp::SearchFilesAllResult {
            matches: matches
                .into_values()
                .map(|value| serde_json::from_value(value).expect("file match parses"))
                .collect(),
            truncated,
        })
        .map_err(|error| AgentError::HandlerError(error.to_string()))
    } else {
        serde_json::to_value(ee_mcp::SearchFilesResult {
            matches: matches.into_keys().collect(),
            truncated,
        })
        .map_err(|error| AgentError::HandlerError(error.to_string()))
    }
}
