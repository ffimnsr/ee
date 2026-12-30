//! End-to-end `git difftool`, `git difftool --dir-diff`, `git mergetool`,
//! and standalone `ee diff` / `ee merge` / `ee config git-tools` flows.
//!
//! Every TUI flow runs the real `ee` binary inside a PTY and drives it with
//! keystrokes, so exit codes, saved `$MERGED` output, permissions, and line
//! endings are checked against real Git invocations.

#![cfg(unix)]

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use vt100::Screen;

const COLS: u16 = 130;
const ROWS: u16 = 30;
const WAIT: Duration = Duration::from_secs(25);

const INHERITED_GIT_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_PREFIX",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
];

fn ee_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ee")
}

fn open_pty(rows: u16, cols: u16) -> (File, File) {
    let mut master: std::ffi::c_int = 0;
    let mut slave: std::ffi::c_int = 0;
    let mut win = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::addr_of_mut!(win),
        )
    };
    assert_eq!(rc, 0, "openpty failed: {rc}");
    let (master, slave) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
    let rc = unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &win) };
    assert_eq!(rc, 0, "TIOCSWINSZ failed");
    (master, slave)
}

fn prepare_command(cmd: &mut Command, cwd: &Path, home: &Path) {
    let mut path = OsString::from(Path::new(ee_bin()).parent().expect("ee bin parent"));
    if let Some(existing) = std::env::var_os("PATH") {
        path.push(":");
        path.push(existing);
    }
    cmd.current_dir(cwd)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("PATH", path)
        .env("TERM", "xterm-256color")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0");
    for name in INHERITED_GIT_ENV {
        cmd.env_remove(name);
    }
}

struct TestEnv {
    temp: tempfile::TempDir,
    home: PathBuf,
}

impl TestEnv {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("temp dir");
        let home = temp.path().join("home");
        fs::create_dir_all(&home).expect("home dir");
        let env = Self { temp, home };
        let _ = env.git(&env.home, &["config", "--global", "user.name", "ee-test"]);
        env.git_ok(&env.home, &["config", "--global", "user.email", "ee-test@example.invalid"]);
        env.git_ok(&env.home, &["config", "--global", "commit.gpgsign", "false"]);
        env.git_ok(&env.home, &["config", "--global", "core.autocrlf", "false"]);
        env.git_ok(&env.home, &["config", "--global", "init.defaultBranch", "main"]);
        env.install_git_tools();
        env
    }

    fn home(&self) -> &Path {
        &self.home
    }

    fn install_git_tools(&self) {
        let mut cmd = Command::new(ee_bin());
        cmd.args(["config", "git-tools", "--install", "--global"]);
        prepare_command(&mut cmd, &self.home, &self.home);
        let output = cmd.output().expect("run ee config git-tools");
        assert!(
            output.status.success(),
            "ee config git-tools --install failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn repo(&self, name: &str) -> PathBuf {
        let repo = self.temp.path().join(name);
        fs::create_dir_all(&repo).expect("repo dir");
        self.git_ok(&repo, &["init", "-q", "-b", "main"]);
        repo
    }

    fn git(&self, cwd: &Path, args: &[&str]) -> Output {
        let mut cmd = Command::new("git");
        cmd.args(args);
        prepare_command(&mut cmd, cwd, &self.home);
        cmd.output().expect("run git")
    }

    fn git_ok(&self, cwd: &Path, args: &[&str]) -> String {
        let output = self.git(cwd, args);
        assert!(
            output.status.success(),
            "git {args:?} failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }
}

struct PtyChild {
    child: Child,
    master: File,
    rx: mpsc::Receiver<Option<Vec<u8>>>,
    parser: vt100::Parser,
    finished: bool,
}

impl PtyChild {
    fn spawn(argv: &[&str], cwd: &Path, home: &Path) -> Self {
        let (master, slave) = open_pty(ROWS, COLS);
        let mut cmd = Command::new(argv[0]);
        cmd.args(&argv[1..]);
        prepare_command(&mut cmd, cwd, home);
        cmd.stdin(Stdio::from(slave.try_clone().expect("clone slave stdin")))
            .stdout(Stdio::from(slave.try_clone().expect("clone slave stdout")))
            .stderr(Stdio::from(slave.try_clone().expect("clone slave stderr")));
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd.spawn().expect("spawn pty child");
        drop(slave);
        let reader_master = master.try_clone().expect("clone master");
        let rx = spawn_reader(reader_master);
        Self { child, master, rx, parser: vt100::Parser::new(ROWS, COLS, 0), finished: false }
    }

    fn screen_text(&self) -> String {
        self.parser.screen().contents()
    }

    fn send(&mut self, bytes: &[u8]) {
        self.master.write_all(bytes).expect("write pty keys");
        self.master.flush().expect("flush pty keys");
    }

    fn wait_for(&mut self, timeout: Duration, what: &str, mut pred: impl FnMut(&Screen) -> bool) {
        let deadline = Instant::now() + timeout;
        loop {
            if pred(self.parser.screen()) {
                return;
            }
            let now = Instant::now();
            if now >= deadline {
                panic!("timeout waiting for {what};\nscreen:\n{}", self.screen_text());
            }
            match self.rx.recv_timeout((deadline - now).min(Duration::from_millis(40))) {
                Ok(Some(bytes)) => self.parser.process(&bytes),
                Ok(None) => {
                    panic!("pty closed waiting for {what};\nscreen:\n{}", self.screen_text());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("pty reader lost waiting for {what};\nscreen:\n{}", self.screen_text());
                }
            }
        }
    }

    fn wait_text(&mut self, what: &str, needle: &str) {
        self.wait_for(WAIT, what, |screen| screen.contents().contains(needle));
    }

    fn wait_exit(&mut self, timeout: Duration, what: &str) -> ExitStatus {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                self.finished = true;
                return status;
            }
            let now = Instant::now();
            if now >= deadline {
                panic!("timeout waiting for {what} exit;\nscreen:\n{}", self.screen_text());
            }
            match self.rx.recv_timeout((deadline - now).min(Duration::from_millis(25))) {
                Ok(Some(bytes)) => self.parser.process(&bytes),
                Ok(None) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {}
            }
        }
    }

    fn drain_output(&mut self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return;
            }
            match self.rx.recv_timeout(deadline - now) {
                Ok(Some(bytes)) => self.parser.process(&bytes),
                Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => return,
            }
        }
    }
}

