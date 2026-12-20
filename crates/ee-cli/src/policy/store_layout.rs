//! Unified per-workspace trust document: one owner-only TOML file per
//! canonical workspace under `<state>/trust/<hex>.toml`, holding three
//! clearly separated sections — `decision`, `rules`, and `mcp` grants —
//! behind one `schema_version` line. The three store types
//! (`policy::TrustStore`, `workspace_trust::WorkspaceTrustStore`,
//! `mcp_trust::McpTrustStore`) are typed views over the sections.
//!
//! On first access the layout migrates the three legacy documents
//! (`trust/<hex>.toml` rules, `workspace-trust/<hex>.toml` decision,
//! `mcp-trust/<hex>.toml` grants) into the unified file and deletes the
//! legacy paths. On Unix the trust directory is `0700`, the document and
//! temporary files `0600`; broader modes, symlinks, directories, and
//! non-regular files fail closed.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use fs2::FileExt as _;

use super::store_format;
use super::{TrustStoreError, WorkspaceIdentity};

/// Unified layout schema version.
pub(crate) const UNIFIED_SCHEMA_VERSION: u64 = 1;
const TRUST_STATE_SUBDIR: &str = "trust";
const LEGACY_DECISION_DIR: &str = "workspace-trust";
const LEGACY_MCP_DIR: &str = "mcp-trust";

/// One section of the unified document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Section {
    Decision,
    Rules,
    Mcp,
}

impl Section {
    fn key(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Rules => "rules",
            Self::Mcp => "mcp",
        }
    }
}

#[cfg(unix)]
pub(crate) fn read_verified_store(path: &Path) -> Result<Vec<u8>, TrustStoreError> {
    use std::os::unix::fs::OpenOptionsExt;

    let mut file =
        OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path).map_err(
            |error| {
                if error.raw_os_error() == Some(libc::ELOOP) {
                    TrustStoreError::PermissionFailure(path.to_path_buf())
                } else {
                    TrustStoreError::Io(error)
                }
            },
        )?;
    let metadata = file.metadata().map_err(TrustStoreError::Io)?;
    verify_store_metadata(path, &metadata)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(TrustStoreError::Io)?;
    Ok(bytes)
}

#[cfg(not(unix))]
pub(crate) fn read_verified_store(_path: &Path) -> Result<Vec<u8>, TrustStoreError> {
    Err(TrustStoreError::PlatformAclUnsupported)
}

