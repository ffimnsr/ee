//! Bounded background worker pool for bridge reads, listings, searches, and
//! git reads. UI dispatch performs scope/approval checks and snapshots open
//! buffers/branch inputs; workers own disk I/O and share the ephemeral cache.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::Condvar;
use std::sync::{Arc, Mutex};
#[cfg(test)]
use std::time::Duration;
use std::time::Instant;

use ee_agent_host::{AgentError, ClientRequestResponse, ClientRequestResult};
use ee_agent_protocol::ReadTextFileResponse;
use tokio::sync::oneshot;

use crate::app::App;
use crate::app::agent_bridge::ActionLogEntry;
use crate::app::agent_bridge::app_proxy_ops::GitOpenBufferState;
use crate::app::agent_bridge::app_search::{
    PROXY_SEARCH_REGEX_TIMEOUT, PathMatcher, buffer_visible_size, build_path_matcher,
    compile_search_regex,
};
use crate::app::agent_bridge::read::validate_read_window;
use crate::app::agent_bridge::read_cache::SharedEphemeralFileCache;
use crate::app::agents_mcp::{ProxyRoute, ProxyToolCall};

mod jobs;

use jobs::execute_job;

struct SearchOpenBuffer {
    path: PathBuf,
    canonical: PathBuf,
    lines: Option<Vec<String>>,
}

struct TextSearchSnapshot {
    roots: Vec<PathBuf>,
    open_buffers: Vec<SearchOpenBuffer>,
}

struct DirectoryOpenBuffer {
    path: PathBuf,
    size: u64,
}

enum WorkerJobKind {
    ReadWindow {
        path: PathBuf,
        line: Option<u32>,
        limit: Option<u32>,
    },
    ListDirectory {
        canonical: PathBuf,
        include_hidden_ignored: bool,
        open_buffers: Vec<DirectoryOpenBuffer>,
    },
    SearchFiles {
        include_hidden_ignored: bool,
        roots: Vec<PathBuf>,
        matcher: PathMatcher,
        open_buffers: Vec<PathBuf>,
    },
    SearchText {
        query: String,
        snapshot: TextSearchSnapshot,
    },
    SearchTextRegex {
        regex: regex::Regex,
        file_glob: Option<PathMatcher>,
        snapshot: TextSearchSnapshot,
        deadline: Instant,
    },
    SearchTextInFiles {
        query: String,
        matcher: PathMatcher,
        snapshot: TextSearchSnapshot,
    },
    GitStatus {
        root: PathBuf,
    },
    GitLog {
        root: PathBuf,
        limit: Option<u32>,
    },
    GitDiff {
        root: PathBuf,
    },
    GitDiffStaged {
        root: PathBuf,
    },
    GitDiffFile {
        root: PathBuf,
        path: PathBuf,
    },
    ChangedFiles {
        root: PathBuf,
        open_buffers: Vec<GitOpenBufferState>,
    },
}

enum WorkerPayload {
    Text(String),
    Json(serde_json::Value),
}

enum WorkerReplyTarget {
    BridgeRead { path: PathBuf, session_id: String, reply: oneshot::Sender<ClientRequestResult> },
    Proxy { reply: oneshot::Sender<ClientRequestResult> },
}

struct WorkerJob {
    kind: WorkerJobKind,
    reply: WorkerReplyTarget,
    #[cfg(test)]
    test_gate: Option<Arc<WorkerTestGate>>,
}

struct WorkerResult {
    path: PathBuf,
    session_id: String,
    reply: oneshot::Sender<ClientRequestResult>,
    outcome: Result<WorkerPayload, AgentError>,
}

/// Test-only gate that parks a worker mid-job so tests can prove UI ticks stay
/// non-blocking. The wait is bounded so a synchronous regression cannot hang.
#[cfg(test)]
pub(crate) struct WorkerTestGate {
    state: Mutex<WorkerTestGateState>,
    ready: Condvar,
}

#[cfg(test)]
struct WorkerTestGateState {
    entered: bool,
    released: bool,
}

#[cfg(test)]
impl WorkerTestGate {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(WorkerTestGateState { entered: false, released: false }),
            ready: Condvar::new(),
        })
    }

    pub(crate) fn entered(&self) -> bool {
        lock(&self.state).entered
    }

    pub(crate) fn release(&self) {
        let mut state = lock(&self.state);
        state.released = true;
        self.ready.notify_all();
    }

    fn wait(&self) {
        let mut state = lock(&self.state);
        state.entered = true;
        self.ready.notify_all();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !state.released {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (guard, _) = self
                .ready
                .wait_timeout(state, deadline.saturating_duration_since(now))
                .unwrap_or_else(|error| error.into_inner());
            state = guard;
        }
    }
}

