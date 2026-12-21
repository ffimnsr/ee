//! Bounded text-read helpers and `impl App` read path.

use std::io::BufRead;

use ee_agent_host::{AgentError, ClientRequestResponse, ClientRequestResult};
use ee_agent_protocol::{ReadTextFileRequest, ReadTextFileResponse, SessionId};
use tokio::sync::oneshot;

use crate::backend::LineSlot;

use super::super::*;

use super::app_search::paths_equivalent;
use super::read_cache::EphemeralFileCache;
use super::write::ActionLogEntry;

/// Session key and fingerprint used for normalized read evaluations
/// (Phase 4): reads are prompt-free today and never record session
/// decisions, so the session state stays empty for these keys.
pub(super) const READ_SESSION: &str = "read";
pub(super) const READ_FINGERPRINT: &str = "read";

/// Hard cap on lines served by one unbounded `fs/read_text_file`.
pub(crate) const BRIDGE_READ_MAX_LINES: usize = 100_000;
/// Hard cap on bytes served by one unbounded `fs/read_text_file`.
pub(crate) const BRIDGE_READ_MAX_BYTES: usize = 1024 * 1024;

/// Authoritative whole text resolution for an open buffer path.
pub(super) enum OpenBufferWholeText {
    /// No open buffer matches, or a pristine partial cache should fall back to
    /// the authoritative on-disk bytes.
    Missing,
    /// The matching buffer is in VLF mode; full text is unavailable by design.
    Vlf,
    /// Fully loaded in-memory buffer text.
    Content(String),
}

impl App {
    /// Returns the ephemeral disk cache, clearing it when the workspace scope
    /// changed since the previous access (for example after `:cd`).
    pub(super) fn ephemeral_file_cache_mut(&mut self) -> &mut EphemeralFileCache {
        let scope_changed = match self.ephemeral_file_cache_scope.as_ref() {
            Some((working_dir, roots)) => {
                working_dir != &self.working_dir
                    || roots.len() != self.agents.additional_workspace_roots.len()
                    || roots
                        .iter()
                        .zip(self.agents.additional_workspace_roots.iter())
                        .any(|(saved, current)| saved != current)
            }
            None => true,
        };
        if scope_changed {
            self.ephemeral_file_cache.clear();
            self.ephemeral_file_cache_scope = Some((
                self.working_dir.clone(),
                self.agents.additional_workspace_roots.iter().cloned().collect(),
            ));
        }
        &mut self.ephemeral_file_cache
    }

    /// Resolves the authoritative whole text for an open buffer matching `path`.
    ///
    /// A pristine partial buffer returns `Missing` so callers fall back to disk
    /// bytes; a dirty partial buffer first syncs the whole document from xi-core
    /// so unsaved edits outside the viewport are included. Incomplete caches
    /// fail instead of being silently replaced with empty/truncated text.
    pub(super) fn resolve_open_buffer_whole_text(
        &mut self,
        path: &std::path::Path,
    ) -> Result<OpenBufferWholeText, AgentError> {
        let Some((buf_id, is_vlf, pristine, fully_cached)) = self
            .backend
            .all_bufs()
            .iter()
            .find(|buf| buf.path.as_deref().is_some_and(|p| paths_equivalent(p, path)))
            .map(|buf| (buf.id, buf.is_vlf, buf.pristine, buf.is_fully_cached()))
        else {
            return Ok(OpenBufferWholeText::Missing);
        };
        if is_vlf {
            return Ok(OpenBufferWholeText::Vlf);
        }
        if !fully_cached {
            if pristine {
                return Ok(OpenBufferWholeText::Missing);
            }
            self.backend.sync_pending_events_for_whole_document().map_err(|error| {
                AgentError::Io(format!("cannot load open buffer {}: {error}", path.display()))
            })?;
        }
        let Some(buf) = self.backend.all_bufs().iter().find(|buf| buf.id == buf_id) else {
            return Ok(OpenBufferWholeText::Missing);
        };
        match buf.whole_text() {
            Some(text) => Ok(OpenBufferWholeText::Content(text)),
            None => Err(AgentError::HandlerError(format!(
                "open buffer is not fully loaded: {}",
                path.display()
            ))),
        }
    }
    pub(super) fn session_thread(&self, session_id: &SessionId) -> Option<usize> {
        self.agents.thread_index(session_id.0.as_ref())
    }