/// Rejects symlink, directory, group/world-writable, non-regular store
/// paths and unsafe trust directories; non-Unix platforms fail closed
/// until owner-only ACL verification exists.
fn verify_store_metadata(path: &Path, meta: &fs::Metadata) -> Result<(), TrustStoreError> {
    if meta.file_type().is_symlink() {
        return Err(TrustStoreError::PermissionFailure(path.to_path_buf()));
    }
    if !meta.is_file() {
        return Err(TrustStoreError::PermissionFailure(path.to_path_buf()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o777 != 0o600 {
            return Err(TrustStoreError::PermissionFailure(path.to_path_buf()));
        }
    }
    #[cfg(not(unix))]
    {
        return Err(TrustStoreError::PlatformAclUnsupported);
    }
    let Some(parent) = path.parent() else {
        return Err(TrustStoreError::PermissionFailure(path.to_path_buf()));
    };
    let parent_meta = fs::symlink_metadata(parent).map_err(TrustStoreError::Io)?;
    if parent_meta.file_type().is_symlink() || !parent_meta.is_dir() {
        return Err(TrustStoreError::PermissionFailure(parent.to_path_buf()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if parent_meta.permissions().mode() & 0o777 != 0o700 {
            return Err(TrustStoreError::PermissionFailure(parent.to_path_buf()));
        }
    }
    Ok(())
}
/// Canonical workspace identity: `SHA-256("ee.workspace.v1\0" +
/// canonical_workspace_root_path_bytes)`; the root must resolve to a
/// directory.
pub(crate) fn canonical_workspace_identity(
    root: &Path,
) -> Result<WorkspaceIdentity, TrustStoreError> {
    let canonical = fs::canonicalize(root).map_err(TrustStoreError::Io)?;
    if !canonical.is_dir() {
        return Err(TrustStoreError::ValidationFailure("workspace root is not a directory".into()));
    }
    Ok(WorkspaceIdentity::from_canonical_root_bytes(canonical.as_os_str().as_encoded_bytes()))
}

/// `<base_state_dir>/trust/<workspace_hex_digest>.toml`; the raw workspace
/// path never appears in the filename.
pub(crate) fn unified_document_path(
    base_state_dir: &Path,
    workspace: &WorkspaceIdentity,
) -> PathBuf {
    base_state_dir.join(TRUST_STATE_SUBDIR).join(format!("{}.toml", workspace.hex()))
}

/// Advisory lock file guarding one unified trust document. The lock is held
/// only for read-modify-write and migration, never across process lifetime.
fn lock_path(path: &Path) -> PathBuf {
    let mut lock = path.as_os_str().to_owned();
    lock.push(".lock");
    PathBuf::from(lock)
}

/// A cheap change fingerprint for one unified document, used to notice edits
/// made by a concurrent CLI while the editor holds cache state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TrustDocumentGeneration {
    modified: Option<SystemTime>,
    len: u64,
}

/// Current fingerprint for `path`; `None` when the document does not exist.
pub(crate) fn document_generation(
    path: &Path,
) -> Result<Option<TrustDocumentGeneration>, TrustStoreError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(TrustStoreError::PermissionFailure(path.to_path_buf()));
            }
            Ok(Some(TrustDocumentGeneration { modified: meta.modified().ok(), len: meta.len() }))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(TrustStoreError::Io(error)),
    }
}

/// Runs `operation` while holding the per-document advisory lock. The lock
/// waits a bounded time, then fails closed instead of hanging the editor.
fn with_document_lock<T>(
    path: &Path,
    operation: impl FnOnce() -> Result<T, TrustStoreError>,
) -> Result<T, TrustStoreError> {
    let dir = path.parent().ok_or_else(|| {
        TrustStoreError::WriteFailure(io::Error::new(
            io::ErrorKind::InvalidInput,
            "store path has no parent directory",
        ))
    })?;
    ensure_trust_dir(dir)?;
    let lock = open_lock_file(&lock_path(path))?;
    acquire_lock(&lock, path)?;
    let result = operation();
    let _ = fs2::FileExt::unlock(&lock);
    result
}

#[cfg(unix)]
fn open_lock_file(path: &Path) -> Result<fs::File, TrustStoreError> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|error| {
            if error.raw_os_error() == Some(libc::ELOOP) {
                TrustStoreError::PermissionFailure(path.to_path_buf())
            } else {
                TrustStoreError::Io(error)
            }
        })?;
    let meta = file.metadata().map_err(TrustStoreError::Io)?;
    verify_store_metadata(path, &meta)?;
    Ok(file)
}

#[cfg(not(unix))]
fn open_lock_file(_path: &Path) -> Result<fs::File, TrustStoreError> {
    Err(TrustStoreError::PlatformAclUnsupported)
}

fn acquire_lock(file: &fs::File, path: &Path) -> Result<(), TrustStoreError> {
    const LOCK_TIMEOUT: Duration = Duration::from_secs(5);
    const RETRY_INTERVAL: Duration = Duration::from_millis(10);
    let deadline = Instant::now() + LOCK_TIMEOUT;
    loop {
        match file.try_lock_exclusive() {
            Ok(()) => return Ok(()),
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock
                    || error.raw_os_error() == Some(libc::EWOULDBLOCK) =>
            {
                if Instant::now() >= deadline {
                    return Err(TrustStoreError::LockFailure(path.to_path_buf()));
                }
                std::thread::sleep(RETRY_INTERVAL);
            }
            Err(error) => return Err(TrustStoreError::Io(error)),
        }
    }
}
// ── Atomic persistence ───────────────────────────────────────────────────────

