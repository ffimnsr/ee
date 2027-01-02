use super::*;
use ee_agent_protocol::{EnvVariable, SessionId};

fn request(session: &str, cwd: Option<PathBuf>) -> CreateTerminalRequest {
    let mut request = CreateTerminalRequest::new(SessionId::new(session), "true");
    request.cwd = cwd;
    request.env = Vec::new();
    request
}

fn wait_for(handle: &PersistentCommandHandle) -> TerminalExitStatus {
    for _ in 0..200 {
        if let Some(status) = handle.exit_status() {
            return status;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("command never completed");
}

#[test]
fn shell_keeps_cwd_across_commands_without_an_explicit_cwd() {
    let pool = PersistentShellPool::default();
    let start = std::env::current_dir().expect("cwd");
    let parent = start.parent().expect("parent cwd").to_path_buf();
    let request = request("s1", None);
    let first =
        pool.submit(&request, "cd ..", 1024, None).expect("submit").expect("shell available");
    let _ = wait_for(&first.0);
    let second =
        pool.submit(&request, "pwd", 1024, None).expect("submit").expect("shell available");
    let status = wait_for(&second.0);
    assert_eq!(status.exit_code, Some(0));
    let output = second.1.lock().expect("output").as_string();
    assert_eq!(output.trim(), parent.display().to_string(), "cwd persisted: {output:?}");
}

#[test]
fn shell_captures_exit_code_and_output() {
    let pool = PersistentShellPool::default();
    let dir = tempfile::tempdir().expect("tempdir");
    let request = request("s2", Some(dir.path().to_path_buf()));
    let (handle, output) = pool
        .submit(&request, "printf marker-output; sh -c 'exit 7'", 1024, None)
        .expect("submit")
        .expect("shell available");
    let status = wait_for(&handle);
    assert_eq!(status.exit_code, Some(7));
    assert!(output.lock().expect("output").as_string().contains("marker-output"));
}

#[test]
fn env_is_exported_for_later_commands() {
    let pool = PersistentShellPool::default();
    let dir = tempfile::tempdir().expect("tempdir");
    let mut request = request("s3", Some(dir.path().to_path_buf()));
    request.env = vec![EnvVariable::new("EE_PTY_TEST", "yes")];
    let (handle, _) = pool
        .submit(&request, "test \"$EE_PTY_TEST\" = yes", 1024, None)
        .expect("submit")
        .expect("shell available");
    assert_eq!(wait_for(&handle).exit_code, Some(0));
}

#[test]
fn sandboxed_shell_keeps_host_home_and_xdg_out_of_commands() {
    if !ee_sandbox::cached_probe().available {
        return;
    }
    let pool = PersistentShellPool::default();
    let dir = tempfile::tempdir().expect("tempdir");
    let spec = ee_sandbox::SandboxSpec::new(dir.path(), dir.path()).expect("sandbox spec");
    let mut request = request("s-env", Some(dir.path().to_path_buf()));
    request.env = vec![
        EnvVariable::new("HOME", "/host/home"),
        EnvVariable::new("GNUPGHOME", "/host/gnupg"),
        EnvVariable::new("XDG_CONFIG_HOME", "/host/config"),
        EnvVariable::new("EE_SANDBOX_TEST", "yes"),
    ];
    let (handle, output) = pool
        .submit(
            &request,
            "printf '%s|%s|%s|%s' \"$HOME\" \"$GNUPGHOME\" \"$XDG_CONFIG_HOME\" \"$EE_SANDBOX_TEST\"",
            4096,
            Some(&spec),
        )
        .expect("submit")
        .expect("sandboxed shell available");
    assert_eq!(wait_for(&handle).exit_code, Some(0));
    let output = output.lock().expect("output").as_string();
    assert!(!output.contains("/host/"), "host env leaked into sandbox: {output:?}");
    assert!(output.ends_with("|yes"), "request env missing: {output:?}");
    #[cfg(target_os = "linux")]
    assert_eq!(output, "/tmp|/tmp/.gnupg|/tmp/.config|yes");
}

#[test]
fn kill_reports_signal_and_stops_command() {
    let pool = PersistentShellPool::default();
    let dir = tempfile::tempdir().expect("tempdir");
    let request = request("s4", Some(dir.path().to_path_buf()));
    let (handle, _) =
        pool.submit(&request, "sleep 30", 1024, None).expect("submit").expect("shell available");
    handle.kill();
    let status = wait_for(&handle);
    assert_eq!(status.signal.as_deref(), Some("9"));
}

#[test]
fn pool_is_bounded_per_key() {
    let pool = PersistentShellPool::default();
    let dir = tempfile::tempdir().expect("tempdir");
    let request = request("s5", Some(dir.path().to_path_buf()));
    let mut handles = Vec::new();
    for _ in 0..MAX_SHELLS_PER_KEY {
        let (handle, _) =
            pool.submit(&request, "sleep 5", 1024, None).expect("submit").expect("shell available");
        handles.push(handle);
    }
    assert!(pool.submit(&request, "true", 1024, None).expect("submit").is_none());
    for handle in handles {
        handle.kill();
    }
}

#[test]
fn invalid_env_names_are_rejected_before_the_shell_script_runs() {
    let pool = PersistentShellPool::default();
    let dir = tempfile::tempdir().expect("tempdir");
    let mut request = request("s6", Some(dir.path().to_path_buf()));
    request.env = vec![EnvVariable::new("EVIL;touch pwned", "1")];
    let error = pool.submit(&request, "true", 1024, None).expect_err("rejected");
    assert!(error.to_string().contains("valid shell identifier"), "{error}");
    assert!(!dir.path().join("pwned").exists());
}

fn process_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    let result = unsafe { libc::kill(pid, 0) };
    result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

fn wait_process_gone(pid: u32) {
    for _ in 0..500 {
        if !process_alive(pid) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("process {pid} still alive");
}

#[cfg(target_os = "linux")]
fn descendant_pids(root: u32) -> Vec<u32> {
    use std::collections::{HashMap, HashSet, VecDeque};
    let mut parents = HashMap::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<i32>().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some((_, tail)) = stat.rsplit_once(')') else {
            continue;
        };
        let mut fields = tail.split_whitespace();
        let Some(ppid) = fields.nth(1).and_then(|value| value.parse::<i32>().ok()) else {
            continue;
        };
        parents.insert(pid, ppid);
    }
    let mut seen = HashSet::from([i32::try_from(root).unwrap_or(0)]);
    let mut queue = VecDeque::from([i32::try_from(root).unwrap_or(0)]);
    let mut descendants = Vec::new();
    while let Some(parent) = queue.pop_front() {
        for (&pid, &ppid) in &parents {
            if ppid == parent && seen.insert(pid) {
                descendants.push(pid as u32);
                queue.push_back(pid);
            }
        }
    }
    descendants
}

#[test]
fn dropping_last_shell_handle_kills_and_reaps_shell() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shell = PersistentShell::spawn(dir.path(), &[], None).expect("spawn shell");
    let pid = shell.pid;
    let handle = shell.submit("sleep 30\n", None, &[], 1024).expect("submit");
    assert!(process_alive(pid), "shell should be running");

    drop(handle);
    drop(shell);

    wait_process_gone(pid);
}

#[test]
fn dropping_pool_kills_and_reaps_shell_and_descendants() {
    let pool = PersistentShellPool::default();
    let dir = tempfile::tempdir().expect("tempdir");
    let request = request("s-drop", Some(dir.path().to_path_buf()));
    let (handle, _) = pool
        .submit(&request, "sleep 30 & echo $! > child.pid; wait", 1024, None)
        .expect("submit")
        .expect("shell available");
    let mut child_pid = None;
    for _ in 0..200 {
        if let Ok(text) = std::fs::read_to_string(dir.path().join("child.pid"))
            && let Ok(pid) = text.trim().parse::<u32>()
        {
            child_pid = Some(pid);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let child_pid = child_pid.expect("background child pid file");
    let pids = pool.shell_pids();
    assert_eq!(pids.len(), 1, "one persistent shell");
    let shell_pid = pids[0];
    assert!(process_alive(shell_pid), "shell should be running");
    assert!(process_alive(child_pid), "background descendant should be running");

    drop(handle);
    drop(pool);

    wait_process_gone(shell_pid);
    wait_process_gone(child_pid);
}

#[test]
fn dropping_sandboxed_pool_reaps_bwrap_shell_and_descendants() {
    if !ee_sandbox::cached_probe().available {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let spec = ee_sandbox::SandboxSpec::new(dir.path(), dir.path()).expect("sandbox spec");
    let pool = PersistentShellPool::default();
    let request = request("s-drop-sandbox-shell", Some(dir.path().to_path_buf()));
    let (handle, _) = pool
        .submit(&request, "sleep 30", 1024, Some(&spec))
        .expect("submit")
        .expect("sandboxed shell available");
    let pids = pool.shell_pids();
    assert_eq!(pids.len(), 1, "one sandboxed shell");
    let bwrap_pid = pids[0];
    assert!(process_alive(bwrap_pid), "bwrap wrapper should be running");
    #[cfg(target_os = "linux")]
    let descendants = {
        let mut found = Vec::new();
        for _ in 0..200 {
            found = descendant_pids(bwrap_pid);
            if !found.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!found.is_empty(), "sandbox should contain child processes");
        for pid in &found {
            assert!(process_alive(*pid), "sandboxed descendant {pid} should be running");
        }
        found
    };
    #[cfg(not(target_os = "linux"))]
    let descendants: Vec<u32> = Vec::new();

    drop(handle);
    drop(pool);

    wait_process_gone(bwrap_pid);
    for pid in descendants {
        wait_process_gone(pid);
    }
}

#[test]
fn rapid_sandboxed_shell_kill_during_startup_reaps_without_hanging() {
    if !ee_sandbox::cached_probe().available {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let spec = ee_sandbox::SandboxSpec::new(dir.path(), dir.path()).expect("sandbox spec");
    for step in 0..40u64 {
        let pool = PersistentShellPool::default();
        let request = request(&format!("s-startup-race-{step}"), Some(dir.path().to_path_buf()));
        let (handle, _) = pool
            .submit(&request, "sleep 30", 1024, Some(&spec))
            .expect("submit")
            .expect("sandboxed shell available");
        let bwrap_pid = pool.shell_pids()[0];
        let delay = Duration::from_micros((step % 20) * 200);
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        let started = Instant::now();
        drop(handle);
        pool.kill_all();
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "startup-race teardown hung at step {step} (delay={delay:?})"
        );
        wait_process_gone(bwrap_pid);
    }
}

#[test]
fn kill_closes_stdin_and_bounds_reader_join_when_grandchild_holds_pipe() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shell = PersistentShell::spawn(dir.path(), &[], None).expect("spawn shell");
    assert!(shell.stdin.lock().expect("stdin").is_some(), "stdin open before kill");
    shell.kill();
    assert!(shell.stdin.lock().expect("stdin").is_none(), "kill closes stdin");
    assert!(
        shell.submit("true", None, &[], 1024).is_err(),
        "killed shell rejects further submissions"
    );
    shell.join_readers();

    // A detached double-forked helper that reparents out of the shell's
    // process tree before kill keeps stdout open; teardown must stay bounded
    // instead of hanging indefinitely on `reader.join()`.
    #[cfg(target_os = "linux")]
    {
        let pid_file = dir.path().join("detached.pid");
        let pool = PersistentShellPool::default();
        let request = request("s-detached-fd", Some(dir.path().to_path_buf()));
        let cmd = format!(
            "( setsid sh -c 'echo $$ > \"{}\"; sleep 15' </dev/null & ) >/dev/null 0</dev/null; true",
            pid_file.display()
        );
        // Keep stderr inherited by the detached grandchild so `read_stderr`
        // cannot see EOF while the helper is alive, while the marker on stdout
        // still completes normally.
        let (handle, _) =
            pool.submit(&request, &cmd, 1024, None).expect("submit").expect("shell available");
        let mut detached_pid = None;
        for _ in 0..200 {
            if let Ok(text) = std::fs::read_to_string(&pid_file)
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                detached_pid = Some(pid);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let detached_pid = detached_pid.expect("detached helper pid");
        // Wait for the middle subshell to exit so the helper is reparented to init.
        let _ = wait_for(&handle);
        let started = Instant::now();
        drop(handle);
        pool.kill_all();
        let elapsed = started.elapsed();
        if let Ok(pid) = i32::try_from(detached_pid) {
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
        wait_process_gone(detached_pid);
        assert!(
            elapsed >= Duration::from_millis(1500) && elapsed < Duration::from_secs(6),
            "teardown should wait up to READER_JOIN_TIMEOUT then return, took {elapsed:?}"
        );
    }
}

#[test]
fn limited_sandboxes_use_the_bounded_per_command_path() {
    let pool = PersistentShellPool::default();
    let dir = tempfile::tempdir().expect("tempdir");
    let request = request("s7", Some(dir.path().to_path_buf()));
    let spec = ee_sandbox::SandboxSpec::new(dir.path(), dir.path())
        .expect("sandbox spec")
        .with_limits(ee_sandbox::ProcessLimits {
            wall_seconds: Some(1),
            ..ee_sandbox::ProcessLimits::default()
        });
    let submitted = pool.submit(&request, "true", 1024, Some(&spec)).expect("submit");
    assert!(submitted.is_none(), "a bounded command must not reuse the persistent shell");
}
