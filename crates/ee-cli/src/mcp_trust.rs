//! Host-local MCP server trust store and CLI.
//!
//! The store is a sibling of the workspace trust decision and rule store under
//! the platform state directory:
//! `<state>/mcp-trust/<workspace_hex_digest>.toml`.  It never lives inside the
//! repository, and every grant is pinned to the canonical workspace identity.
//!
//! Fail-closed rules mirror the existing trust stores:
//! - missing file is an empty grant set,
//! - unreadable, malformed, wrong-identity, symlinked, or non-owner-only files
//!   yield no effective grants,
//! - a grant is inert unless the workspace trust decision is `trusted`,
//! - unknown fields, duplicate grants, duplicate tools, non-manifest execute
//!   pins, network/unknown categories, and empty tool lists are rejected at
//!   load.

use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use crate::policy::{
    McpGrantOrigin, McpServerGrant, McpServerToolGrant, McpServerTrust, TrustCategory,
    TrustStoreError, WorkspaceIdentity,
};

/// Schema version of the MCP server trust document.
pub(crate) const MCP_TRUST_SCHEMA_VERSION: u64 = 3;

const MCP_TRUST_DIR: &str = "mcp-trust";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDocument {
    schema_version: u64,
    workspace: RawWorkspace,
    #[serde(default)]
    servers: Vec<RawGrant>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWorkspace {
    identity: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGrant {
    id: String,
    server: String,
    transport_identity: String,
    granted_at: String,
    /// Missing in v1/v2 documents; defaults to the builtin manifest origin.
    #[serde(default)]
    origin: McpGrantOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    manifest_digest: Option<String>,
    tools: Vec<RawTool>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTool {
    tool: String,
    category: TrustCategory,
    tool_schema_version: u64,
    #[serde(default)]
    unrestricted: bool,
    /// External pins only; missing in v1/v2 documents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    schema_digest: Option<String>,
}

/// Owner-only MCP server trust store for one canonical workspace.
#[derive(Debug)]
pub(crate) struct McpTrustStore {
    path: PathBuf,
    workspace: WorkspaceIdentity,
}

impl McpTrustStore {
    pub(crate) fn at(
        base_state_dir: &Path,
        workspace_root: &Path,
    ) -> Result<Self, TrustStoreError> {
        let workspace = canonical_workspace_identity(workspace_root)?;
        Ok(Self { path: trust_path_from(base_state_dir, &workspace), workspace })
    }

    pub(crate) fn default_for(workspace_root: &Path) -> Result<Self, TrustStoreError> {
        let state_dir = crate::logs::state_dir().ok_or(TrustStoreError::StateDirUnavailable)?;
        Self::at(&state_dir, workspace_root)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn workspace(&self) -> &WorkspaceIdentity {
        &self.workspace
    }

    /// Effective grants. A missing document is an empty grant set; every
    /// document-level problem is an error so callers fail closed.
    pub(crate) fn load(&self) -> Result<McpServerTrust, TrustStoreError> {
        let bytes = match read_verified_document(&self.path) {
            Ok(bytes) => bytes,
            Err(TrustStoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(McpServerTrust::empty());
            }
            Err(error) => return Err(error),
        };
        parse_document(&bytes, self.workspace)
    }

    /// Atomically replaces the document.
    pub(crate) fn save(&self, trust: &McpServerTrust) -> Result<(), TrustStoreError> {
        let text = serialize_document(self.workspace, trust)?;
        parse_document(text.as_bytes(), self.workspace)?;
        atomic_write(&self.path, text.as_bytes())
    }

    /// Adds one grant, replacing the previous grant for the same server and
    /// transport. The workspace identity is checked before anything is written.
    pub(crate) fn add_grant(&self, grant: McpServerGrant) -> Result<(), TrustStoreError> {
        if grant.workspace != self.workspace {
            return Err(TrustStoreError::IdentityMismatch);
        }
        let mut trust = self.load()?;
        let mut grants = trust.grants().to_vec();
        let mut grant = grant;
        if let Some(existing) = grants.iter().find(|existing| {
            existing.server == grant.server
                && existing.transport_identity == grant.transport_identity
        }) {
            grant.preserve_execute_pins(existing);
            grant.refresh_manifest_digest().map_err(TrustStoreError::ValidationFailure)?;
        }
        grants.retain(|existing| {
            !(existing.server == grant.server
                && existing.transport_identity == grant.transport_identity)
        });
        grants.push(grant);
        trust = McpServerTrust::new(grants);
        self.save(&trust)
    }

    /// Removes matching grants and returns the number removed.
    pub(crate) fn revoke(
        &self,
        server: &str,
        transport_identity: Option<&str>,
    ) -> Result<usize, TrustStoreError> {
        let trust = self.load()?;
        let before = trust.grants().len();
        let grants = trust
            .grants()
            .iter()
            .filter(|grant| {
                grant.server != server
                    || transport_identity
                        .is_some_and(|transport| grant.transport_identity != transport)
            })
            .cloned()
            .collect::<Vec<_>>();
        let removed = before.saturating_sub(grants.len());
        if removed > 0 {
            self.save(&McpServerTrust::new(grants))?;
        }
        Ok(removed)
    }

    /// Removes one grant by stable id and returns how many were removed.
    pub(crate) fn revoke_id(&self, id: &str) -> Result<usize, TrustStoreError> {
        let trust = self.load()?;
        let before = trust.grants().len();
        let grants =
            trust.grants().iter().filter(|grant| grant.id != id).cloned().collect::<Vec<_>>();
        let removed = before.saturating_sub(grants.len());
        if removed > 0 {
            self.save(&McpServerTrust::new(grants))?;
        }
        Ok(removed)
    }

    /// Removes terminal-execution pins for one server transport, preserving
    /// the rest of the grant. Returns how many pins were removed.
    pub(crate) fn revoke_execute(
        &self,
        server: &str,
        transport_identity: &str,
    ) -> Result<usize, TrustStoreError> {
        let trust = self.load()?;
        let mut grants = trust.grants().to_vec();
        let mut removed = 0usize;
        for grant in grants.iter_mut().filter(|grant| {
            grant.server == server && grant.transport_identity == transport_identity
        }) {
            let before = grant.tools.len();
            grant.tools.retain(|tool| tool.category != TrustCategory::Execute);
            let removed_now = before.saturating_sub(grant.tools.len());
            if removed_now > 0 {
                grant.refresh_manifest_digest().map_err(TrustStoreError::ValidationFailure)?;
            }
            removed = removed.saturating_add(removed_now);
        }
        if removed > 0 {
            grants.retain(|grant| !grant.tools.is_empty());
            self.save(&McpServerTrust::new(grants))?;
        }
        Ok(removed)
    }

    /// Removes every terminal-execution pin for `server` across transports,
    /// preserving the other pinned tools. Returns how many pins were removed.
    pub(crate) fn revoke_execute_server(&self, server: &str) -> Result<usize, TrustStoreError> {
        let trust = self.load()?;
        let mut grants = trust.grants().to_vec();
        let mut removed = 0usize;
        for grant in grants.iter_mut().filter(|grant| grant.server == server) {
            let before = grant.tools.len();
            grant.tools.retain(|tool| tool.category != TrustCategory::Execute);
            let removed_now = before.saturating_sub(grant.tools.len());
            if removed_now > 0 {
                grant.refresh_manifest_digest().map_err(TrustStoreError::ValidationFailure)?;
            }
            removed = removed.saturating_add(removed_now);
        }
        if removed > 0 {
            grants.retain(|grant| !grant.tools.is_empty());
            self.save(&McpServerTrust::new(grants))?;
        }
        Ok(removed)
    }

    /// Removes every grant document for this workspace. Used by explicit
    /// `/permissions reset confirm`.
    pub(crate) fn clear(&self) -> Result<(), TrustStoreError> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(TrustStoreError::Io(error)),
        }
    }
}

fn canonical_workspace_identity(root: &Path) -> Result<WorkspaceIdentity, TrustStoreError> {
    let canonical = fs::canonicalize(root).map_err(TrustStoreError::Io)?;
    if !canonical.is_dir() {
        return Err(TrustStoreError::ValidationFailure("workspace root is not a directory".into()));
    }
    Ok(WorkspaceIdentity::from_canonical_root_bytes(canonical.as_os_str().as_encoded_bytes()))
}

fn trust_path_from(base_state_dir: &Path, workspace: &WorkspaceIdentity) -> PathBuf {
    base_state_dir.join(MCP_TRUST_DIR).join(format!("{}.toml", workspace.hex()))
}

fn serialize_document(
    workspace: WorkspaceIdentity,
    trust: &McpServerTrust,
) -> Result<String, TrustStoreError> {
    let document = RawDocument {
        schema_version: MCP_TRUST_SCHEMA_VERSION,
        workspace: RawWorkspace { identity: workspace.as_string() },
        servers: trust
            .grants()
            .iter()
            .map(|grant| RawGrant {
                id: grant.id.clone(),
                server: grant.server.clone(),
                transport_identity: grant.transport_identity.clone(),
                granted_at: grant.granted_at.clone(),
                origin: grant.origin,
                manifest_digest: grant.manifest_digest.clone(),
                tools: grant
                    .tools
                    .iter()
                    .map(|tool| RawTool {
                        tool: tool.tool.clone(),
                        category: tool.category,
                        tool_schema_version: tool.tool_schema_version,
                        unrestricted: tool.unrestricted,
                        schema_digest: tool.schema_digest.clone(),
                    })
                    .collect(),
            })
            .collect(),
    };
    toml::to_string(&document).map_err(|error| {
        TrustStoreError::ValidationFailure(format!("cannot serialize mcp trust document: {error}"))
    })
}

fn parse_document(
    bytes: &[u8],
    expected: WorkspaceIdentity,
) -> Result<McpServerTrust, TrustStoreError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| TrustStoreError::ParseFailure("mcp trust file is not UTF-8".into()))?;
    let document = toml::from_str::<RawDocument>(text).map_err(|error| {
        TrustStoreError::ParseFailure(format!("invalid mcp trust TOML: {error}"))
    })?;
    if !(1..=MCP_TRUST_SCHEMA_VERSION).contains(&document.schema_version) {
        return Err(TrustStoreError::UnsupportedSchemaVersion(document.schema_version));
    }
    let workspace = WorkspaceIdentity::parse(&document.workspace.identity).map_err(|error| {
        TrustStoreError::ValidationFailure(format!("invalid workspace identity: {error}"))
    })?;
    if workspace != expected {
        return Err(TrustStoreError::IdentityMismatch);
    }

    let mut grants = Vec::with_capacity(document.servers.len());
    let mut seen = std::collections::BTreeSet::new();
    let mut seen_ids = std::collections::BTreeSet::new();
    for raw in document.servers {
        if !seen.insert((raw.server.clone(), raw.transport_identity.clone())) {
            return Err(TrustStoreError::ValidationFailure(
                "duplicate mcp server grant for one transport".into(),
            ));
        }
        if !seen_ids.insert(raw.id.clone()) {
            return Err(TrustStoreError::ValidationFailure("duplicate mcp server grant id".into()));
        }
        let tools = raw
            .tools
            .into_iter()
            .map(|tool| McpServerToolGrant {
                tool: tool.tool,
                category: tool.category,
                tool_schema_version: tool.tool_schema_version,
                unrestricted: tool.unrestricted,
                schema_digest: tool.schema_digest,
            })
            .collect::<Vec<_>>();
        grants.push(
            McpServerGrant::from_spec(crate::policy::McpGrantSpec {
                id: raw.id,
                workspace,
                server: raw.server,
                transport_identity: raw.transport_identity,
                granted_at: raw.granted_at,
                tools,
                origin: raw.origin,
                manifest_digest: raw.manifest_digest,
            })
            .map_err(TrustStoreError::ValidationFailure)?,
        );
    }
    Ok(McpServerTrust::new(grants))
}