/// Creates the trust directory with mode `0700` on Unix (when newly
/// created) and rejects symlink or non-directory parents.
#[cfg(unix)]
fn ensure_trust_dir(dir: &Path) -> Result<(), TrustStoreError> {
    use std::os::unix::fs::PermissionsExt;
    match fs::symlink_metadata(dir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(dir).map_err(TrustStoreError::Io)?;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
                .map_err(TrustStoreError::Io)?;
            Ok(())
        }
        Err(error) => Err(TrustStoreError::Io(error)),
        Ok(meta) => {
            if meta.file_type().is_symlink()
                || !meta.is_dir()
                || meta.permissions().mode() & 0o777 != 0o700
            {
                return Err(TrustStoreError::PermissionFailure(dir.to_path_buf()));
            }
            Ok(())
        }
    }
}

#[cfg(not(unix))]
fn ensure_trust_dir(_dir: &Path) -> Result<(), TrustStoreError> {
    Err(TrustStoreError::PlatformAclUnsupported)
}

/// Unique sibling temporary file (pid plus OS-random bytes).
fn unique_temp_path(dir: &Path) -> Result<PathBuf, TrustStoreError> {
    use rand::TryRngCore as _;
    let mut bytes = [0u8; 8];
    rand::rngs::OsRng.try_fill_bytes(&mut bytes).map_err(|_| {
        TrustStoreError::WriteFailure(io::Error::other("entropy source unavailable"))
    })?;
    let random_hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(dir.join(format!(".trust.tmp-{}-{random_hex}", std::process::id())))
}

/// Opens the temporary file with mode `0600` on Unix.
#[cfg(unix)]
fn open_private_temp(path: &Path) -> Result<fs::File, TrustStoreError> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(TrustStoreError::WriteFailure)
}

#[cfg(not(unix))]
fn open_private_temp(_path: &Path) -> Result<fs::File, TrustStoreError> {
    Err(TrustStoreError::PlatformAclUnsupported)
}

