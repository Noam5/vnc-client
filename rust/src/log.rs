//! A small per-session log, so that "it does not work" can become evidence.
//!
//! A GUI launched from an application menu has nowhere to print, so anything
//! worth knowing after the fact has to be written down.
//!
//! It records what happened and never what was copied: only lengths and
//! outcomes go in.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub const MAX_LINES: usize = 2000;

/// Append-only notes about one session, truncated at the start of each.
pub struct SessionLog {
    path: PathBuf,
    max_lines: usize,
    lines: usize,
    full: bool,
}

/// Local time as `HH:MM:SS`, like Python's `time.strftime("%H:%M:%S")`.
fn stamp() -> String {
    // SAFETY: `time` accepts a null pointer; `localtime_r` writes only into the
    // zeroed `tm` we own and reads the valid `t` we pass by reference.
    let (h, m, s) = unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        (tm.tm_hour, tm.tm_min, tm.tm_sec)
    };
    format!("{h:02}:{m:02}:{s:02}")
}

impl SessionLog {
    pub fn new(path: PathBuf) -> SessionLog {
        SessionLog::with_max_lines(path, MAX_LINES)
    }

    pub fn with_max_lines(path: PathBuf, max_lines: usize) -> SessionLog {
        let log = SessionLog { path, max_lines, lines: 0, full: false };
        log.start();
        log
    }

    fn start(&self) {
        let _ = (|| -> std::io::Result<()> {
            if let Some(parent) = self.path.parent() {
                fs::create_dir_all(parent)?;
            }
            // Truncate, creating with 0600; then chmod, since the file may
            // already exist with looser permissions.
            OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&self.path)?;
            fs::set_permissions(&self.path, fs::Permissions::from_mode(0o600))
        })();
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn describe(&self) -> String {
        format!("session log: {}", self.path.display())
    }

    pub fn write(&mut self, msg: &str) {
        if self.full {
            return;
        }
        let mut msg = msg;
        if self.lines >= self.max_lines {
            self.full = true;
            msg = "log truncated; further events are not recorded";
        }
        let line = format!("[{}] {msg}\n", stamp());
        let wrote = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&self.path)
            .and_then(|mut f| f.write_all(line.as_bytes()));
        if wrote.is_err() {
            return;
        }
        self.lines += 1;
    }

    // --- clipboard, recorded by size only

    pub fn clipboard_sent(&mut self, chars: usize) {
        self.write(&format!("clipboard: sent {chars} characters to the remote"));
    }

    pub fn clipboard_received(&mut self, chars: usize) {
        self.write(&format!(
            "clipboard: received {chars} characters from the remote and applied them locally"
        ));
    }

    pub fn clipboard_unchanged(&mut self) {
        self.write("clipboard: local contents unchanged");
    }

    pub fn clipboard_skipped(&mut self, reason: &str) {
        self.write(&format!("clipboard: not sent ({reason})"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Dir {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let p = std::env::temp_dir().join(format!("vnc-log-test-{}-{}", std::process::id(), n));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Dir(p)
        }
        fn path(&self) -> PathBuf { self.0.join("session.log") }
    }
    impl Drop for Dir {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    #[test]
    fn the_log_is_mode_0600_even_over_an_old_0644_file() {
        let d = Dir::new();
        fs::write(d.path(), "old").unwrap();
        fs::set_permissions(d.path(), fs::Permissions::from_mode(0o644)).unwrap();
        let mut log = SessionLog::new(d.path());
        log.write("x");
        let mode = fs::metadata(d.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let fresh = d.0.join("new.log");
        let mut log = SessionLog::new(fresh.clone());
        log.write("x");
        assert_eq!(fs::metadata(fresh).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn a_line_is_written() {
        let d = Dir::new();
        let mut log = SessionLog::new(d.path());
        log.write("connected");
        assert!(fs::read_to_string(log.path()).unwrap().contains("connected"));
    }

    #[test]
    fn lines_are_timestamped() {
        let d = Dir::new();
        let mut log = SessionLog::new(d.path());
        log.write("hello");
        let text = fs::read_to_string(log.path()).unwrap();
        let first = text.lines().next().unwrap();
        let b = first.as_bytes();
        assert!(first.ends_with("] hello"), "{first}");
        assert_eq!(b[0], b'[');
        assert_eq!(b[9], b']');
        assert_eq!(b[3], b':');
        assert_eq!(b[6], b':');
        assert!(first[1..9].chars().filter(|c| *c != ':').all(|c| c.is_ascii_digit()), "{first}");
    }

    #[test]
    fn each_session_starts_a_fresh_log() {
        let d = Dir::new();
        let mut first = SessionLog::new(d.path());
        first.write("from the old session");
        let mut second = SessionLog::new(d.path());
        second.write("from the new one");
        let text = fs::read_to_string(d.path()).unwrap();
        assert!(!text.contains("old session"));
        assert!(text.contains("new one"));
    }

    #[test]
    fn the_log_cannot_grow_without_bound() {
        let d = Dir::new();
        let mut log = SessionLog::with_max_lines(d.path(), 5);
        for i in 0..50 {
            log.write(&format!("line {i}"));
        }
        let text = fs::read_to_string(log.path()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines.len() <= 6, "{}", lines.len());
        assert!(lines.last().unwrap().contains("log truncated; further events are not recorded"));
    }

    #[test]
    fn the_default_limit_is_2000_lines() {
        let d = Dir::new();
        let mut log = SessionLog::new(d.path());
        for i in 0..2100 {
            log.write(&format!("line {i}"));
        }
        let text = fs::read_to_string(log.path()).unwrap();
        assert_eq!(text.lines().count(), 2001);
    }

    #[test]
    fn an_unwritable_location_is_not_fatal() {
        let d = Dir::new();
        let blocked = d.0.join("not-a-directory");
        fs::write(&blocked, "in the way").unwrap();
        let mut log = SessionLog::new(blocked.join("session.log"));
        log.write("this must not panic");
    }

    #[test]
    fn clipboard_events_record_sizes_and_never_contents() {
        let d = Dir::new();
        let mut log = SessionLog::new(d.path());
        log.clipboard_sent(20);
        log.clipboard_received(22);
        log.clipboard_unchanged();
        let text = fs::read_to_string(log.path()).unwrap();
        assert!(text.contains("clipboard: sent 20 characters to the remote"));
        assert!(text.contains(
            "clipboard: received 22 characters from the remote and applied them locally"
        ));
        assert!(text.contains("clipboard: local contents unchanged"));
    }

    #[test]
    fn a_refused_clipboard_is_recorded_with_the_reason() {
        let d = Dir::new();
        let mut log = SessionLog::new(d.path());
        log.clipboard_skipped("too large");
        assert!(fs::read_to_string(log.path()).unwrap().contains("clipboard: not sent (too large)"));
    }

    #[test]
    fn the_log_says_where_it_is() {
        let d = Dir::new();
        let log = SessionLog::new(d.path());
        assert_eq!(log.describe(), format!("session log: {}", d.path().display()));
    }
}
