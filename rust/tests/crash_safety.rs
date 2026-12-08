//! The desktop-wide shortcut block must be released however the process dies.
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn log_path(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("vnc-crash-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_file(&p);
    p
}

fn lines(p: &Path) -> usize {
    std::fs::read_to_string(p)
        .map(|s| s.lines().filter(|l| *l == "release").count())
        .unwrap_or(0)
}

fn marker(p: &Path) -> bool {
    std::fs::read_to_string(p).map(|s| s.lines().any(|l| l == "guards-installed")).unwrap_or(false)
}

fn spawn(log: &Path, var: &str) -> Child {
    Command::new(env!("CARGO_BIN_EXE_vnc-client"))
        .env("VNC_CLIENT_TEST_RELEASE_LOG", log)
        .env(var, "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

#[test]
fn a_panic_releases_shortcuts_and_exits_101() {
    let log = log_path("panic");
    let status = spawn(&log, "VNC_CLIENT_TEST_PANIC").wait().unwrap();
    assert_eq!(status.code(), Some(101));
    // startup release, panic hook, normal exit is never reached
    assert_eq!(lines(&log), 2);
    let _ = std::fs::remove_file(log);
}

fn signal_case(sig: i32, code: i32, name: &str) {
    let log = log_path(name);
    let mut child = spawn(&log, "VNC_CLIENT_TEST_SLEEP");
    let end = Instant::now() + Duration::from_secs(5);
    while !marker(&log) {
        assert!(Instant::now() < end, "guards never installed");
        std::thread::sleep(Duration::from_millis(20));
    }
    unsafe { libc::kill(child.id() as i32, sig) };
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(code));
    assert_eq!(lines(&log), 2);
    let _ = std::fs::remove_file(log);
}

#[test]
fn sigterm_releases_shortcuts_and_exits_143() {
    signal_case(libc::SIGTERM, 143, "term");
}

#[test]
fn sigint_releases_shortcuts_and_exits_130() {
    signal_case(libc::SIGINT, 130, "int");
}

#[test]
fn sighup_releases_shortcuts_and_exits_129() {
    // Closing the terminal the client was started from.
    signal_case(libc::SIGHUP, 129, "hup");
}

#[test]
fn sigquit_releases_shortcuts_and_exits_131() {
    signal_case(libc::SIGQUIT, 131, "quit");
}

/// vnc_client.py's `test_main_hands_shortcuts_back_at_both_ends_even_if_connecting_fails`.
/// The block is desktop-wide and not reference-counted, so it is released on
/// the way in as well as out: on the way in to clear whatever a previous
/// crash left behind, on the way out because we took it. (This replaces the
/// earlier no-argument "normal exit" case: with no arguments the client now
/// opens the connection dialog instead of exiting.)
#[test]
fn main_hands_shortcuts_back_at_both_ends_even_if_connecting_fails() {
    let log = log_path("refused");
    let config = log_path("refused-config");
    // Port 1 refuses immediately, so this returns without a window.
    let output = Command::new(env!("CARGO_BIN_EXE_vnc-client"))
        .args(["127.0.0.1", "-p", "1", "--password", "x"])
        .env("VNC_CLIENT_TEST_RELEASE_LOG", &log)
        .env("XDG_CONFIG_HOME", &config)
        .env("SDL_VIDEODRIVER", "dummy")
        .env_remove("VNC_PASSWORD")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert_eq!(stderr.trim_end(), "Connection refused by 127.0.0.1:1: is a VNC server listening?");
    assert_eq!(lines(&log), 2, "expected a release at entry and exit");
    let _ = std::fs::remove_file(log);
    let _ = std::fs::remove_dir_all(config);
}