pub(crate) struct ReadWorkerPool {
    jobs: std::sync::mpsc::Sender<WorkerJob>,
    results: Mutex<std::sync::mpsc::Receiver<WorkerResult>>,
}

impl ReadWorkerPool {
    fn new(cache: Arc<SharedEphemeralFileCache>) -> Self {
        let (jobs, job_rx) = std::sync::mpsc::channel::<WorkerJob>();
        let (result_tx, result_rx) = std::sync::mpsc::channel::<WorkerResult>();
        let job_rx = Arc::new(Mutex::new(job_rx));
        let workers =
            std::thread::available_parallelism().map(|count| count.get().clamp(2, 4)).unwrap_or(2);
        for index in 0..workers {
            let job_rx = Arc::clone(&job_rx);
            let result_tx = result_tx.clone();
            let cache = Arc::clone(&cache);
            std::thread::Builder::new()
                .name(format!("ee-bridge-worker-{index}"))
                .spawn(move || worker_loop(job_rx, result_tx, cache))
                .expect("spawn bridge read worker");
        }
        Self { jobs, results: Mutex::new(result_rx) }
    }

    fn send(&self, job: WorkerJob) -> Result<(), Box<WorkerJob>> {
        self.jobs.send(job).map_err(|error| Box::new(error.0))
    }

