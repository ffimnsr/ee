//! Cross-platform resolution of the `ee` user state and data directories.
//!
//! Shared by the editor core and the agent backend so logs, sessions, trust
//! stores, durable workspace memory, and runtime assets resolve to the same
//! location. Keeping this in one crate prevents platform fallbacks from
//! drifting between frontends.

use std::path::PathBuf;

/// Returns the platform user data base directory.
///
/// Resolution order:
/// 1. `XDG_DATA_HOME` when set and non-empty.
/// 2. [`dirs::data_dir`] — `~/.local/share` on Linux; `~/Library/Application Support` on macOS.
///
pub fn user_data_dir() -> Option<PathBuf> {
    user_data_dir_from(
        std::env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()).map(PathBuf::from),
        dirs::data_dir(),
    )
}

fn user_data_dir_from(
    xdg_data_home: Option<PathBuf>,
    platform_data_dir: Option<PathBuf>,
) -> Option<PathBuf> {
    xdg_data_home.or(platform_data_dir)
}

/// Returns the platform "ee" state directory: `<state base>/ee`.
///
/// Resolution order:
/// 1. `XDG_STATE_HOME` when set and non-empty (matches the `ee` CLI override).
/// 2. [`dirs::state_dir`] — `~/.local/state` on Linux; `None` on macOS/Windows.
/// 3. [`dirs::data_local_dir`] — `~/Library/Application Support` on macOS.
/// 4. [`dirs::data_dir`] — last-resort platform data dir.
///
/// On Linux the result follows the XDG convention; the fallbacks only matter
/// on platforms without a state dir (macOS, Windows), where they keep user
/// state out of the project workspace.
pub fn user_state_dir() -> Option<PathBuf> {
    user_state_dir_from(state_base_dir())
}

fn state_base_dir() -> Option<PathBuf> {
    state_base_dir_from(
        std::env::var_os("XDG_STATE_HOME").filter(|value| !value.is_empty()).map(PathBuf::from),
        dirs::state_dir(),
        dirs::data_local_dir(),
        dirs::data_dir(),
    )
}

fn state_base_dir_from(
    xdg_state_home: Option<PathBuf>,
    platform_state_dir: Option<PathBuf>,
    local_data_dir: Option<PathBuf>,
    data_dir: Option<PathBuf>,
) -> Option<PathBuf> {
    xdg_state_home.or(platform_state_dir).or(local_data_dir).or(data_dir)
}

fn user_state_dir_from(state_base: Option<PathBuf>) -> Option<PathBuf> {
    state_base.map(|dir| dir.join("ee"))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{state_base_dir_from, user_data_dir_from, user_state_dir_from};

    fn path(value: &str) -> Option<PathBuf> {
        Some(PathBuf::from(value))
    }

    #[test]
    fn xdg_data_home_takes_priority_over_platform_data_dir() {
        assert_eq!(
            user_data_dir_from(path("/xdg-data"), path("/application-support")),
            path("/xdg-data")
        );
    }

    #[test]
    fn platform_data_dir_is_used_when_xdg_data_home_is_missing() {
        assert_eq!(
            user_data_dir_from(None, path("/application-support")),
            path("/application-support")
        );
        assert_eq!(user_data_dir_from(None, None), None);
    }

    #[test]
    fn xdg_state_home_takes_priority_over_platform_candidates() {
        assert_eq!(
            state_base_dir_from(
                path("/xdg"),
                path("/platform-state"),
                path("/local-data"),
                path("/data"),
            ),
            path("/xdg")
        );
    }

    #[test]
    fn platform_state_dir_wins_over_data_dirs() {
        assert_eq!(
            state_base_dir_from(None, path("/platform-state"), path("/local-data"), path("/data")),
            path("/platform-state")
        );
    }

    #[test]
    fn local_data_dir_is_the_macos_style_fallback() {
        assert_eq!(
            state_base_dir_from(None, None, path("/application-support"), path("/data")),
            path("/application-support")
        );
    }

    #[test]
    fn data_dir_is_the_last_resort() {
        assert_eq!(state_base_dir_from(None, None, None, path("/data")), path("/data"));
    }

    #[test]
    fn no_candidate_returns_none() {
        assert_eq!(state_base_dir_from(None, None, None, None), None);
    }

    #[test]
    fn user_state_dir_appends_ee() {
        assert_eq!(user_state_dir_from(path("/state")), path("/state/ee"));
        assert_eq!(user_state_dir_from(None), None);
    }
}
