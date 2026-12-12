use std::{ffi::OsString, path::Path, sync::Mutex};

use ee_agent_memory::{MemoryConfig, WorkspaceMemory};
use tempfile::TempDir;

/// Serializes environment mutation for tests in this binary.
static ENV_LOCK: Mutex<()> = Mutex::new(());

/// Restores `XDG_STATE_HOME` on drop so this test cannot leak process state.
struct XdgStateHomeGuard {
    previous: Option<OsString>,
}

impl XdgStateHomeGuard {
    fn set(path: &Path) -> Self {
        let previous = std::env::var_os("XDG_STATE_HOME");
        // SAFETY: callers hold `ENV_LOCK`, so no other test thread reads or
        // writes the environment concurrently.
        unsafe { std::env::set_var("XDG_STATE_HOME", path) };
        Self { previous }
    }
}

impl Drop for XdgStateHomeGuard {
    fn drop(&mut self) {
        // SAFETY: callers hold `ENV_LOCK`; the guard restores the previous
        // value before the lock is released.
        unsafe {
            match &self.previous {
                Some(value) => std::env::set_var("XDG_STATE_HOME", value),
                None => std::env::remove_var("XDG_STATE_HOME"),
            }
        }
    }
}

#[test]
fn default_store_uses_shared_ee_state_directory() {
    let _lock = ENV_LOCK.lock().expect("environment lock poisoned");
    let temp = TempDir::new().unwrap();
    let state_home = temp.path().join("state-home");
    let _guard = XdgStateHomeGuard::set(&state_home);

    let memory =
        WorkspaceMemory::new(MemoryConfig { enabled: true, ..MemoryConfig::default() }).unwrap();

    assert_eq!(memory.database_path(), state_home.join("ee").join("workspace-memory.sqlite3"));
    assert!(memory.database_path().is_file());
}