    /// Validates and answers an `fs/read_text_file` request.
    ///
    /// Open buffers win over disk (unsaved in-memory text is returned);
    /// unopened files are read from disk only when inside the workspace.
    pub(super) fn bridge_read_file(
        &mut self,
        request: &ReadTextFileRequest,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        if !request.path.is_absolute() {
            let _ = reply.send(Err(AgentError::invalid_params("path must be absolute")));
            return;
        }
        if let Err(error) = validate_read_window(request.line, request.limit, None) {
            let _ = reply.send(Err(error));
            return;
        }
        if !self.path_in_effective_read_scope(&request.path) {
            let _ = reply.send(Err(AgentError::invalid_params(format!(
                "path outside allowed workspace: {}",
                request.path.display()
            ))));
            return;
        }

        // Open buffer first: the in-memory snapshot is authoritative when its
        // line cache covers the request. Pristine partial caches fall through
        // to disk; dirty partial caches sync from the core before reading.
        match self.read_open_buffer_window(&request.path, request.line, request.limit) {
            Ok(Some((content, bytes))) => {
                let session_id = request.session_id.0.to_string();
                self.agents.action_log.push(ActionLogEntry::Read {
                    path: request.path.clone(),
                    bytes,
                    session_id: session_id.clone(),
                });
                if let Some(thread) = self.session_thread(&request.session_id) {
                    self.agents.threads[thread]
                        .push_turn_notice(format!("agent read: {}", request.path.display()));
                }
                let _ = reply.send(Ok(ClientRequestResponse::ReadTextFile(
                    ReadTextFileResponse::new(content),
                )));
                return;
            }
            Ok(None) => {}
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        }

        // Disk fallback after containment check above: serve the requested
        // window from the stat-validated cache, or stream from disk when the
        // file is too large, non-UTF-8, or unavailable.
        match self.read_disk_text_window_cached(&request.path, request.line, request.limit) {
            Ok(content) => {
                let bytes = content.len();
                self.agents.action_log.push(ActionLogEntry::Read {
                    path: request.path.clone(),
                    bytes,
                    session_id: request.session_id.0.to_string(),
                });
                let _ = reply.send(Ok(ClientRequestResponse::ReadTextFile(
                    ReadTextFileResponse::new(content),
                )));
            }
            Err(error) => {
                let _ = reply.send(Err(error));
            }
        }
    }

