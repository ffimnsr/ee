//! Cached canonical workspace roots and open-buffer paths.
//!
//! Path scope checks and workspace walks run on every bridge request and can
//! otherwise repeat `std::fs::canonicalize` for the same roots and buffers.
//! A snapshot is rebuilt only when the raw workspace scope inputs change:
//! working directory, active file, additional roots, or open buffer paths.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::app::App;
use crate::buffer::BufferId;

/// One open path-backed buffer and its cached canonical path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpenBufferPath {
    pub(crate) buffer_id: BufferId,
    pub(crate) raw_path: PathBuf,
    pub(crate) canonical_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SnapshotSignature {
    working_dir: PathBuf,
    active_file: Option<PathBuf>,
    additional_roots: Vec<PathBuf>,
    open_buffers: Vec<(BufferId, PathBuf)>,
}

/// Canonical path view derived from one workspace/buffer generation.
#[derive(Debug)]
pub(crate) struct BridgePathSnapshot {
    signature: SnapshotSignature,
    pub(crate) canonical_roots: Vec<PathBuf>,
    pub(crate) allowed_fs_roots: Vec<PathBuf>,
    pub(crate) active_root: Option<PathBuf>,
    pub(crate) workspace_root: PathBuf,
    pub(crate) open_buffers: Vec<OpenBufferPath>,
}

impl BridgePathSnapshot {
    /// Resolves an open buffer id by raw path, then by one canonicalized path
    /// lookup against the cached open-buffer canonical paths.
    pub(crate) fn open_buffer_id_for_path(&self, path: &Path) -> Option<BufferId> {
        if let Some(entry) = self.open_buffers.iter().find(|entry| entry.raw_path == path) {
            return Some(entry.buffer_id);
        }
        let canonical = std::fs::canonicalize(path).ok()?;
        self.open_buffers
            .iter()
            .find(|entry| entry.canonical_path.as_deref() == Some(canonical.as_path()))
            .map(|entry| entry.buffer_id)
    }
}

#[derive(Default)]
pub(crate) struct BridgePathSnapshotCache {
    inner: RefCell<Option<Arc<BridgePathSnapshot>>>,
}

impl std::fmt::Debug for BridgePathSnapshotCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BridgePathSnapshotCache").finish_non_exhaustive()
    }
}

impl App {
    pub(crate) fn bridge_path_snapshot(&self) -> Arc<BridgePathSnapshot> {
        let signature = self.bridge_path_snapshot_signature();
        let cached = self.agents.bridge_path_snapshot_cache.inner.borrow().as_ref().cloned();
        if let Some(existing) = cached
            && existing.signature == signature
        {
            return existing;
        }
        let snapshot = Arc::new(self.build_bridge_path_snapshot(signature));
        *self.agents.bridge_path_snapshot_cache.inner.borrow_mut() = Some(Arc::clone(&snapshot));
        snapshot
    }

    fn bridge_path_snapshot_signature(&self) -> SnapshotSignature {
        let mut open_buffers = self
            .backend
            .all_bufs()
            .iter()
            .filter_map(|buf| buf.path.as_ref().map(|path| (buf.id, path.clone())))
            .collect::<Vec<_>>();
        open_buffers.sort_by_key(|(id, _)| *id);
        SnapshotSignature {
            working_dir: self.working_dir.clone(),
            active_file: self.backend.active().path.clone(),
            additional_roots: self.agents.additional_workspace_roots.iter().cloned().collect(),
            open_buffers,
        }
    }

    fn build_bridge_path_snapshot(&self, signature: SnapshotSignature) -> BridgePathSnapshot {
        let mut roots = BTreeSet::new();
        for root in self.agents_workspace_roots() {
            if !root.is_absolute() {
                continue;
            }
            if let Ok(canonical) = std::fs::canonicalize(&root) {
                roots.insert(canonical);
            }
        }
        let canonical_roots = roots.into_iter().collect::<Vec<_>>();
        let workspace_root = self.current_workspace_root();
        let active_file = self
            .backend
            .active()
            .path
            .as_deref()
            .and_then(|path| std::fs::canonicalize(path).ok())
            .or_else(|| Some(workspace_root.clone()));
        let active_root = active_file
            .and_then(|path| canonical_roots.iter().find(|root| path.starts_with(root)).cloned());
        let allowed_fs_roots =
            active_root.as_ref().map_or_else(|| canonical_roots.clone(), |root| vec![root.clone()]);
        let open_buffers = self
            .backend
            .all_bufs()
            .iter()
            .filter_map(|buf| {
                let raw_path = buf.path.clone()?;
                let canonical_path = std::fs::canonicalize(&raw_path).ok();
                Some(OpenBufferPath { buffer_id: buf.id, raw_path, canonical_path })
            })
            .collect();
        BridgePathSnapshot {
            signature,
            canonical_roots,
            allowed_fs_roots,
            active_root,
            workspace_root,
            open_buffers,
        }
    }
}
