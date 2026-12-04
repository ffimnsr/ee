//! Canonical agent-mode vocabulary re-exported from `ee-agent-protocol`.
//!
//! The classification lives in the protocol facade so the host preflight and
//! the editor policy share one read-only contract.

pub(crate) use ee_agent_protocol::{BUILTIN_MODE_IDS, classify_mode as classify};
