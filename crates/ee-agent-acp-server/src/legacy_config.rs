//! One-time diagnostics for deprecated out-of-band provider configuration.
//!
//! `agent-opencode.json` and `agent-openrouter.json` predate typed
//! `[agents.servers.<id>]` runtime settings. Both remain readable for
//! compatibility, but a deprecated file should produce exactly one warning per
//! changed file version instead of one per agent launch.

use std::path::Path;

/// Returns a deprecation warning for `path` the first time this file version
/// is seen, or `None` when the file is absent or already reported.
///
/// A small marker under `state_dir/ee/config-warnings` records the file's
/// modification time and length. A failed marker write is ignored: the warning
/// still reaches the caller, it may simply repeat on the next launch.
#[must_use]
pub fn deprecation_warning(
    path: &Path,
    state_dir: Option<&Path>,
    replacement: &str,
) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    let stamp = marker_stamp(&metadata);
    let Some(directory) = state_dir else {
        return Some(warning_text(path, replacement));
    };
    if marker_matches(directory, path, &stamp) {
        return None;
    }
    // A failed marker write only means the warning may repeat; never suppress
    // the deprecation notice because the state directory is read-only.
    let _ = write_marker(directory, path, &stamp);
    Some(warning_text(path, replacement))
}

fn warning_text(path: &Path, replacement: &str) -> String {
    format!(
        "{} is deprecated; move model, base_url, compaction_mode, timeouts, and retry settings \
         into [agents.servers.<id>] in ee.toml ({replacement}); run `ee do doctor` for details",
        path.display()
    )
}

fn marker_stamp(metadata: &std::fs::Metadata) -> String {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_secs());
    format!("{modified}:{}", metadata.len())
}

fn marker_path(state_dir: &Path, path: &Path) -> Option<std::path::PathBuf> {
    let name = path.file_name()?.to_string_lossy();
    let mut safe = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            safe.push(ch);
        } else {
            safe.push('_');
        }
    }
    Some(state_dir.join("ee").join("config-warnings").join(format!("{safe}.warned")))
}

fn marker_matches(state_dir: &Path, path: &Path, stamp: &str) -> bool {
    let Some(marker) = marker_path(state_dir, path) else {
        return false;
    };
    std::fs::read_to_string(marker).is_ok_and(|contents| contents.trim() == stamp)
}

fn write_marker(state_dir: &Path, path: &Path, stamp: &str) -> std::io::Result<()> {
    let Some(marker) = marker_path(state_dir, path) else {
        return Ok(());
    };
    if let Some(parent) = marker.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(marker, stamp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warns_once_per_file_version_and_again_after_an_edit() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("state");
        let path = temp.path().join("agent-opencode.json");
        std::fs::write(&path, "{}").unwrap();

        let first =
            deprecation_warning(&path, Some(&state), "replacement").expect("first read warns");
        assert!(first.contains("deprecated"), "{first}");
        assert!(deprecation_warning(&path, Some(&state), "replacement").is_none());

        std::fs::write(&path, "{ \"x\": 1 }").unwrap();
        let changed = deprecation_warning(&path, Some(&state), "replacement")
            .expect("a changed file warns again");
        assert!(changed.contains("agent-opencode.json"), "{changed}");
    }

    #[test]
    fn missing_file_never_warns() {
        let temp = tempfile::tempdir().unwrap();
        assert!(
            deprecation_warning(&temp.path().join("missing.json"), Some(temp.path()), "r")
                .is_none()
        );
    }
}
