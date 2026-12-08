//! Bidirectional clipboard synchronisation.
//!
//! RFB cut text is Latin-1 with LF-only line endings (RFC 6143 7.5.6), so text
//! is normalised on the way out and characters outside Latin-1 cannot be
//! carried at all. Nothing reports local clipboard changes, so the contents
//! are polled. Only sizes are ever logged, never contents.
//!
//! Anything copied on this machine reaches the remote as it is copied,
//! passwords included.

use crate::log::SessionLog;

/// A copied megabyte would stall a slow link for no good reason.
pub const MAX_BYTES: usize = 256 * 1024;

/// The desktop clipboard.
pub trait LocalClipboard {
    fn read(&mut self) -> Option<String>;
    fn write(&mut self, text: &str) -> Result<(), ()>;
}

/// The SDL clipboard. Python tried several MIME types through pygame.scrap;
/// SDL negotiates text/plain UTF-8 with the desktop itself.
pub struct SdlClipboard {
    util: sdl2::clipboard::ClipboardUtil,
}

impl SdlClipboard {
    pub fn new(util: sdl2::clipboard::ClipboardUtil) -> SdlClipboard {
        SdlClipboard { util }
    }
}

impl LocalClipboard for SdlClipboard {
    fn read(&mut self) -> Option<String> {
        if !self.util.has_clipboard_text() {
            return None;
        }
        let text = self.util.clipboard_text().ok()?.replace('\0', "");
        if text.is_empty() { None } else { Some(text) }
    }

    fn write(&mut self, text: &str) -> Result<(), ()> {
        self.util.set_clipboard_text(text).map_err(|_| ())
    }
}

/// Keeps the local and remote clipboards in step. Both the last text received
/// and the last sent are remembered so neither direction echoes the other.
pub struct ClipboardSync {
    local: Box<dyn LocalClipboard>,
    max_bytes: usize,
    last_local: Option<String>,
    last_remote: Option<String>,
    last_sent: Option<String>,
}

impl ClipboardSync {
    pub fn new(
        mut local: Box<dyn LocalClipboard>,
        max_bytes: usize,
        log: &mut SessionLog,
    ) -> ClipboardSync {
        // Whatever was already there belongs to the user's earlier work, so it
        // is not pushed to the remote.
        let last_local = local.read();
        let state = if last_local.is_some() { "readable" } else { "NOT readable" };
        log.write(&format!("clipboard: local clipboard is {state}"));
        ClipboardSync { local, max_bytes, last_local, last_remote: None, last_sent: None }
    }

    /// Normalised Latin-1-safe text, or `None` if there is nothing to send.
    pub fn for_the_wire(&self, text: &str) -> Option<String> {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        if text.is_empty() {
            return None;
        }
        let text: String = text.chars().map(|c| if (c as u32) <= 0xFF { c } else { '?' }).collect();
        if text.chars().count() > self.max_bytes {
            return None;
        }
        Some(text)
    }

    /// The local clipboard as it is now, for typing into the remote. Reading
    /// it is not noticing a change: the next [`ClipboardSync::poll`] still
    /// decides on its own whether to send it.
    pub fn read_local(&mut self) -> Option<String> {
        self.local.read()
    }

    /// Returns the payload to send if the local clipboard changed.
    pub fn poll(&mut self, log: &mut SessionLog) -> Option<String> {
        let text = self.local.read()?;
        if self.last_local.as_deref() == Some(text.as_str()) {
            return None;
        }
        self.last_local = Some(text.clone());
        if self.last_remote.as_deref() == Some(text.as_str()) {
            log.clipboard_skipped("it is the text the remote just sent");
            return None;
        }
        let Some(payload) = self.for_the_wire(&text) else {
            let n = text.chars().count();
            // Normalisation only shrinks text, so a nonempty text that yields
            // nothing is over the limit; compare as Python does.
            if n > self.max_bytes {
                log.clipboard_skipped(&format!("too large ({n} characters)"));
            } else {
                log.clipboard_skipped("empty");
            }
            return None;
        };
        self.last_sent = Some(payload.clone());
        log.clipboard_sent(payload.chars().count());
        Some(payload)
    }