// ── Owner-only document I/O ──────────────────────────────────────────────────

#[cfg(unix)]
fn read_verified_document(path: &Path) -> Result<Vec<u8>, TrustStoreError> {
    use std::io::Read as _;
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
    verify_document_metadata(path, &metadata)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(TrustStoreError::Io)?;
    Ok(bytes)
}

#[cfg(not(unix))]
fn read_verified_document(_path: &Path) -> Result<Vec<u8>, TrustStoreError> {
    Err(TrustStoreError::PlatformAclUnsupported)
}

#[cfg(unix)]
fn verify_document_metadata(path: &Path, meta: &fs::Metadata) -> Result<(), TrustStoreError> {
    use std::os::unix::fs::PermissionsExt;

    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(TrustStoreError::PermissionFailure(path.to_path_buf()));
    }
    if meta.permissions().mode() & 0o777 != 0o600 {
        return Err(TrustStoreError::PermissionFailure(path.to_path_buf()));
    }
    let Some(parent) = path.parent() else {
        return Err(TrustStoreError::PermissionFailure(path.to_path_buf()));
    };
    let parent_meta = fs::symlink_metadata(parent).map_err(TrustStoreError::Io)?;
    if parent_meta.file_type().is_symlink() || !parent_meta.is_dir() {
        return Err(TrustStoreError::PermissionFailure(parent.to_path_buf()));
    }
    if parent_meta.permissions().mode() & 0o777 != 0o700 {
        return Err(TrustStoreError::PermissionFailure(parent.to_path_buf()));
    }
    Ok(())
}