    /// Serves a disk line window through the stat-validated ephemeral cache
    /// with streaming fallback for uncacheable files.
    pub(super) fn read_disk_text_window_cached(
        &mut self,
        path: &std::path::Path,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<String, AgentError> {
        validate_read_window(line, limit, None)?;
        if let Some(cached) = self.ephemeral_file_cache_mut().get_or_load(path) {
            return cached.window(line, limit);
        }
        read_disk_text_window(path, line, limit)
    }

    /// Reads an open buffer window when cached text is authoritative.
    ///
    /// A pristine buffer with a partial line cache falls through to disk (the
    /// on-disk bytes are authoritative); a dirty partial buffer syncs the whole
    /// document from the core so unsaved edits outside the viewport are not
    /// replaced by empty cached slots.
    pub(super) fn read_open_buffer_window(
        &mut self,
        path: &std::path::Path,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<Option<(String, usize)>, AgentError> {
        let Some(index) = self
            .backend
            .all_bufs()
            .iter()
            .position(|buf| buf.path.as_deref().is_some_and(|p| paths_equivalent(p, path)))
        else {
            return Ok(None);
        };
        let (is_vlf, pristine, fully_cached) = {
            let buf = &self.backend.all_bufs()[index];
            (buf.is_vlf, buf.pristine, buf.is_fully_cached())
        };
        if !is_vlf && !fully_cached {
            if pristine {
                return Ok(None);
            }
            self.backend.sync_pending_events_for_whole_document().map_err(|error| {
                AgentError::Io(format!("cannot load open buffer {}: {error}", path.display()))
            })?;
        }
        let Some(buf) = self
            .backend
            .all_bufs()
            .iter()
            .find(|buf| buf.path.as_deref().is_some_and(|p| paths_equivalent(p, path)))
        else {
            return Ok(None);
        };
        let mut request = ReadTextFileRequest::new(SessionId::new("proxy"), path.to_path_buf());
        request.line = line;
        request.limit = limit;
        let (content, bytes) = self.read_from_buffer(buf, &request)?;
        Ok(Some((content, bytes)))
    }

    /// Serves a read from an open buffer, applying ACP line/limit semantics
    /// (1-based `line`, optional `limit`, both enforced against caps).
    pub(super) fn read_from_buffer(
        &self,
        buf: &crate::buffer::BufState,
        request: &ReadTextFileRequest,
    ) -> Result<(String, usize), AgentError> {
        let raw_line_count = buf.line_count();
        // Match `split_lines(whole_text())`: a trailing empty editor line
        // produced by a final newline is not a phantom readable line. Only a
        // loaded empty line counts; an invalid cache slot must stay missing.
        let line_count = if raw_line_count > 1
            && matches!(
                buf.line_slot(raw_line_count - 1),
                Some(LineSlot::Known(line)) if line.text.is_empty()
            ) {
            raw_line_count - 1
        } else {
            raw_line_count
        };
        let start = validate_read_window(request.line, request.limit, Some(line_count))?;
        if buf.is_vlf {
            if request.line.is_none() && request.limit.is_none() {
                return Err(AgentError::invalid_params(
                    "unbounded reads are not supported for very large files",
                ));
            }
            let count = request.limit.map(|limit| limit as usize).unwrap_or(BRIDGE_READ_MAX_LINES);
            let end = start.saturating_add(count);
            let cache_start = buf.vlf_cache_start_line;
            let cache_end = cache_start.saturating_add(buf.line_cache.len());
            if start < cache_start || end > cache_end {
                return Err(AgentError::invalid_params(
                    "requested range is not loaded in the very-large-file viewport",
                ));
            }
            let lines: Vec<String> = buf
                .line_cache
                .iter()
                .skip(start - cache_start)
                .take(count)
                .map(|slot| match slot {
                    crate::backend::LineSlot::Known(cached) => cached.text.clone(),
                    crate::backend::LineSlot::Invalid => String::new(),
                })
                .collect();
            let content = lines.join("\n");
            let bytes = content.len();
            return Ok((content, bytes));
        }
        let max_lines = request.limit.map(|limit| limit as usize).unwrap_or(BRIDGE_READ_MAX_LINES);
        let end = start.saturating_add(max_lines).min(line_count);
        let mut content = String::new();
        for index in start..end {
            if index > start {
                content.push('\n');
            }
            let Some(LineSlot::Known(line)) = buf.line_slot(index) else {
                return Err(AgentError::invalid_params(format!(
                    "requested range is not loaded in the editor buffer: {start}..{end}"
                )));
            };
            content.push_str(&line.text);
            if request.limit.is_none() && content.len() > BRIDGE_READ_MAX_BYTES {
                truncate_to_char_boundary(&mut content, BRIDGE_READ_MAX_BYTES);
                break;
            }
        }
        let bytes = content.len();
        Ok((content, bytes))
    }
}

pub(super) fn validate_read_window(
    line: Option<u32>,
    limit: Option<u32>,
    line_count: Option<usize>,
) -> Result<usize, AgentError> {
    if matches!(line, Some(0)) {
        return Err(AgentError::invalid_params("line must be 1-based"));
    }
    if let Some(limit) = limit {
        let count = limit as usize;
        if count > BRIDGE_READ_MAX_LINES {
            return Err(AgentError::invalid_params(format!(
                "line limit {count} exceeds the {BRIDGE_READ_MAX_LINES} cap"
            )));
        }
    }
    let start = line.map(|line| (line - 1) as usize).unwrap_or(0);
    if let Some(line_count) = line_count {
        // Starting past EOF is a normal empty read, not an error: clamp to the
        // end so callers get an empty result with the file length intact.
        return Ok(start.min(line_count));
    }
    Ok(start)
}

/// Applies ACP read-window semantics and unbounded-read caps to `content`.
#[cfg(test)]
pub(super) fn read_text_window(
    content: &str,
    line: Option<u32>,
    limit: Option<u32>,
) -> Result<String, AgentError> {
    let total_lines = content.split('\n').count() - usize::from(content.ends_with('\n'));
    let total_lines = total_lines.max(1);
    let start = validate_read_window(line, limit, Some(total_lines))?;
    let max_lines = limit.map(|limit| limit as usize).unwrap_or(BRIDGE_READ_MAX_LINES);
    let mut text = String::new();
    let mut appended = 0usize;
    for (index, segment) in content.split('\n').enumerate() {
        if index >= total_lines || appended >= max_lines {
            break;
        }
        if index < start {
            continue;
        }
        if appended > 0 {
            text.push('\n');
        }
        text.push_str(segment);
        appended += 1;
        if limit.is_none() && text.len() > BRIDGE_READ_MAX_BYTES {
            truncate_to_char_boundary(&mut text, BRIDGE_READ_MAX_BYTES);
            break;
        }
    }
    Ok(text)
}

/// Streams a line window from disk without materializing the whole file.
pub(super) fn read_disk_text_window(
    path: &std::path::Path,
    line: Option<u32>,
    limit: Option<u32>,
) -> Result<String, AgentError> {
    let start = validate_read_window(line, limit, None)?;
    let file = std::fs::File::open(path)
        .map_err(|error| AgentError::Io(format!("cannot read {}: {error}", path.display())))?;
    let mut reader = std::io::BufReader::new(file);
    let max_lines = limit.map(|limit| limit as usize).unwrap_or(BRIDGE_READ_MAX_LINES);
    let mut text = String::new();
    let mut buffer = Vec::new();
    let mut index = 0usize;
    let mut appended = 0usize;
    loop {
        buffer.clear();
        let read = reader
            .read_until(b'\n', &mut buffer)
            .map_err(|error| AgentError::Io(format!("cannot read {}: {error}", path.display())))?;
        if read == 0 {
            break;
        }
        let current = index;
        index += 1;
        if buffer.last() == Some(&b'\n') {
            buffer.pop();
        }
        let segment = std::str::from_utf8(&buffer)
            .map_err(|error| AgentError::Io(format!("cannot read {}: {error}", path.display())))?;
        if current < start {
            continue;
        }
        if max_lines == 0 {
            break;
        }
        if appended > 0 {
            text.push('\n');
        }
        text.push_str(segment);
        appended += 1;
        if limit.is_none() && text.len() > BRIDGE_READ_MAX_BYTES {
            truncate_to_char_boundary(&mut text, BRIDGE_READ_MAX_BYTES);
            break;
        }
        if appended >= max_lines {
            break;
        }
    }
    Ok(text)
}

pub(super) fn truncate_to_char_boundary(text: &mut String, max_bytes: usize) {
    if text.len() <= max_bytes {
        return;
    }
    let mut cut = max_bytes;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_caps_truncate_unbounded_reads() {
        let content = "x\n".repeat(200_000);
        let capped = read_text_window(&content, None, None).expect("unbounded read caps");
        assert!(capped.len() <= BRIDGE_READ_MAX_BYTES);
        let bounded = read_text_window(&content, None, Some(3)).expect("bounded read caps");
        assert_eq!(bounded, "x\nx\nx");
    }

    #[test]
    fn beyond_eof_reads_clamp_to_empty() {
        let content = "one\ntwo\nthree\n";
        for line in [4, 5, 150] {
            assert_eq!(read_text_window(content, Some(line), Some(2)).expect("clamped read"), "");
        }
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("lines.txt");
        std::fs::write(&path, "one\ntwo\nthree\n").unwrap();
        assert_eq!(read_disk_text_window(&path, Some(150), Some(2)).unwrap(), "");
    }

    #[test]
    fn disk_window_matches_in_memory_window() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("lines.txt");
        std::fs::write(&path, "one\ntwo\nthree\n").unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        for (line, limit) in [(None, None), (Some(2), Some(1)), (Some(2), None), (Some(1), Some(2))]
        {
            assert_eq!(
                read_disk_text_window(&path, line, limit).unwrap(),
                read_text_window(&content, line, limit).unwrap(),
                "line={line:?} limit={limit:?}"
            );
        }
        let empty = temp.path().join("empty.txt");
        std::fs::write(&empty, "").unwrap();
        assert_eq!(read_disk_text_window(&empty, None, None).unwrap(), "");
        assert_eq!(read_disk_text_window(&empty, Some(1), None).unwrap(), "");
        assert_eq!(read_disk_text_window(&empty, Some(3), None).unwrap(), "");
        assert_eq!(
            read_disk_text_window(&empty, Some(2), None).unwrap(),
            read_text_window("", Some(2), None).unwrap()
        );
    }
}