    fn drain_results(&self, limit: usize) -> Vec<WorkerResult> {
        let receiver = lock(&self.results);
        let mut results = Vec::new();
        while results.len() < limit {
            match receiver.try_recv() {
                Ok(result) => results.push(result),
                Err(std::sync::mpsc::TryRecvError::Empty)
                | Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
            }
        }
        results
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn worker_loop(
    jobs: Arc<Mutex<std::sync::mpsc::Receiver<WorkerJob>>>,
    results: std::sync::mpsc::Sender<WorkerResult>,
    cache: Arc<SharedEphemeralFileCache>,
) {
    loop {
        let job = {
            let receiver = lock(&jobs);
            match receiver.recv() {
                Ok(job) => job,
                Err(_) => break,
            }
        };
        #[cfg(test)]
        if let Some(gate) = &job.test_gate {
            gate.wait();
        }
        let outcome = execute_job(&job.kind, &cache);
        match job.reply {
            WorkerReplyTarget::Proxy { reply } => {
                let result = match outcome {
                    Ok(WorkerPayload::Json(value)) => Ok(ClientRequestResponse::ProxyValue(value)),
                    Ok(WorkerPayload::Text(text)) => {
                        Ok(ClientRequestResponse::ProxyValue(serde_json::Value::String(text)))
                    }
                    Err(error) => Err(error),
                };
                let _ = reply.send(result);
            }
            WorkerReplyTarget::BridgeRead { path, session_id, reply } => {
                if results.send(WorkerResult { path, session_id, reply, outcome }).is_err() {
                    break;
                }
            }
        }
    }
}

pub(crate) enum ProxyDispatch {
    Handled,
    Unhandled { call: Box<ProxyToolCall>, reply: oneshot::Sender<ClientRequestResult> },
}

impl App {
    pub(crate) fn enqueue_bridge_read_window(
        &mut self,
        path: PathBuf,
        line: Option<u32>,
        limit: Option<u32>,
        session_id: String,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        let target = WorkerReplyTarget::BridgeRead { path: path.clone(), session_id, reply };
        self.enqueue_worker_job(WorkerJobKind::ReadWindow { path, line, limit }, target);
    }

    pub(crate) fn pump_bridge_worker_results(&mut self) {
        let results = {
            let Some(worker) = self.agents.bridge_read_worker.as_ref() else {
                return;
            };
            worker.drain_results(64)
        };
        for result in results {
            self.finish_worker_result(result);
        }
    }

    pub(crate) fn dispatch_bridge_worker_proxy(
        &mut self,
        call: ProxyToolCall,
        route: ProxyRoute,
        reply: oneshot::Sender<ClientRequestResult>,
    ) -> ProxyDispatch {
        match call {
            ProxyToolCall::ListDirectory { path } => {
                self.dispatch_list_directory(&path, false, reply);
                ProxyDispatch::Handled
            }
            ProxyToolCall::ListDirectoryAll { path } => {
                self.dispatch_list_directory(&path, true, reply);
                ProxyDispatch::Handled
            }
            ProxyToolCall::SearchFiles { pattern } => {
                self.dispatch_search_files(&pattern, false, reply);
                ProxyDispatch::Handled
            }
            ProxyToolCall::SearchFilesAll { pattern } => {
                self.dispatch_search_files(&pattern, true, reply);
                ProxyDispatch::Handled
            }
            ProxyToolCall::SearchText { query } => {
                self.dispatch_search_text(&query, reply);
                ProxyDispatch::Handled
            }
            ProxyToolCall::SearchTextRegex { pattern, file_glob } => {
                self.dispatch_search_text_regex(&pattern, file_glob, reply);
                ProxyDispatch::Handled
            }
            ProxyToolCall::SearchTextInFiles { query, file_glob } => {
                self.dispatch_search_text_in_files(&query, &file_glob, reply);
                ProxyDispatch::Handled
            }
            ProxyToolCall::ReadBuffer { path } => {
                self.dispatch_proxy_read_buffer(Path::new(&path), None, None, reply);
                ProxyDispatch::Handled
            }
            ProxyToolCall::ReadBufferLines { path, line, limit } => {
                self.dispatch_proxy_read_buffer(Path::new(&path), Some(line), Some(limit), reply);
                ProxyDispatch::Handled
            }
            ProxyToolCall::GitStatus => {
                self.dispatch_git_job(|root| WorkerJobKind::GitStatus { root }, reply);
                ProxyDispatch::Handled
            }
            ProxyToolCall::GitLog { limit } => {
                self.dispatch_git_job(|root| WorkerJobKind::GitLog { root, limit }, reply);
                ProxyDispatch::Handled
            }
            ProxyToolCall::GitDiff => {
                self.dispatch_git_job(|root| WorkerJobKind::GitDiff { root }, reply);
                ProxyDispatch::Handled
            }
            ProxyToolCall::GitDiffStaged => {
                self.dispatch_git_job(|root| WorkerJobKind::GitDiffStaged { root }, reply);
                ProxyDispatch::Handled
            }
            ProxyToolCall::GitDiffFile { path } => {
                let path = PathBuf::from(path);
                if !path.is_absolute() {
                    let _ = reply.send(Err(AgentError::invalid_params("path must be absolute")));
                    return ProxyDispatch::Handled;
                }
                if !self.path_in_effective_read_scope(&path) {
                    let _ = reply.send(Err(AgentError::invalid_params(format!(
                        "path outside allowed workspace: {}",
                        path.display()
                    ))));
                    return ProxyDispatch::Handled;
                }
                self.dispatch_git_job(|root| WorkerJobKind::GitDiffFile { root, path }, reply);
                ProxyDispatch::Handled
            }
            ProxyToolCall::ChangedFiles => {
                match self.proxy_git_root() {
                    Ok(root) => {
                        let open_buffers = self.git_open_buffer_states();
                        self.enqueue_worker_job(
                            WorkerJobKind::ChangedFiles { root, open_buffers },
                            WorkerReplyTarget::Proxy { reply },
                        );
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
                ProxyDispatch::Handled
            }
            ProxyToolCall::Read(request) => {
                let decision = self.mcp_read_decision(&request, route);
                if self.mcp_read_profile_enforced()
                    && decision.outcome != crate::policy::TrustOutcome::Allow
                {
                    let _ = reply.send(Err(AgentError::PermissionDenied {
                        reason: "MCP safe-read profile does not authorize this request".to_string(),
                    }));
                    return ProxyDispatch::Handled;
                }
                self.bridge_read_file(&request, reply);
                ProxyDispatch::Handled
            }
            other => ProxyDispatch::Unhandled { call: Box::new(other), reply },
        }
    }

    fn enqueue_worker_job(&mut self, kind: WorkerJobKind, reply: WorkerReplyTarget) {
        let cache = self.ephemeral_file_cache_mut();
        #[cfg(test)]
        let test_gate = self.agents.bridge_worker_test_gate.clone();
        let worker = self
            .agents
            .bridge_read_worker
            .get_or_insert_with(|| ReadWorkerPool::new(Arc::clone(&cache)));
        let job = WorkerJob {
            kind,
            reply,
            #[cfg(test)]
            test_gate,
        };
        if let Err(job) = worker.send(job) {
            let error = AgentError::HandlerError(String::from("bridge read worker unavailable"));
            match job.reply {
                WorkerReplyTarget::Proxy { reply } => {
                    let _ = reply.send(Err(error));
                }
                WorkerReplyTarget::BridgeRead { reply, .. } => {
                    let _ = reply.send(Err(error));
                }
            }
        }
    }

    fn finish_worker_result(&mut self, result: WorkerResult) {
        match result.outcome {
            Ok(WorkerPayload::Text(content)) => {
                self.agents.action_log.push(ActionLogEntry::Read {
                    path: result.path,
                    bytes: content.len(),
                    session_id: result.session_id,
                });
                let _ = result.reply.send(Ok(ClientRequestResponse::ReadTextFile(
                    ReadTextFileResponse::new(content),
                )));
            }
            Ok(_) => {
                let _ = result.reply.send(Err(AgentError::HandlerError(String::from(
                    "bridge read worker returned unexpected payload",
                ))));
            }
            Err(error) => {
                let _ = result.reply.send(Err(error));
            }
        }
    }

    fn dispatch_git_job(
        &mut self,
        kind: impl FnOnce(PathBuf) -> WorkerJobKind,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        match self.proxy_git_root() {
            Ok(root) => {
                self.enqueue_worker_job(kind(root), WorkerReplyTarget::Proxy { reply });
            }
            Err(error) => {
                let _ = reply.send(Err(error));
            }
        }
    }

    fn dispatch_proxy_read_buffer(
        &mut self,
        path: &Path,
        line: Option<u32>,
        limit: Option<u32>,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        match self.read_open_buffer_window(path, line, limit) {
            Ok(Some((text, _))) => {
                let _ = reply
                    .send(Ok(ClientRequestResponse::ProxyValue(serde_json::Value::String(text))));
                return;
            }
            Ok(None) => {}
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        }
        if !path.is_absolute() {
            let _ = reply.send(Err(AgentError::invalid_params("path must be absolute")));
            return;
        }
        if !self.path_in_read_scope(path) {
            let _ = reply.send(Err(AgentError::invalid_params(format!(
                "path outside allowed workspace: {}",
                path.display()
            ))));
            return;
        }
        if let Err(error) = validate_read_window(line, limit, None) {
            let _ = reply.send(Err(error));
            return;
        }
        self.enqueue_worker_job(
            WorkerJobKind::ReadWindow { path: path.to_path_buf(), line, limit },
            WorkerReplyTarget::Proxy { reply },
        );
    }

    fn dispatch_list_directory(
        &mut self,
        path: &str,
        include_hidden_ignored: bool,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        let path = Path::new(path);
        if !path.is_absolute() {
            let _ = reply.send(Err(AgentError::invalid_params("path must be absolute")));
            return;
        }
        let canonical = match std::fs::canonicalize(path) {
            Ok(canonical) => canonical,
            Err(error) => {
                let _ = reply
                    .send(Err(AgentError::Io(format!("cannot list {}: {error}", path.display()))));
                return;
            }
        };
        if !canonical.is_dir() {
            let _ = reply.send(Err(AgentError::invalid_params(format!(
                "path is not a directory: {}",
                canonical.display()
            ))));
            return;
        }
        if !self.path_in_read_scope(&canonical) {
            let _ = reply.send(Err(AgentError::invalid_params(format!(
                "path outside allowed workspace: {}",
                canonical.display()
            ))));
            return;
        }
        let open_buffers = self.open_buffers_for_directory(&canonical);
        self.enqueue_worker_job(
            WorkerJobKind::ListDirectory { canonical, include_hidden_ignored, open_buffers },
            WorkerReplyTarget::Proxy { reply },
        );
    }

    fn dispatch_search_files(
        &mut self,
        pattern: &str,
        include_hidden_ignored: bool,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        if pattern.is_empty() {
            let _ = reply.send(Err(AgentError::invalid_params("pattern must not be empty")));
            return;
        }
        let matcher = match build_path_matcher(pattern) {
            Ok(matcher) => matcher,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        let snapshot = self.bridge_path_snapshot();
        let roots = snapshot.canonical_roots.clone();
        let open_buffers = self
            .backend
            .all_bufs()
            .iter()
            .filter_map(|buf| {
                let path = buf.path.as_ref()?;
                if !path.is_absolute() {
                    return None;
                }
                let entry = snapshot.open_buffers.iter().find(|entry| entry.buffer_id == buf.id);
                let canonical = entry
                    .and_then(|entry| entry.canonical_path.clone())
                    .unwrap_or_else(|| path.clone());
                roots.iter().any(|root| canonical.starts_with(root)).then(|| path.clone())
            })
            .collect();
        self.enqueue_worker_job(
            WorkerJobKind::SearchFiles { include_hidden_ignored, roots, matcher, open_buffers },
            WorkerReplyTarget::Proxy { reply },
        );
    }

    fn dispatch_search_text(&mut self, query: &str, reply: oneshot::Sender<ClientRequestResult>) {
        if query.is_empty() {
            let _ = reply.send(Err(AgentError::invalid_params("query must not be empty")));
            return;
        }
        let snapshot = match self.prepare_text_search_snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        self.enqueue_worker_job(
            WorkerJobKind::SearchText { query: query.to_string(), snapshot },
            WorkerReplyTarget::Proxy { reply },
        );
    }

    fn dispatch_search_text_regex(
        &mut self,
        pattern: &str,
        file_glob: Option<String>,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        let regex = match compile_search_regex(pattern) {
            Ok(regex) => regex,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        let matcher = match file_glob.as_deref().map(build_path_matcher).transpose() {
            Ok(matcher) => matcher,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        let snapshot = match self.prepare_text_search_snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        self.enqueue_worker_job(
            WorkerJobKind::SearchTextRegex {
                regex,
                file_glob: matcher,
                snapshot,
                deadline: Instant::now() + PROXY_SEARCH_REGEX_TIMEOUT,
            },
            WorkerReplyTarget::Proxy { reply },
        );
    }

    fn dispatch_search_text_in_files(
        &mut self,
        query: &str,
        file_glob: &str,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        if query.is_empty() {
            let _ = reply.send(Err(AgentError::invalid_params("query must not be empty")));
            return;
        }
        let matcher = match build_path_matcher(file_glob) {
            Ok(matcher) => matcher,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        let snapshot = match self.prepare_text_search_snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        self.enqueue_worker_job(
            WorkerJobKind::SearchTextInFiles { query: query.to_string(), matcher, snapshot },
            WorkerReplyTarget::Proxy { reply },
        );
    }

    fn prepare_text_search_snapshot(&mut self) -> Result<TextSearchSnapshot, AgentError> {
        self.prepare_open_buffers_for_search()?;
        let path_snapshot = self.bridge_path_snapshot();
        let mut open_buffers: Vec<(u8, SearchOpenBuffer)> = Vec::new();
        let mut index: HashMap<PathBuf, usize> = HashMap::new();
        for buf in self.backend.all_bufs() {
            let Some(path) = &buf.path else {
                continue;
            };
            if buf.is_vlf {
                continue;
            }
            let entry = path_snapshot.open_buffers.iter().find(|entry| entry.buffer_id == buf.id);
            let canonical = entry
                .and_then(|entry| entry.canonical_path.clone())
                .unwrap_or_else(|| path.clone());
            if !path_snapshot.canonical_roots.iter().any(|root| canonical.starts_with(root)) {
                continue;
            }
            if !buf.is_fully_cached() && !buf.pristine {
                return Err(AgentError::Io(format!(
                    "open editor buffer is not fully loaded: {}",
                    path.display()
                )));
            }
            let lines = buf.is_fully_cached().then(|| buf.lines.clone());
            let rank = u8::from(buf.is_fully_cached() && !buf.pristine) * 2
                + u8::from(buf.is_fully_cached());
            let candidate =
                SearchOpenBuffer { path: path.clone(), canonical: canonical.clone(), lines };
            if let Some(&existing) = index.get(&canonical) {
                if rank > open_buffers[existing].0 {
                    open_buffers[existing] = (rank, candidate);
                }
                continue;
            }
            index.insert(canonical, open_buffers.len());
            open_buffers.push((rank, candidate));
        }
        Ok(TextSearchSnapshot {
            roots: path_snapshot.canonical_roots.clone(),
            open_buffers: open_buffers.into_iter().map(|(_, entry)| entry).collect(),
        })
    }

    fn open_buffers_for_directory(&self, canonical: &Path) -> Vec<DirectoryOpenBuffer> {
        let path_snapshot = self.bridge_path_snapshot();
        self.backend
            .all_bufs()
            .iter()
            .filter_map(|buf| {
                let raw_path = buf.path.as_ref()?;
                let parent = raw_path.parent()?;
                let entry =
                    path_snapshot.open_buffers.iter().find(|entry| entry.buffer_id == buf.id);
                let canonical_parent =
                    entry.and_then(|entry| entry.canonical_path.as_deref()).and_then(Path::parent);
                if parent != canonical && canonical_parent != Some(canonical) {
                    return None;
                }
                Some(DirectoryOpenBuffer { path: raw_path.clone(), size: buffer_visible_size(buf) })
            })
            .collect()
    }
}
