//! Compatibility facade over the pure `ee-diff` crate.
//!
//! Repository/status/blame/gutter logic lives in `crates/ee-diff`; `ee-cli`
//! keeps this module path so source-control call sites and tests stay stable.

pub(crate) use ee_diff::*;