#[cfg(unix)]
fn ensure_document_dir(dir: &Path) -> Result<(), TrustStoreError> {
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
fn ensure_document_dir(_dir: &Path) -> Result<(), TrustStoreError> {
    Err(TrustStoreError::PlatformAclUnsupported)
}

#[cfg(unix)]
fn open_private_temp(path: &Path) -> Result<fs::File, TrustStoreError> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(TrustStoreError::WriteFailure)
}

#[cfg(not(unix))]
fn open_private_temp(_path: &Path) -> Result<fs::File, TrustStoreError> {
    Err(TrustStoreError::PlatformAclUnsupported)
}

fn atomic_write(path: &Path, contents: &[u8]) -> Result<(), TrustStoreError> {
    let dir = path.parent().ok_or_else(|| {
        TrustStoreError::WriteFailure(io::Error::new(
            io::ErrorKind::InvalidInput,
            "mcp trust path has no parent directory",
        ))
    })?;
    ensure_document_dir(dir)?;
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
        let _ = fs::remove_file(&temp);
    }
    result
}

fn unique_temp_path(dir: &Path) -> Result<PathBuf, TrustStoreError> {
    use rand::TryRngCore as _;
    let mut bytes = [0u8; 8];
    rand::rngs::OsRng.try_fill_bytes(&mut bytes).map_err(|_| {
        TrustStoreError::WriteFailure(io::Error::other("entropy source unavailable"))
    })?;
    let random_hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(dir.join(format!(".mcp-trust.tmp-{}-{random_hex}", std::process::id())))
}

#[cfg(unix)]
fn sync_parent_dir(dir: &Path) {
    if let Ok(dir_file) = fs::File::open(dir) {
        let _ = dir_file.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_dir: &Path) {}

mod cli;
mod discovery;
pub(crate) use cli::{
    GrantOptions, cmd_mcp_trust_grant, cmd_mcp_trust_revoke, cmd_mcp_trust_status,
    cmd_mcp_trust_tools,
};

#[cfg(test)]
mod tests;