    /// Put text from the remote on the local clipboard. True if applied.
    pub fn receive(&mut self, text: &str, log: &mut SessionLog) -> bool {
        if self.last_remote.as_deref() == Some(text) || self.last_sent.as_deref() == Some(text) {
            return false;
        }
        self.last_remote = Some(text.to_string());
        // Our own write must not look like a local change on the next poll.
        self.last_local = Some(text.to_string());
        if self.local.write(text).is_err() {
            log.clipboard_skipped("the local clipboard refused the write");
            return false;
        }
        log.clipboard_received(text.chars().count());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::fs;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct State {
        text: Option<String>,
        writes: Vec<String>,
        fail_read: bool,
        fail_write: bool,
    }

    #[derive(Clone, Default)]
    struct Fake(Rc<RefCell<State>>);
    impl Fake {
        fn set(&self, t: &str) { self.0.borrow_mut().text = Some(t.to_string()); }
        fn text(&self) -> Option<String> { self.0.borrow().text.clone() }
        fn writes(&self) -> Vec<String> { self.0.borrow().writes.clone() }
    }
    impl LocalClipboard for Fake {
        fn read(&mut self) -> Option<String> {
            let s = self.0.borrow();
            if s.fail_read { None } else { s.text.clone() }
        }
        fn write(&mut self, text: &str) -> Result<(), ()> {
            let mut s = self.0.borrow_mut();
            if s.fail_write { return Err(()); }
            s.text = Some(text.to_string());
            s.writes.push(text.to_string());
            Ok(())
        }
    }

    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Dir {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let p = std::env::temp_dir().join(format!("vnc-clip-test-{}-{}", std::process::id(), n));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Dir(p)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    struct Rig {
        clip: ClipboardSync,
        local: Fake,
        log: SessionLog,
        _dir: Dir,
    }
    impl Rig {
        fn logged(&self) -> String { fs::read_to_string(self.log.path()).unwrap() }
    }

    fn sync(local_text: Option<&str>, max_bytes: usize) -> Rig {
        let dir = Dir::new();
        let mut log = SessionLog::new(dir.0.join("session.log"));
        let local = Fake::default();
        if let Some(t) = local_text { local.set(t); }
        let clip = ClipboardSync::new(Box::new(local.clone()), max_bytes, &mut log);
        Rig { clip, local, log, _dir: dir }
    }
    fn plain(t: Option<&str>) -> Rig { sync(t, 64 * 1024) }

    // --- local to remote

    #[test]
    fn nothing_is_sent_when_the_clipboard_has_not_changed() {
        let mut r = plain(Some("unchanged"));
        assert_eq!(r.clip.poll(&mut r.log), None);
    }

    #[test]
    fn whatever_was_already_on_the_clipboard_is_not_blasted_at_connect() {
        let mut r = plain(Some("copied before connecting"));
        assert_eq!(r.clip.poll(&mut r.log), None);
    }

    #[test]
    fn a_new_local_copy_is_sent() {
        let mut r = plain(Some("old"));
        r.local.set("new");
        assert_eq!(r.clip.poll(&mut r.log), Some("new".to_string()));
    }

    #[test]
    fn reading_the_clipboard_to_type_it_does_not_hide_a_change_from_poll() {
        let mut r = plain(Some("old"));
        r.local.set("new");
        assert_eq!(r.clip.read_local(), Some("new".to_string()));
        assert_eq!(r.clip.poll(&mut r.log), Some("new".to_string()));
    }

    #[test]
    fn line_endings_are_normalised_to_bare_linefeeds() {
        let mut r = plain(None);
        r.local.set("one\r\ntwo\rthree");
        assert_eq!(r.clip.poll(&mut r.log), Some("one\ntwo\nthree".to_string()));
    }

    #[test]
    fn characters_outside_latin1_are_replaced_rather_than_crashing() {
        let mut r = plain(None);
        r.local.set("café 你好 \u{1f600}");
        let sent = r.clip.poll(&mut r.log).unwrap();
        assert_eq!(sent, "café ?? ?");
        assert!(sent.chars().all(|c| (c as u32) <= 0xFF));
    }

    #[test]
    fn an_empty_clipboard_is_not_sent() {
        let mut r = plain(Some("something"));
        r.local.set("");
        assert_eq!(r.clip.poll(&mut r.log), None);
        assert!(r.logged().contains("clipboard: not sent (empty)"));
    }

    #[test]
    fn an_enormous_clipboard_is_dropped_rather_than_flooding_the_link() {
        let mut r = sync(None, 32);
        r.local.set(&"x".repeat(100));
        assert_eq!(r.clip.poll(&mut r.log), None);
    }

    #[test]
    fn a_clipboard_at_the_limit_still_goes() {
        let mut r = sync(None, 32);
        r.local.set(&"x".repeat(32));
        assert!(r.clip.poll(&mut r.log).is_some());
    }

    #[test]
    fn the_default_limit_is_256_kib() {
        assert_eq!(MAX_BYTES, 256 * 1024);
    }

    // --- remote to local

    #[test]
    fn text_from_the_remote_reaches_the_local_clipboard() {
        let mut r = plain(None);
        assert!(r.clip.receive("from the remote", &mut r.log));
        assert_eq!(r.local.text().as_deref(), Some("from the remote"));
    }

    #[test]
    fn the_same_remote_text_twice_is_only_applied_once() {
        let mut r = plain(None);
        r.clip.receive("same", &mut r.log);
        assert!(!r.clip.receive("same", &mut r.log));
        assert_eq!(r.local.writes(), vec!["same"]);
    }

    // --- the loop

    #[test]
    fn text_received_from_the_remote_is_not_sent_straight_back() {
        let mut r = plain(Some("original"));
        r.clip.receive("from the remote", &mut r.log);
        assert_eq!(r.clip.poll(&mut r.log), None);
    }

    #[test]
    fn our_own_text_coming_back_is_not_re_applied_locally() {
        let mut r = plain(Some("old"));
        r.local.set("ours");
        assert_eq!(r.clip.poll(&mut r.log), Some("ours".to_string()));
        assert!(!r.clip.receive("ours", &mut r.log));
        assert!(r.local.writes().is_empty());
    }

    #[test]
    fn a_genuine_local_change_after_a_remote_one_still_goes() {
        let mut r = plain(None);
        r.clip.receive("theirs", &mut r.log);
        r.local.set("mine");
        assert_eq!(r.clip.poll(&mut r.log), Some("mine".to_string()));
    }

    #[test]
    fn a_genuine_remote_change_after_a_local_one_still_arrives() {
        let mut r = plain(None);
        r.local.set("mine");
        r.clip.poll(&mut r.log);
        assert!(r.clip.receive("theirs", &mut r.log));
        assert_eq!(r.local.text().as_deref(), Some("theirs"));
    }

    #[test]
    fn a_local_clipboard_that_cannot_be_read_is_tolerated() {
        let mut r = plain(Some("start"));
        r.local.0.borrow_mut().fail_read = true;
        assert_eq!(r.clip.poll(&mut r.log), None);
    }

    #[test]
    fn a_local_clipboard_that_cannot_be_written_is_tolerated() {
        let mut r = plain(None);
        r.local.0.borrow_mut().fail_write = true;
        assert!(!r.clip.receive("text", &mut r.log));
        assert!(r.logged().contains("clipboard: not sent (the local clipboard refused the write)"));
    }

    // --- what gets recorded

    #[test]
    fn whether_the_local_clipboard_is_readable_is_recorded() {
        let r = plain(Some("readable"));
        assert!(r.logged().contains("clipboard: local clipboard is readable"));
        let r = plain(None);
        assert!(r.logged().contains("clipboard: local clipboard is NOT readable"));
    }

    #[test]
    fn sending_is_recorded_by_size() {
        let mut r = plain(Some("old"));
        r.local.set("twelve chars");
        r.clip.poll(&mut r.log);
        assert!(r.logged().contains("clipboard: sent 12 characters to the remote"));
    }

    #[test]
    fn re_copying_the_remotes_own_text_is_recognised_as_an_echo() {
        let mut r = plain(Some("start"));
        r.clip.receive("from the remote", &mut r.log);
        r.local.set("something else");
        r.clip.poll(&mut r.log);
        r.local.set("from the remote");
        assert_eq!(r.clip.poll(&mut r.log), None);
        assert!(r.logged().contains("clipboard: not sent (it is the text the remote just sent)"));
    }

    #[test]
    fn an_oversized_clipboard_says_why_it_was_dropped() {
        let mut r = sync(None, 8);
        r.local.set("far too long to send");
        r.clip.poll(&mut r.log);
        assert!(r.logged().contains("clipboard: not sent (too large (20 characters))"));
    }

    #[test]
    fn receiving_is_recorded_by_size() {
        let mut r = plain(None);
        r.clip.receive("sixteen chars!!!", &mut r.log);
        assert!(r.logged().contains("received 16 characters"));
    }

    #[test]
    fn the_log_never_sees_the_clipboard_contents() {
        let mut r = plain(Some("old"));
        r.local.set("correct-horse-battery-staple");
        r.clip.poll(&mut r.log);
        r.clip.receive("hunter2", &mut r.log);
        let logged = r.logged();
        assert!(logged.contains("sent 28 characters"), "{logged}");
        assert!(logged.contains("received 7 characters"), "{logged}");
        assert!(!logged.contains("correct-horse"));
        assert!(!logged.contains("hunter2"));
    }
}