/// Replaces `path` atomically: unique same-directory temp file with mode
/// `0600`, flush, rename, then best-effort parent flush.  Failed writes
/// remove the temp file and leave any previous store intact.
pub(crate) fn atomic_write(path: &Path, contents: &[u8]) -> Result<(), TrustStoreError> {
    let dir = path.parent().ok_or_else(|| {
        TrustStoreError::WriteFailure(io::Error::new(
            io::ErrorKind::InvalidInput,
            "store path has no parent directory",
        ))
    })?;
    ensure_trust_dir(dir)?;
    let temp = unique_temp_path(dir)?;

    let result = (|| -> Result<(), TrustStoreError> {
        let mut file = open_private_temp(&temp)?;
        file.write_all(contents).map_err(TrustStoreError::WriteFailure)?;
        file.sync_all().map_err(TrustStoreError::WriteFailure)?;
        drop(file);
        fs::rename(&temp, path).map_err(TrustStoreError::RenameFailure)?;
        sync_parent_dir(dir);
        Ok(())
    })();
    if result.is_err() {
        // Best-effort cleanup: never leave a partial replacement behind.
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Best-effort directory flush so the rename is durable where supported.
#[cfg(unix)]
fn sync_parent_dir(dir: &Path) {
    if let Ok(dir_file) = fs::File::open(dir) {
        let _ = dir_file.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_dir: &Path) {}

// ── Unified document access ─────────────────────────────────────────────────

fn parse_unified(
    path: &Path,
    workspace: &WorkspaceIdentity,
) -> Result<Option<toml::Value>, TrustStoreError> {
    let bytes = match read_verified_store(path) {
        Ok(bytes) => bytes,
        Err(TrustStoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| TrustStoreError::ParseFailure("trust document is not valid UTF-8".into()))?;
    let value: toml::Value = toml::from_str(text).map_err(|error| {
        TrustStoreError::ParseFailure(format!("invalid unified trust TOML: {error}"))
    })?;
    verify_identity(&value, workspace)?;
    Ok(Some(value))
}

fn verify_identity(
    value: &toml::Value,
    workspace: &WorkspaceIdentity,
) -> Result<(), TrustStoreError> {
    let identity = value
        .as_table()
        .and_then(|table| table.get("workspace"))
        .and_then(toml::Value::as_table)
        .and_then(|table| table.get("identity"))
        .and_then(toml::Value::as_str)
        .ok_or_else(|| TrustStoreError::ValidationFailure("missing [workspace] identity".into()))?;
    let parsed = WorkspaceIdentity::parse(identity).map_err(|error| {
        TrustStoreError::ValidationFailure(format!("invalid workspace identity: {error}"))
    })?;
    if parsed != *workspace {
        return Err(TrustStoreError::IdentityMismatch);
    }
    Ok(())
}

/// Loads one section. A unified document is read without taking the lock and
/// without creating the trust directory or a `.lock` file; only a document
/// that still needs one-time legacy migration takes the exclusive lock.
pub(crate) fn load_section(
    path: &Path,
    workspace: &WorkspaceIdentity,
    section: Section,
) -> Result<Option<toml::Value>, TrustStoreError> {
    match parse_unified(path, workspace) {
        Ok(Some(value)) if is_unified_document(&value) => {
            return Ok(value.as_table().and_then(|table| table.get(section.key())).cloned());
        }
        Ok(_) => {}
        Err(error) => return Err(error),
    }
    // A plain read of a workspace with no document and no legacy store must
    // stay lock-free and side-effect free.
    if !legacy_documents_present(path, workspace) {
        return Ok(None);
    }
    with_document_lock(path, || {
        migrate_if_needed(path, workspace)?;
        let Some(value) = parse_unified(path, workspace)? else {
            return Ok(None);
        };
        Ok(value.as_table().and_then(|table| table.get(section.key())).cloned())
    })
}

/// Whether a non-unified (legacy rules) document or any legacy decision/MCP
/// document exists for this workspace. Purely a `stat`: never creates a
/// directory or lock file.
fn legacy_documents_present(path: &Path, workspace: &WorkspaceIdentity) -> bool {
    if fs::symlink_metadata(path).is_ok() {
        return true;
    }
    let Some(base) = path.parent().and_then(Path::parent) else {
        return false;
    };
    [LEGACY_DECISION_DIR, LEGACY_MCP_DIR].iter().any(|dir| {
        fs::symlink_metadata(base.join(dir).join(format!("{}.toml", workspace.hex()))).is_ok()
    })
}

fn is_unified_document(value: &toml::Value) -> bool {
    value.as_table().is_some_and(|table| {
        table.get("schema_version").and_then(toml::Value::as_integer)
            == Some(UNIFIED_SCHEMA_VERSION as i64)
            && table.keys().all(|key| {
                matches!(
                    key.as_str(),
                    "schema_version" | "workspace" | "decision" | "rules" | "mcp"
                )
            })
    })
}

/// Atomically reads, mutates, and replaces one section under a single document
/// lock. This is the only TOCTOU-free mutation primitive; wrapper stores never
/// load and save in separate critical sections.
pub(crate) fn update_section<T>(
    path: &Path,
    workspace: &WorkspaceIdentity,
    section: Section,
    operation: impl FnOnce(Option<toml::Value>) -> Result<(toml::Value, T), TrustStoreError>,
) -> Result<T, TrustStoreError> {
    update_section_optional(path, workspace, section, |current| {
        let (replacement, output) = operation(current)?;
        Ok((Some(replacement), output))
    })
}

/// [`update_section`] variant whose operation may decline to write (for
/// example clearing a grant on a document that does not exist yet).
pub(crate) fn update_section_optional<T>(
    path: &Path,
    workspace: &WorkspaceIdentity,
    section: Section,
    operation: impl FnOnce(Option<toml::Value>) -> Result<(Option<toml::Value>, T), TrustStoreError>,
) -> Result<T, TrustStoreError> {
    update_document(path, workspace, |value| {
        let table = value.as_table_mut().ok_or_else(|| {
            TrustStoreError::ParseFailure("trust document must be a table".into())
        })?;
        let current = table.get(section.key()).cloned();
        let (replacement, output) = operation(current)?;
        if let Some(replacement) = replacement {
            table.insert(section.key().to_string(), replacement);
            Ok((true, output))
        } else {
            Ok((false, output))
        }
    })
}

/// [`update_section`] plus a predicate evaluated under the same document lock
/// as the write. Security-sensitive section writes use this so a concurrent
/// cross-section change (for example a workspace revoke) cannot slip between
/// the check and the mutation.
#[cfg(test)]
pub(crate) fn update_section_checked<T>(
    path: &Path,
    workspace: &WorkspaceIdentity,
    section: Section,
    check: impl FnOnce(&toml::Value) -> Result<(), TrustStoreError>,
    operation: impl FnOnce(Option<toml::Value>) -> Result<(toml::Value, T), TrustStoreError>,
) -> Result<T, TrustStoreError> {
    update_document_checked(path, workspace, check, |value| {
        let table = value.as_table_mut().ok_or_else(|| {
            TrustStoreError::ParseFailure("trust document must be a table".into())
        })?;
        let current = table.get(section.key()).cloned();
        let (replacement, output) = operation(current)?;
        table.insert(section.key().to_string(), replacement);
        Ok((true, output))
    })
}

/// Atomically reads, mutates, and replaces the whole unified document under
/// one document lock. Used by cross-section operations (revoke/reset) so the
/// decision, rules, and MCP grants always change in exactly one write.
pub(crate) fn update_document<T>(
    path: &Path,
    workspace: &WorkspaceIdentity,
    operation: impl FnOnce(&mut toml::Value) -> Result<(bool, T), TrustStoreError>,
) -> Result<T, TrustStoreError> {
    update_document_checked(path, workspace, |_| Ok(()), operation)
}

/// [`update_document`] plus a predicate evaluated against the parsed document
/// inside the same lock. Cross-section security checks (for example "the
/// workspace decision is still trusted") must use this so a concurrent revoke
/// cannot land between the check and the write.
pub(crate) fn update_document_checked<T>(
    path: &Path,
    workspace: &WorkspaceIdentity,
    check: impl FnOnce(&toml::Value) -> Result<(), TrustStoreError>,
    operation: impl FnOnce(&mut toml::Value) -> Result<(bool, T), TrustStoreError>,
) -> Result<T, TrustStoreError> {
    with_document_lock(path, || {
        migrate_if_needed(path, workspace)?;
        let mut value = match parse_unified(path, workspace) {
            Ok(Some(value)) => value,
            Ok(None) => empty_document(workspace),
            // Another workspace's document or an unsafe path is never overwritten.
            Err(
                error @ (TrustStoreError::IdentityMismatch | TrustStoreError::PermissionFailure(_)),
            ) => return Err(error),
            Err(TrustStoreError::Io(error)) => return Err(TrustStoreError::Io(error)),
            // Corrupt content is replaced by the operation's new section.
            Err(_) => empty_document(workspace),
        };
        check(&value)?;
        let (write, output) = operation(&mut value)?;
        if !write {
            return Ok(output);
        }
        atomic_write(
            path,
            toml::to_string(&value)
                .map_err(|error| {
                    TrustStoreError::WriteFailure(io::Error::other(format!(
                        "cannot serialize unified trust document: {error}"
                    )))
                })?
                .as_bytes(),
        )?;
        Ok(output)
    })
}

/// Atomically resets sections of the unified trust document. Unlike
/// [`update_document`], a corrupt or unmigratable document is treated as empty
/// instead of aborting: reset is the repair path, so it must be able to clear
/// a document that no longer parses. Identity and permission errors still
/// abort so another workspace's file is never overwritten.
pub(crate) fn reset_document<T>(
    path: &Path,
    workspace: &WorkspaceIdentity,
    operation: impl FnOnce(&mut toml::Value) -> Result<(bool, T), TrustStoreError>,
) -> Result<T, TrustStoreError> {
    with_document_lock(path, || {
        let mut value = match parse_unified(path, workspace) {
            Ok(Some(value)) if is_unified_document(&value) => value,
            Ok(_) => empty_document(workspace),
            Err(
                error @ (TrustStoreError::IdentityMismatch | TrustStoreError::PermissionFailure(_)),
            ) => return Err(error),
            Err(TrustStoreError::Io(error)) => return Err(TrustStoreError::Io(error)),
            // Corrupt or legacy content is discarded by a reset.
            Err(_) => empty_document(workspace),
        };
        let (write, output) = operation(&mut value)?;
        if !write {
            return Ok(output);
        }
        atomic_write(
            path,
            toml::to_string(&value)
                .map_err(|error| {
                    TrustStoreError::WriteFailure(io::Error::other(format!(
                        "cannot serialize unified trust document: {error}"
                    )))
                })?
                .as_bytes(),
        )?;
        Ok(output)
    })
}

/// Replaces one section, leaving the other sections untouched. The whole
/// read-modify-write runs under the same document lock and uses an atomic
/// rename, so concurrent editors and CLI commands cannot lose each other's
/// grants or observe a partial document.
#[cfg(test)]
pub(crate) fn save_section(
    path: &Path,
    workspace: &WorkspaceIdentity,
    section: Section,
    replacement: toml::Value,
) -> Result<(), TrustStoreError> {
    with_document_lock(path, || {
        let parsed =
            migrate_if_needed(path, workspace).and_then(|_| parse_unified(path, workspace));
        let mut value = match parsed {
            Ok(value) => value.unwrap_or_else(|| empty_document(workspace)),
            // Another workspace's document or an unsafe path is never overwritten.
            Err(
                error @ (TrustStoreError::IdentityMismatch | TrustStoreError::PermissionFailure(_)),
            ) => return Err(error),
            Err(TrustStoreError::Io(error)) => return Err(TrustStoreError::Io(error)),
            // Corrupt or unmigratable content is replaced by this section write,
            // matching the previous whole-file write semantics.
            Err(_) => empty_document(workspace),
        };
        let table = value.as_table_mut().ok_or_else(|| {
            TrustStoreError::ParseFailure("trust document must be a table".into())
        })?;
        table.insert(section.key().to_string(), replacement);
        atomic_write(
            path,
            toml::to_string(&value)
                .map_err(|error| {
                    TrustStoreError::WriteFailure(io::Error::other(format!(
                        "cannot serialize unified trust document: {error}"
                    )))
                })?
                .as_bytes(),
        )
    })
}

fn empty_document(workspace: &WorkspaceIdentity) -> toml::Value {
    toml::Value::Table(
        [
            ("schema_version".to_string(), toml::Value::Integer(UNIFIED_SCHEMA_VERSION as i64)),
            (
                "workspace".to_string(),
                toml::Value::Table(
                    [("identity".to_string(), toml::Value::String(workspace.as_string()))]
                        .into_iter()
                        .collect(),
                ),
            ),
        ]
        .into_iter()
        .collect(),
    )
}

/// One-time migration into the unified document. A no-op once the file
/// carries the unified schema; a legacy rules document at the same path is
/// upgraded in place and the legacy decision and MCP documents are folded
/// in and removed.
fn migrate_if_needed(path: &Path, workspace: &WorkspaceIdentity) -> Result<(), TrustStoreError> {
    if let Some(value) = parse_unified(path, workspace)?
        && is_unified_document(&value)
    {
        return Ok(());
    }
    let base = path
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| TrustStoreError::ParseFailure("trust path has no state base".into()))?;
    let mut document = empty_document(workspace);
    let table = document.as_table_mut().expect("empty document is a table");

    // Rules: the legacy document lives at the unified path itself.
    match read_verified_store(path) {
        Ok(bytes) => {
            let text = String::from_utf8(bytes).map_err(|_| {
                TrustStoreError::ParseFailure("trust store is not valid UTF-8".into())
            })?;
            let version = store_format::document_version(&text)?;
            let managed = if version == 1 {
                store_format::migrate_v1(&text, *workspace)?
            } else {
                store_format::parse_managed_document(&text, *workspace)?
            };
            table.insert("rules".into(), store_format::serialize_rules_section(&managed)?);
        }
        Err(TrustStoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    // Decision: the legacy document lives in `<base>/workspace-trust/`.
    let legacy_decision = base.join(LEGACY_DECISION_DIR).join(format!("{}.toml", workspace.hex()));
    if let Ok(bytes) = read_verified_store(&legacy_decision) {
        let section = crate::workspace_trust::legacy_decision_section(&bytes, *workspace)?;
        table.insert("decision".into(), section);
    }

    // MCP grants: the legacy document lives in `<base>/mcp-trust/`.
    let legacy_mcp = base.join(LEGACY_MCP_DIR).join(format!("{}.toml", workspace.hex()));
    if let Ok(bytes) = read_verified_store(&legacy_mcp) {
        let section = crate::mcp_trust::legacy_mcp_section(&bytes, *workspace)?;
        table.insert("mcp".into(), section);
    }

    if table.len() > 2 {
        atomic_write(
            path,
            toml::to_string(&document)
                .map_err(|error| {
                    TrustStoreError::WriteFailure(io::Error::other(format!(
                        "cannot serialize migrated trust document: {error}"
                    )))
                })?
                .as_bytes(),
        )?;
        remove_legacy(&legacy_decision, &legacy_mcp);
    }
    Ok(())
}

/// Best-effort removal of the migrated legacy files; a non-empty directory
/// stays (another workspace's document may still live there).
fn remove_legacy(decision: &Path, mcp: &Path) {
    let _ = fs::remove_file(decision);
    if let Some(dir) = decision.parent() {
        let _ = fs::remove_dir(dir);
    }
    let _ = fs::remove_file(mcp);
    if let Some(dir) = mcp.parent() {
        let _ = fs::remove_dir(dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp_trust::McpTrustStore;
    use crate::policy::TrustStore;
    use crate::workspace_trust::{WorkspaceTrustDecision, WorkspaceTrustStore};
    use std::fs;

    fn workspace_root(base: &Path, name: &str) -> PathBuf {
        let root = base.join(name);
        fs::create_dir_all(&root).expect("workspace dir");
        root
    }

    fn write_owner_only(path: &Path, contents: &str) {
        use std::os::unix::fs::PermissionsExt;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("legacy dir");
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::write(path, contents).expect("legacy file");
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn legacy_rules_doc(identity: &str) -> String {
        format!(
            "schema_version = 2\n\n[workspace]\nidentity = \"{identity}\"\n\n[policy]\nworkspace_enabled = false\nglobal_default = \"confirm\"\n"
        )
    }

    fn legacy_decision_doc(identity: &str) -> String {
        format!(
            "schema_version = 3\n\n[workspace]\nidentity = \"{identity}\"\n\n[trust]\ndecision = \"trusted\"\ndecided_at = \"2026-01-01T00:00:00Z\"\nterminal_execution = \"none\"\n"
        )
    }

    fn legacy_mcp_doc(identity: &str) -> String {
        format!(
            "schema_version = 3\n\n[workspace]\nidentity = \"{identity}\"\n\n[[servers]]\nid = \"mcp_server_x\"\nserver = \"ee\"\ntransport_identity = \"stdio:ee --mcp-proxy\"\ngranted_at = \"2026-01-01T00:00:00Z\"\ntools = [{{ tool = \"ee_read_text_file\", category = \"read\", tool_schema_version = 1 }}]\n"
        )
    }

    #[test]
    fn three_legacy_documents_migrate_into_one_unified_document() {
        let temp = tempfile::tempdir().unwrap();
        let root = workspace_root(temp.path(), "repo");
        let base = temp.path().join("state");
        let rules = TrustStore::at(&base, &root).expect("rules store");
        let identity = rules.workspace().as_string();

        write_owner_only(rules.path(), &legacy_rules_doc(&identity));
        let legacy_decision =
            base.join("workspace-trust").join(format!("{}.toml", rules.workspace().hex()));
        write_owner_only(&legacy_decision, &legacy_decision_doc(&identity));
        let legacy_mcp = base.join("mcp-trust").join(format!("{}.toml", rules.workspace().hex()));
        write_owner_only(&legacy_mcp, &legacy_mcp_doc(&identity));

        // Any store access triggers the one-time migration.
        assert!(rules.load().expect("rules load").rules.is_empty());
        assert!(!legacy_decision.exists(), "legacy decision file removed");
        assert!(!legacy_mcp.exists(), "legacy mcp file removed");
        assert!(!base.join("workspace-trust").exists(), "empty legacy directory removed");
        assert!(!base.join("mcp-trust").exists(), "empty legacy directory removed");
        assert!(rules.path().exists(), "unified document written");

        // Each section view reads the migrated document.
        let decision = WorkspaceTrustStore::at(&base, &root).expect("decision store");
        assert_eq!(decision.decision().expect("decision"), Some(WorkspaceTrustDecision::Trusted));
        let mcp = McpTrustStore::at(&base, &root).expect("mcp store");
        let trust = mcp.load().expect("mcp load");
        assert_eq!(trust.grants().len(), 1);
        assert_eq!(trust.grants()[0].server, "ee");
    }

    #[test]
    fn migrated_unified_document_keeps_owner_only_modes() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let root = workspace_root(temp.path(), "repo");
        let base = temp.path().join("state");
        let rules = TrustStore::at(&base, &root).expect("rules store");
        write_owner_only(rules.path(), &legacy_rules_doc(&rules.workspace().as_string()));

        assert!(rules.load().expect("rules load").rules.is_empty());
        let file_mode = fs::metadata(rules.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
        let dir_mode =
            fs::metadata(rules.path().parent().unwrap()).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
    }

    #[test]
    fn legacy_identity_mismatch_is_rejected_before_migration() {
        let temp = tempfile::tempdir().unwrap();
        let root = workspace_root(temp.path(), "repo");
        let other = workspace_root(temp.path(), "other");
        let base = temp.path().join("state");
        let decision = WorkspaceTrustStore::at(&base, &root).expect("decision store");
        let foreign_identity =
            WorkspaceTrustStore::at(&base, &other).expect("foreign store").workspace().as_string();
        let legacy_decision =
            base.join("workspace-trust").join(format!("{}.toml", decision.workspace().hex()));
        write_owner_only(&legacy_decision, &legacy_decision_doc(&foreign_identity));

        assert!(matches!(decision.decision(), Err(TrustStoreError::IdentityMismatch)));
        assert!(legacy_decision.exists(), "failed migration keeps the legacy file");
    }

    #[test]
    fn section_saves_isolate_each_concern() {
        let temp = tempfile::tempdir().unwrap();
        let root = workspace_root(temp.path(), "repo");
        let base = temp.path().join("state");
        let decision = WorkspaceTrustStore::at(&base, &root).expect("decision store");
        let rules = TrustStore::at(&base, &root).expect("rules store");
        let mcp = McpTrustStore::at(&base, &root).expect("mcp store");

        decision.set_decision(WorkspaceTrustDecision::Trusted).expect("decision write");
        assert_eq!(
            rules.load().expect("rules load").global_default,
            crate::policy::FallbackEffect::Confirm,
            "decision write leaves the rules section untouched"
        );
        assert!(mcp.load().expect("mcp load").is_empty(), "decision write leaves mcp untouched");

        // Round-trip through one store does not disturb the others.
        assert_eq!(decision.decision().expect("decision"), Some(WorkspaceTrustDecision::Trusted));
    }
}