impl Drop for PtyChild {
    fn drop(&mut self) {
        if !self.finished {
            let pid = self.child.id() as i32;
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn spawn_reader(mut master: File) -> mpsc::Receiver<Option<Vec<u8>>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match master.read(&mut buf) {
                Ok(0) => {
                    let _ = tx.send(None);
                    break;
                }
                Ok(n) => {
                    if tx.send(Some(buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
                Err(_) => {
                    let _ = tx.send(None);
                    break;
                }
            }
        }
    });
    rx
}

fn setup_conflict(
    env: &TestEnv,
    name: &str,
    file: &str,
    base: &[u8],
    theirs: &[u8],
    ours: &[u8],
    mode: u32,
) -> (PathBuf, PathBuf) {
    let repo = env.repo(name);
    let path = repo.join(file);
    fs::write(&path, base).expect("write base");
    fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("chmod base");
    env.git_ok(&repo, &["add", file]);
    env.git_ok(&repo, &["commit", "-qm", "base"]);
    env.git_ok(&repo, &["checkout", "-qb", "feature"]);
    fs::write(&path, theirs).expect("write theirs");
    env.git_ok(&repo, &["commit", "-qam", "theirs"]);
    env.git_ok(&repo, &["checkout", "-q", "main"]);
    fs::write(&path, ours).expect("write ours");
    env.git_ok(&repo, &["commit", "-qam", "ours"]);
    let merge = env.git(&repo, &["merge", "feature"]);
    assert!(!merge.status.success(), "merge should conflict");
    (repo, path)
}

fn wait_file_contents(path: &Path, expected: &[u8]) {
    let deadline = Instant::now() + WAIT;
    loop {
        if fs::read(path).ok().as_deref() == Some(expected) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "file {} did not reach expected contents",
            path.display()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

fn screen_has_token(screen: &Screen, token: &str) -> bool {
    screen.contents().split_whitespace().any(|word| word == token)
}

fn edit_and_save(tui: &mut PtyChild, inserted: &str, expected_screen: &str) {
    tui.send(b"i");
    tui.wait_text("insert mode", "INS");
    tui.send(inserted.as_bytes());
    tui.wait_text("edited text", expected_screen);
    tui.send(b"\x1b");
    tui.wait_for(WAIT, "normal mode", |screen| !screen_has_token(screen, "INS"));
    tui.send(b":w\r");
}

#[test]
fn git_mergetool_resolves_and_preserves_crlf_and_mode() {
    let env = TestEnv::new();
    let (repo, file) = setup_conflict(
        &env,
        "merge-resolve",
        "sample.txt",
        b"top\r\nbase\r\nbottom\r\n",
        b"top\r\ntheirs\r\nbottom\r\n",
        b"top\r\nours\r\nbottom\r\n",
        0o755,
    );
    let mut tui = PtyChild::spawn(&["git", "mergetool", "--no-prompt"], &repo, env.home());
    tui.wait_text("merge result pane", "RESULT");
    tui.wait_text("conflict banner", "[CONFLICT]");
    tui.send(b"1");
    tui.wait_text("resolution", "[RESOLVED]");
    tui.send(b":wq\r");
    let status = tui.wait_exit(WAIT, "git mergetool resolve");
    assert!(
        status.success(),
        "git mergetool should exit 0 after resolved save: {status:?}\nscreen:\n{}",
        tui.screen_text()
    );
    assert_eq!(fs::read(&file).expect("read merged"), b"top\r\nours\r\nbottom\r\n");
    assert_eq!(fs::metadata(&file).expect("stat merged").permissions().mode() & 0o777, 0o755);
}

#[test]
fn git_mergetool_abort_exits_one_and_leaves_worktree_conflicted() {
    let env = TestEnv::new();
    let (repo, file) = setup_conflict(
        &env,
        "merge-abort",
        "sample.txt",
        b"top\nbase\nbottom\n",
        b"top\ntheirs\nbottom\n",
        b"top\nours\nbottom\n",
        0o644,
    );
    let before = fs::read(&file).expect("read conflicted file");
    assert!(before.windows(7).any(|window| window == b"<<<<<<<"));

    let mut tui = PtyChild::spawn(&["git", "mergetool", "--no-prompt"], &repo, env.home());
    tui.wait_text("merge result pane", "RESULT");
    tui.send(b":cq\r");
    let status = tui.wait_exit(WAIT, "git mergetool abort");
    assert_eq!(
        status.code(),
        Some(1),
        "trustExitCode abort should exit 1: {status:?}\nscreen:\n{}",
        tui.screen_text()
    );
    assert_eq!(fs::read(&file).expect("read after abort"), before);
    let short = env.git_ok(&repo, &["status", "--porcelain"]);
    assert!(short.contains("UU sample.txt"), "worktree must stay unmerged: {short}");
}

#[test]
fn git_mergetool_add_add_and_delete_modify() {
    let env = TestEnv::new();
    // Add/add conflict: `$BASE` is empty/missing.
    let repo = env.repo("merge-add-add");
    fs::write(repo.join("base.txt"), "base\n").expect("write base");
    env.git_ok(&repo, &["add", "base.txt"]);
    env.git_ok(&repo, &["commit", "-qm", "base"]);
    env.git_ok(&repo, &["checkout", "-qb", "feature"]);
    fs::write(repo.join("both.txt"), "theirs\n").expect("write theirs");
    env.git_ok(&repo, &["add", "both.txt"]);
    env.git_ok(&repo, &["commit", "-qm", "theirs"]);
    env.git_ok(&repo, &["checkout", "-q", "main"]);
    fs::write(repo.join("both.txt"), "ours\n").expect("write ours");
    env.git_ok(&repo, &["add", "both.txt"]);
    env.git_ok(&repo, &["commit", "-qm", "ours"]);
    assert!(!env.git(&repo, &["merge", "feature"]).status.success());

    let mut tui = PtyChild::spawn(&["git", "mergetool", "--no-prompt"], &repo, env.home());
    tui.wait_text("add/add result pane", "RESULT");
    tui.send(b"2");
    tui.wait_text("add/add resolution", "[RESOLVED]");
    tui.send(b":wq\r");
    let status = tui.wait_exit(WAIT, "add/add mergetool");
    assert!(
        status.success(),
        "add/add mergetool should exit 0: {status:?}\nscreen:\n{}",
        tui.screen_text()
    );
    assert_eq!(fs::read(repo.join("both.txt")).expect("read add/add"), b"theirs\n");

    // Delete/modify conflict: Git first asks whether to keep the modified file.
    let repo = env.repo("merge-delete-modify");
    fs::write(repo.join("del.txt"), "top\nbase\nbottom\n").expect("write base");
    env.git_ok(&repo, &["add", "del.txt"]);
    env.git_ok(&repo, &["commit", "-qm", "base"]);
    env.git_ok(&repo, &["checkout", "-qb", "feature"]);
    fs::write(repo.join("del.txt"), "top\ntheirs\nbottom\n").expect("write theirs");
    env.git_ok(&repo, &["commit", "-qam", "theirs"]);
    env.git_ok(&repo, &["checkout", "-q", "main"]);
    env.git_ok(&repo, &["rm", "-q", "del.txt"]);
    env.git_ok(&repo, &["commit", "-qm", "delete"]);
    assert!(!env.git(&repo, &["merge", "feature"]).status.success());

    let mut tui = PtyChild::spawn(&["git", "mergetool", "--no-prompt"], &repo, env.home());
    tui.wait_text("delete/modify prompt", "Use (m)odified or (d)eleted file");
    tui.send(b"m\r");
    let status = tui.wait_exit(WAIT, "delete/modify mergetool");
    assert!(
        status.success(),
        "delete/modify mergetool should exit 0: {status:?}\nscreen:\n{}",
        tui.screen_text()
    );
    assert_eq!(
        fs::read(repo.join("del.txt")).expect("read delete/modify"),
        b"top\ntheirs\nbottom\n"
    );
    let short = env.git_ok(&repo, &["status", "--porcelain"]);
    assert!(short.contains("A  del.txt"), "delete/modify resolution stages file: {short}");
}

#[test]
fn git_difftool_single_file_edit_save_and_abort() {
    let env = TestEnv::new();
    let repo = env.repo("difftool-single");
    fs::write(repo.join("f.txt"), "alpha\nbeta\n").expect("write f");
    fs::write(repo.join("other.txt"), "one\ntwo\n").expect("write other");
    env.git_ok(&repo, &["add", "."]);
    env.git_ok(&repo, &["commit", "-qm", "base"]);
    fs::write(repo.join("f.txt"), "alpha\nBETA\n").expect("modify f");
    fs::write(repo.join("other.txt"), "one\nTWO\n").expect("modify other");

    let mut tui =
        PtyChild::spawn(&["git", "difftool", "--no-prompt", "--", "f.txt"], &repo, env.home());
    tui.wait_text("difftool layout", "LOCAL");
    tui.wait_text("difftool worktree label", "WORKTREE");
    tui.wait_text("difftool content", "BETA");
    edit_and_save(&mut tui, "X", "Xalpha");
    wait_file_contents(&repo.join("f.txt"), b"Xalpha\nBETA\n");
    tui.send(b":q\r");
    let status = tui.wait_exit(WAIT, "git difftool save");
    assert!(
        status.success(),
        "git difftool should exit 0 after save: {status:?}\nscreen:\n{}",
        tui.screen_text()
    );
    assert_eq!(fs::read(repo.join("other.txt")).expect("read other"), b"one\nTWO\n");

    let mut tui =
        PtyChild::spawn(&["git", "difftool", "--no-prompt", "--", "f.txt"], &repo, env.home());
    tui.wait_text("difftool layout", "LOCAL");
    tui.send(b":cq\r");
    let status = tui.wait_exit(WAIT, "git difftool abort");
    assert!(!status.success(), "git difftool abort must fail: {status:?}");
    assert_eq!(fs::read(repo.join("f.txt")).expect("read f"), b"Xalpha\nBETA\n");
}

#[test]
fn git_difftool_dir_diff_edits_through_symlinks_and_abort_is_clean() {
    let env = TestEnv::new();
    let repo = env.repo("difftool-dir");
    fs::write(repo.join("f.txt"), "alpha\nbeta\n").expect("write f");
    fs::write(repo.join("other.txt"), "one\ntwo\n").expect("write other");
    env.git_ok(&repo, &["add", "."]);
    env.git_ok(&repo, &["commit", "-qm", "base"]);
    fs::write(repo.join("f.txt"), "alpha\nBETA\n").expect("modify f");
    fs::write(repo.join("other.txt"), "one\nTWO\n").expect("modify other");

    let mut tui = PtyChild::spawn(&["git", "difftool", "--no-prompt", "-d"], &repo, env.home());
    tui.wait_text("dir-diff sidebar", "CHANGES");
    tui.wait_text("dir-diff file", "f.txt");
    tui.wait_text("dir-diff content", "BETA");
    edit_and_save(&mut tui, "X", "Xalpha");
    wait_file_contents(&repo.join("f.txt"), b"Xalpha\nBETA\n");
    tui.send(b":q\r");
    let status = tui.wait_exit(WAIT, "git difftool -d save");
    assert!(
        status.success(),
        "git difftool -d should exit 0 after save: {status:?}\nscreen:\n{}",
        tui.screen_text()
    );
    assert_eq!(fs::read(repo.join("other.txt")).expect("read other"), b"one\nTWO\n");

    // An abort after an unsaved edit must not touch the worktree.
    let mut tui = PtyChild::spawn(&["git", "difftool", "--no-prompt", "-d"], &repo, env.home());
    tui.wait_text("dir-diff sidebar", "CHANGES");
    tui.wait_text("dir-diff content", "BETA");
    tui.send(b"i");
    tui.wait_text("insert mode", "INS");
    tui.send(b"Y");
    tui.wait_text("unsaved edit", "YXalpha");
    tui.send(b"\x1b");
    tui.wait_for(WAIT, "normal mode", |screen| !screen_has_token(screen, "INS"));
    tui.send(b":cq\r");
    let status = tui.wait_exit(WAIT, "git difftool -d abort");
    assert!(!status.success(), "git difftool -d abort must fail: {status:?}");
    assert_eq!(fs::read(repo.join("f.txt")).expect("read f"), b"Xalpha\nBETA\n");
}

#[test]
fn git_difftool_handles_dev_null_added_and_deleted_files() {
    let env = TestEnv::new();
    let repo = env.repo("difftool-devnull");
    fs::write(repo.join("keep.txt"), "keep\n").expect("write keep");
    env.git_ok(&repo, &["add", "."]);
    env.git_ok(&repo, &["commit", "-qm", "base"]);
    fs::write(repo.join("added.txt"), "added\n").expect("write added");
    env.git_ok(&repo, &["add", "added.txt"]);
    env.git_ok(&repo, &["commit", "-qm", "add"]);
    env.git_ok(&repo, &["rm", "-q", "keep.txt"]);
    env.git_ok(&repo, &["commit", "-qm", "delete"]);

    let mut tui = PtyChild::spawn(
        &["git", "difftool", "--no-prompt", "HEAD~2", "HEAD~1", "--", "added.txt"],
        &repo,
        env.home(),
    );
    tui.wait_text("added file title", "added.txt");
    tui.wait_text("added file empty left", "EMPTY");
    tui.send(b":q\r");
    let status = tui.wait_exit(WAIT, "git difftool added");
    assert!(status.success(), "added /dev/null difftool exit: {status:?}");

    let mut tui = PtyChild::spawn(
        &["git", "difftool", "--no-prompt", "HEAD~1", "HEAD", "--", "keep.txt"],
        &repo,
        env.home(),
    );
    tui.wait_text("deleted file title", "keep.txt");
    tui.wait_text("deleted file empty right", "EMPTY");
    tui.send(b":q\r");
    let status = tui.wait_exit(WAIT, "git difftool deleted");
    assert!(status.success(), "deleted /dev/null difftool exit: {status:?}");
}

#[test]
fn standalone_diff_cli_plans_no_index_staged_range_and_worktree() {
    let env = TestEnv::new();
    let dir = env.temp.path().join("plain");
    fs::create_dir_all(&dir).expect("plain dir");
    fs::write(dir.join("left.txt"), "alpha\nbeta\n").expect("write left");
    fs::write(dir.join("right.txt"), "alpha\nBETA\n").expect("write right");
    let mut tui =
        PtyChild::spawn(&["ee", "diff", "--no-index", "left.txt", "right.txt"], &dir, env.home());
    tui.wait_text("no-index label", "left.txt");
    tui.wait_text("no-index diff", "BETA");
    tui.send(b":q\r");
    assert!(tui.wait_exit(WAIT, "ee diff --no-index").success());

    let repo = env.repo("diff-cli");
    let file = repo.join("sample.txt");
    fs::write(&file, "one\ntwo\n").expect("write sample");
    env.git_ok(&repo, &["add", "."]);
    env.git_ok(&repo, &["commit", "-qm", "base"]);
    fs::write(&file, "one\ntwo\nthree\n").expect("modify sample");
    env.git_ok(&repo, &["commit", "-qam", "second"]);
    fs::write(&file, "one\ntwo\nthree\nfour\n").expect("stage sample");
    env.git_ok(&repo, &["add", "sample.txt"]);

    // Staged target compares HEAD against the index.
    let mut tui = PtyChild::spawn(&["ee", "diff", "--staged"], &repo, env.home());
    tui.wait_text("staged diff", "four");
    tui.send(b":q\r");
    assert!(tui.wait_exit(WAIT, "ee diff --staged").success());

    // Range target compares two commits.
    let mut tui = PtyChild::spawn(&["ee", "diff", "HEAD~1..HEAD"], &repo, env.home());
    tui.wait_text("range diff", "three");
    tui.send(b":q\r");
    assert!(tui.wait_exit(WAIT, "ee diff range").success());

    // Working-tree target.
    let mut tui = PtyChild::spawn(&["ee", "diff"], &repo, env.home());
    tui.wait_text("worktree diff", "four");
    tui.send(b":q\r");
    assert!(tui.wait_exit(WAIT, "ee diff worktree").success());
}

#[test]
fn standalone_diff_cli_accepts_paths_directories_and_clean_errors() {
    let env = TestEnv::new();
    let repo = env.repo("diff-paths");
    fs::create_dir_all(repo.join("sub")).expect("subdir");
    fs::write(repo.join("sample.txt"), "root\nbase\n").expect("write sample");
    fs::write(repo.join("sub/nested.txt"), "sub\nbase\n").expect("write nested");
    env.git_ok(&repo, &["add", "."]);
    env.git_ok(&repo, &["commit", "-qm", "base"]);
    fs::write(repo.join("sample.txt"), "root\nBASE\n").expect("modify sample");
    fs::write(repo.join("sub/nested.txt"), "sub\nSTAGED\n").expect("modify nested");

    // `ee diff .` — dotted directory path is a path, not a revision.
    let mut tui = PtyChild::spawn(&["ee", "diff", "."], &repo, env.home());
    tui.wait_text("dot path diff", "BASE");
    tui.send(b":q\r");
    assert!(tui.wait_exit(WAIT, "ee diff .").success());

    // Directory scope selects a changed file under that directory.
    let mut tui = PtyChild::spawn(&["ee", "diff", "sub"], &repo, env.home());
    tui.wait_text("subdirectory diff", "STAGED");
    tui.send(b":q\r");
    assert!(tui.wait_exit(WAIT, "ee diff sub").success());

    // `--staged` accepts a directory path too.
    env.git_ok(&repo, &["add", "sub/nested.txt"]);
    let mut tui = PtyChild::spawn(&["ee", "diff", "--staged", "."], &repo, env.home());
    tui.wait_text("staged dot diff", "STAGED");
    tui.send(b":q\r");
    assert!(tui.wait_exit(WAIT, "ee diff --staged .").success());

    // Revision range with a directory path filters the diff.
    env.git_ok(&repo, &["commit", "-qm", "stage nested"]);
    fs::write(repo.join("sub/nested.txt"), "sub\nSECOND\n").expect("modify nested again");
    env.git_ok(&repo, &["commit", "-qam", "second nested"]);
    let mut tui = PtyChild::spawn(&["ee", "diff", "HEAD~1..HEAD", "sub"], &repo, env.home());
    tui.wait_text("range directory diff", "SECOND");
    tui.send(b":q\r");
    assert!(tui.wait_exit(WAIT, "ee diff range sub").success());

    // Invalid paths/revisions report one plain error, not raw libgit2 text.
    let mut tui = PtyChild::spawn(&["ee", "diff", "missing-file"], &repo, env.home());
    let status = tui.wait_exit(WAIT, "ee diff missing-file");
    tui.drain_output(Duration::from_millis(500));
    assert_eq!(status.code(), Some(2));
    let screen = tui.screen_text();
    assert!(screen.contains("error: ee diff ("), "{screen}");
    assert!(
        screen.contains("'missing-file' is not a file, directory, or known revision"),
        "{screen}"
    );
    assert!(!screen.contains("class="), "{screen}");
    assert!(!screen.contains("InvalidSpec"), "{screen}");

    let mut tui = PtyChild::spawn(&["ee", "diff", "HEAD", "missing-file"], &repo, env.home());
    let status = tui.wait_exit(WAIT, "ee diff HEAD missing-file");
    tui.drain_output(Duration::from_millis(500));
    assert_eq!(status.code(), Some(2));
    let screen = tui.screen_text();
    assert!(screen.contains("is not a file, directory, or known revision"), "{screen}");
    assert!(!screen.contains("class="), "{screen}");

    // Deleted tracked paths still resolve as file paths instead of revisions.
    let repo = env.repo("diff-deleted-path");
    fs::write(repo.join("removed.txt"), "removed-line\n").expect("write removed");
    env.git_ok(&repo, &["add", "."]);
    env.git_ok(&repo, &["commit", "-qm", "base"]);
    fs::remove_file(repo.join("removed.txt")).expect("delete removed");
    let mut tui = PtyChild::spawn(&["ee", "diff", "removed.txt"], &repo, env.home());
    tui.wait_text("deleted path diff", "removed-line");
    tui.send(b":q\r");
    assert!(tui.wait_exit(WAIT, "ee diff deleted path").success());
}

#[test]
fn standalone_merge_cli_auto_explicit_and_positional_forms() {
    let env = TestEnv::new();
    // Auto-discovery in a conflicted repository.
    let (repo, file) = setup_conflict(
        &env,
        "merge-cli",
        "sample.txt",
        b"top\nbase\nbottom\n",
        b"top\ntheirs\nbottom\n",
        b"top\nours\nbottom\n",
        0o644,
    );
    let mut tui = PtyChild::spawn(&["ee", "merge"], &repo, env.home());
    tui.wait_text("auto merge result pane", "RESULT");
    tui.send(b"1");
    tui.wait_text("auto merge resolved", "[RESOLVED]");
    tui.send(b":wq\r");
    assert!(tui.wait_exit(WAIT, "ee merge auto").success());
    assert_eq!(fs::read(&file).expect("read auto"), b"top\nours\nbottom\n");

    // Positional 4-arg mergetool form: LOCAL BASE REMOTE MERGED.
    let dir = env.temp.path().join("positional");
    fs::create_dir_all(&dir).expect("positional dir");
    fs::write(dir.join("local.txt"), "ours\n").expect("local");
    fs::write(dir.join("base.txt"), "base\n").expect("base");
    fs::write(dir.join("remote.txt"), "theirs\n").expect("remote");
    let mut tui = PtyChild::spawn(
        &["ee", "merge", "local.txt", "base.txt", "remote.txt", "merged4.txt"],
        &dir,
        env.home(),
    );
    tui.wait_text("4-arg result pane", "RESULT");
    tui.send(b"2");
    tui.wait_text("4-arg resolved", "[RESOLVED]");
    tui.send(b":wq\r");
    assert!(tui.wait_exit(WAIT, "ee merge 4-arg").success());
    assert_eq!(fs::read(dir.join("merged4.txt")).expect("read merged4"), b"theirs\n");

    // Positional 3-arg form: LOCAL REMOTE MERGED (no base).
    let mut tui = PtyChild::spawn(
        &["ee", "merge", "local.txt", "remote.txt", "merged3.txt"],
        &dir,
        env.home(),
    );
    tui.wait_text("3-arg result pane", "RESULT");
    tui.send(b"1");
    tui.wait_text("3-arg resolved", "[RESOLVED]");
    tui.send(b":wq\r");
    assert!(tui.wait_exit(WAIT, "ee merge 3-arg").success());
    assert_eq!(fs::read(dir.join("merged3.txt")).expect("read merged3"), b"ours\n");

    // Delete/modify explicit form: missing local side with base and remote.
    fs::write(dir.join("base_dm.txt"), "base\n").expect("write base_dm");
    fs::write(dir.join("remote_dm.txt"), "theirs\n").expect("write remote_dm");
    let mut tui = PtyChild::spawn(
        &[
            "ee",
            "merge",
            "--base",
            "base_dm.txt",
            "--local",
            "missing_local.txt",
            "--remote",
            "remote_dm.txt",
            "--output",
            "merged_dm.txt",
        ],
        &dir,
        env.home(),
    );
    tui.wait_text("delete/modify explicit result pane", "RESULT");
    tui.send(b"2");
    tui.wait_text("delete/modify explicit resolved", "[RESOLVED]");
    tui.send(b":wq\r");
    assert!(tui.wait_exit(WAIT, "ee merge delete/modify").success());
    assert_eq!(fs::read(dir.join("merged_dm.txt")).expect("read merged_dm"), b"theirs\n");
}

#[test]
fn cli_non_tty_guard_and_git_tools_configuration() {
    let env = TestEnv::new();
    let a = env.temp.path().join("a.txt");
    let b = env.temp.path().join("b.txt");
    fs::write(&a, "alpha\n").expect("write a");
    fs::write(&b, "beta\n").expect("write b");

    let mut diff = Command::new(ee_bin());
    diff.args(["diff", "--no-index", "a.txt", "b.txt"]);
    prepare_command(&mut diff, env.temp.path(), env.home());
    diff.stdin(Stdio::null());
    let output = diff.output().expect("run non-tty diff");
    assert_eq!(output.status.code(), Some(2), "non-TTY ee diff exits 2");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("requires a terminal"),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let mut merge = Command::new(ee_bin());
    merge.args(["merge"]);
    prepare_command(&mut merge, env.temp.path(), env.home());
    merge.stdin(Stdio::null());
    let output = merge.output().expect("run non-tty merge");
    assert_eq!(output.status.code(), Some(2), "non-TTY ee merge exits 2");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("requires a terminal"),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let mut print = Command::new(ee_bin());
    print.args(["config", "git-tools", "--print"]);
    prepare_command(&mut print, env.temp.path(), env.home());
    let output = print.output().expect("run ee config git-tools --print");
    assert!(output.status.success());
    let snippet = String::from_utf8_lossy(&output.stdout);
    assert!(snippet.contains("[diff]"), "{snippet}");
    assert!(snippet.contains("tool = ee"), "{snippet}");
    assert!(snippet.contains("[difftool \"ee\"]"), "{snippet}");
    assert!(snippet.contains("trustExitCode = true"), "{snippet}");
    assert!(snippet.contains("[merge]"), "{snippet}");
    assert!(snippet.contains("[mergetool \"ee\"]"), "{snippet}");
    assert!(
        snippet.contains("ee diff --tool --path \"$MERGED\" \"$LOCAL\" \"$REMOTE\""),
        "{snippet}"
    );
    assert!(
        snippet.contains(
            "ee merge --base \"$BASE\" --local \"$LOCAL\" --remote \"$REMOTE\" --output \"$MERGED\""
        ),
        "{snippet}"
    );

    let global =
        |key: &str| env.git_ok(&env.home, &["config", "--global", "--get", key]).trim().to_owned();
    assert_eq!(global("diff.tool"), "ee");
    assert_eq!(global("difftool.trustExitCode"), "true");
    assert_eq!(
        global("difftool.ee.cmd"),
        "ee diff --tool --path \"$MERGED\" \"$LOCAL\" \"$REMOTE\""
    );
    assert_eq!(global("merge.tool"), "ee");
    assert_eq!(
        global("mergetool.ee.cmd"),
        "ee merge --base \"$BASE\" --local \"$LOCAL\" --remote \"$REMOTE\" --output \"$MERGED\""
    );
    assert_eq!(global("mergetool.ee.trustExitCode"), "true");

    // Local-scope install targets the repository config.
    let repo = env.repo("git-tools-local");
    let mut local = Command::new(ee_bin());
    local.args(["config", "git-tools", "--install", "--local"]);
    prepare_command(&mut local, &repo, env.home());
    let output = local.output().expect("run ee config git-tools --install --local");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let local_cfg =
        |key: &str| env.git_ok(&repo, &["config", "--local", "--get", key]).trim().to_owned();
    assert_eq!(local_cfg("diff.tool"), "ee");
    assert_eq!(local_cfg("merge.tool"), "ee");
    assert_eq!(local_cfg("mergetool.ee.trustExitCode"), "true");

    let mut doctor = Command::new(ee_bin());
    doctor.args(["doctor", "--json"]);
    prepare_command(&mut doctor, &env.home, env.home());
    let output = doctor.output().expect("run ee doctor --json");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("\"git_tools_configured\": true"), "doctor stdout: {stdout}");
}
