//! Persuading the desktop to let its own keyboard shortcuts through.
//!
//! A core X keyboard grab is not enough on KDE and is actively harmful: KWin
//! registers its global shortcuts through XInput2, so Alt+Tab still reaches
//! KWin and switches windows locally as well as reaching us. Asking
//! kglobalaccel to block its shortcuts prevents that.
//!
//! The block is desktop-wide and not reference-counted, so a process that dies
//! while holding it leaves the user with no shortcuts. Release is therefore
//! unconditional, done at startup and exit, and wired to panics and signals
//! (see [`install_crash_guards`]).

use std::sync::mpsc;
use std::time::Duration;

pub const DBUS_DEST: &str = "org.kde.kglobalaccel";
pub const DBUS_PATH: &str = "/kglobalaccel";
pub const DBUS_INTERFACE: &str = "org.kde.KGlobalAccel";
pub const DBUS_METHOD: &str = "blockGlobalShortcuts";
const TIMEOUT: Duration = Duration::from_secs(5);

/// Performs the desktop call; returns true only when it succeeded.
pub trait ShortcutBlocker {
    fn call(&mut self, blocked: bool) -> bool;
}

/// Calls kglobalaccel over the session bus. zbus 4.4 has no method timeout, so
/// connect and call run on a short-lived thread that is abandoned after 5 s.
pub struct DbusBlocker;

impl ShortcutBlocker for DbusBlocker {
    fn call(&mut self, blocked: bool) -> bool {
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("dbus-block".into())
            .spawn(move || {
                let ok = (|| -> zbus::Result<()> {
                    let conn = zbus::blocking::Connection::session()?;
                    conn.call_method(
                        Some(DBUS_DEST),
                        DBUS_PATH,
                        Some(DBUS_INTERFACE),
                        DBUS_METHOD,
                        &(blocked,),
                    )?;
                    Ok(())
                })()
                .is_ok();
                let _ = tx.send(ok);
            });
        if spawned.is_err() {
            return false;
        }
        rx.recv_timeout(TIMEOUT).unwrap_or(false)
    }
}

/// The desktop's own shortcuts, which can be handed to the remote.
pub struct GlobalShortcuts {
    blocker: Box<dyn ShortcutBlocker>,
    blocked: bool,
}

impl GlobalShortcuts {
    pub fn new(b: Box<dyn ShortcutBlocker>) -> Self {
        Self { blocker: b, blocked: false }
    }

    pub fn blocked(&self) -> bool {
        self.blocked
    }

    /// Block or unblock; returns whether they are blocked now.
    pub fn set_blocked(&mut self, blocked: bool) -> bool {
        if blocked == self.blocked {
            return self.blocked;
        }
        if self.blocker.call(blocked) {
            self.blocked = blocked;
        }
        self.blocked
    }

    /// Hand shortcuts back whatever we believe the state to be.
    pub fn release(&mut self) {
        self.blocker.call(false);
        self.blocked = false;
    }
}

/// Gives the keyboard to the remote by the best available means. Blocking the
/// desktop shortcuts is preferred; a grab is only the fallback, never combined.
pub struct KeyboardHandover {
    shortcuts: GlobalShortcuts,
    grab: Box<dyn FnMut(bool) -> bool>,
}

impl KeyboardHandover {
    pub fn new(shortcuts: GlobalShortcuts, grab: Box<dyn FnMut(bool) -> bool>) -> Self {
        Self { shortcuts, grab }
    }

    /// Deliberately differs from the Python `KeyboardHandover.__call__`, whose
    /// `set_blocked(False) == False` short-circuit left a fallback grab stuck
    /// on: here `apply(false)` always drops both the block and the grab.
    pub fn apply(&mut self, wanted: bool) -> bool {
        if !wanted {
            self.shortcuts.set_blocked(false);
            (self.grab)(false);
            return false;
        }
        if self.shortcuts.set_blocked(true) {
            // Make sure no stale fallback grab coexists with the block.
            (self.grab)(false);
            return true;
        }
        // A timed-out call may still land late; undo it as best we can. A
        // block landing after this release is still possible with a hung
        // D-Bus and is bounded by the next release.
        self.shortcuts.release();
        (self.grab)(true)
    }

    /// Hand everything back, unconditionally.
    pub fn release(&mut self) {
        self.shortcuts.release();
        (self.grab)(false);
    }
}

/// Whether the local keyboard is handed over to the remote session.
pub struct KeyboardGrab {
    apply: Box<dyn FnMut(bool) -> bool>,
    fullscreen: bool,
    focused: bool,
    override_: Option<bool>,
    active: bool,
    applied: Option<bool>,
}

impl KeyboardGrab {
    pub fn new(apply: Box<dyn FnMut(bool) -> bool>) -> Self {
        Self {
            apply,
            fullscreen: false,
            focused: true,
            override_: None,
            active: false,
            applied: None,
        }
    }

    fn policy(&self) -> bool {
        self.override_.unwrap_or(self.fullscreen)
    }

    pub fn wanted(&self) -> bool {
        self.focused && self.policy()
    }

    /// What the grab actually is, which a refused grab makes differ from `wanted`.
    pub fn active(&self) -> bool {
        self.active
    }

    pub fn set_fullscreen(&mut self, value: bool) {
        if value != self.fullscreen {
            self.fullscreen = value;
            self.override_ = None;
            self.sync();
        }
    }

    pub fn set_focused(&mut self, value: bool) {
        if value != self.focused {
            self.focused = value;
            self.sync();
        }
    }

    pub fn toggle(&mut self) {
        self.override_ = Some(!self.policy());
        self.sync();
    }

    fn sync(&mut self) {
        let wanted = self.wanted();
        if self.applied == Some(wanted) {
            return;
        }
        self.applied = Some(wanted);
        self.active = (self.apply)(wanted);
    }
}

/// Unconditionally unblock the desktop's shortcuts with one fresh D-Bus call.
/// Never panics and takes at most about 5 s; safe from a panic hook or signal
/// thread.
pub fn release_all() {
    let _ = std::panic::catch_unwind(release_all_inner);
}

/// Debug-only test hook: append one line to the test log.
#[cfg(debug_assertions)]
pub fn test_log_line(path: impl AsRef<std::path::Path>, line: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

fn release_all_inner() {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("VNC_CLIENT_TEST_RELEASE_LOG") {
        test_log_line(&path, "release");
        return;
    }
    DbusBlocker.call(false);
}

/// The signals that end the client with its shortcuts released first, and
/// the exit status for each: 128 plus the signal number, as a shell reports.
const GUARDED_SIGNALS: [(i32, i32); 4] = [
    (signal_hook::consts::SIGHUP, 129),
    (signal_hook::consts::SIGINT, 130),
    (signal_hook::consts::SIGQUIT, 131),
    (signal_hook::consts::SIGTERM, 143),
];

/// Release shortcuts if the process panics or receives SIGHUP, SIGINT,
/// SIGQUIT or SIGTERM.
pub fn install_crash_guards() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        release_all();
        previous(info);
    }));
    let signals = signal_hook::iterator::Signals::new(GUARDED_SIGNALS.map(|(sig, _)| sig));
    let started = signals.map_err(|_| ()).and_then(|mut signals| {
        std::thread::Builder::new()
            .name("signals".into())
            .spawn(move || {
                if let Some(sig) = signals.forever().next() {
                    release_all();
                    let code = GUARDED_SIGNALS.iter().find(|&&(s, _)| s == sig).map_or(128 + sig, |&(_, code)| code);
                    std::process::exit(code);
                }
            })
            .map(|_| ())
            .map_err(|_| ())
    });
    if started.is_err() {
        eprintln!(
            "vnc-client: could not install the signal handler; shortcuts may stay blocked on SIGHUP, SIGINT, SIGQUIT \
             or SIGTERM"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct FakeBlocker {
        calls: Rc<RefCell<Vec<bool>>>,
        succeeds: bool,
    }
    impl ShortcutBlocker for FakeBlocker {
        fn call(&mut self, blocked: bool) -> bool {
            self.calls.borrow_mut().push(blocked);
            self.succeeds
        }
    }

    fn shortcuts(succeeds: bool) -> (GlobalShortcuts, Rc<RefCell<Vec<bool>>>) {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let b = FakeBlocker { calls: calls.clone(), succeeds };
        (GlobalShortcuts::new(Box::new(b)), calls)
    }

    #[test]
    fn blocking_asks_the_desktop_to_stop_handling_shortcuts() {
        let (mut m, calls) = shortcuts(true);
        assert!(m.set_blocked(true));
        assert_eq!(*calls.borrow(), vec![true]);
        assert_eq!(DBUS_METHOD, "blockGlobalShortcuts");
    }

    #[test]
    fn unblocking_hands_them_back() {
        let (mut m, calls) = shortcuts(true);
        m.set_blocked(true);
        assert!(!m.set_blocked(false));
        assert_eq!(*calls.borrow(), vec![true, false]);
    }

    #[test]
    fn blocked_reflects_the_current_state() {
        let (mut m, _) = shortcuts(true);
        assert!(!m.blocked());
        m.set_blocked(true);
        assert!(m.blocked());
    }

    #[test]
    fn repeating_a_request_does_not_repeat_the_call() {
        let (mut m, calls) = shortcuts(true);
        m.set_blocked(true);
        m.set_blocked(true);
        assert_eq!(*calls.borrow(), vec![true]);
    }

    #[test]
    fn a_desktop_that_cannot_block_reports_failure() {
        let (mut m, _) = shortcuts(false);
        assert!(!m.set_blocked(true));
        assert!(!m.blocked());
    }

    #[test]
    fn release_always_sends_an_unblock_even_when_not_blocked() {
        let (mut m, calls) = shortcuts(true);
        m.release();
        assert_eq!(*calls.borrow(), vec![false]);
    }

    #[test]
    fn release_clears_the_blocked_state() {
        let (mut m, _) = shortcuts(true);
        m.set_blocked(true);
        m.release();
        assert!(!m.blocked());
    }

    #[test]
    fn release_is_idempotent() {
        let (mut m, calls) = shortcuts(true);
        m.release();
        m.release();
        assert_eq!(*calls.borrow(), vec![false, false]);
    }

    #[test]
    fn a_failed_release_still_forgets_the_block() {
        let (mut m, _) = shortcuts(false);
        m.blocked = true;
        m.release();
        assert!(!m.blocked());
    }

    #[test]
    fn the_command_targets_kglobalaccel() {
        assert_eq!(DBUS_DEST, "org.kde.kglobalaccel");
        assert_eq!(DBUS_PATH, "/kglobalaccel");
        assert_eq!(DBUS_INTERFACE, "org.kde.KGlobalAccel");
    }

    // --- KeyboardGrab ---

    struct Grabber {
        calls: Rc<RefCell<Vec<bool>>>,
        state: Rc<RefCell<bool>>,
        succeeds: bool,
    }

    fn grab(
        fullscreen: bool,
        focused: bool,
        succeeds: bool,
    ) -> (KeyboardGrab, Rc<RefCell<Vec<bool>>>, Rc<RefCell<bool>>) {
        let g = Grabber {
            calls: Rc::new(RefCell::new(Vec::new())),
            state: Rc::new(RefCell::new(false)),
            succeeds,
        };
        let (calls, state) = (g.calls.clone(), g.state.clone());
        let mut k = KeyboardGrab::new(Box::new(move |wanted| {
            g.calls.borrow_mut().push(wanted);
            *g.state.borrow_mut() = wanted && g.succeeds;
            *g.state.borrow()
        }));
        k.set_focused(focused);
        k.set_fullscreen(fullscreen);
        (k, calls, state)
    }

    #[test]
    fn windowed_mode_leaves_the_keyboard_alone() {
        let (k, _, _) = grab(false, true, true);
        assert!(!k.wanted());
    }

    #[test]
    fn fullscreen_grabs_the_keyboard() {
        let (k, _, _) = grab(true, true, true);
        assert!(k.wanted());
    }

    #[test]
    fn an_unfocused_window_never_grabs() {
        let (k, _, _) = grab(true, false, true);
        assert!(!k.wanted());
    }

    #[test]
    fn losing_focus_releases_the_grab() {
        let (mut k, _, state) = grab(true, true, true);
        assert!(*state.borrow());
        k.set_focused(false);
        assert!(!*state.borrow());
    }

    #[test]
    fn regaining_focus_reapplies_the_grab() {
        let (mut k, _, state) = grab(true, true, true);
        k.set_focused(false);
        k.set_focused(true);
        assert!(*state.borrow());
    }

    #[test]
    fn leaving_fullscreen_releases_the_grab() {
        let (mut k, _, state) = grab(true, true, true);
        k.set_fullscreen(false);
        assert!(!*state.borrow());
    }

    #[test]
    fn the_override_can_grab_in_windowed_mode() {
        let (mut k, _, state) = grab(false, true, true);
        k.toggle();
        assert!(k.wanted());
        assert!(*state.borrow());
    }

    #[test]
    fn the_override_can_release_in_fullscreen() {
        let (mut k, _, state) = grab(true, true, true);
        k.toggle();
        assert!(!k.wanted());
        assert!(!*state.borrow());
    }

    #[test]
    fn toggling_twice_returns_to_the_previous_state() {
        let (mut k, _, _) = grab(true, true, true);
        k.toggle();
        k.toggle();
        assert!(k.wanted());
    }

    #[test]
    fn changing_mode_forgets_the_override() {
        let (mut k, _, _) = grab(false, true, true);
        k.toggle();
        assert!(k.wanted());
        k.set_fullscreen(true);
        k.set_fullscreen(false);
        assert!(!k.wanted());
    }

    #[test]
    fn focus_changes_do_not_forget_the_override() {
        let (mut k, _, _) = grab(false, true, true);
        k.toggle();
        k.set_focused(false);
        k.set_focused(true);
        assert!(k.wanted());
    }

    #[test]
    fn active_reflects_what_actually_happened_not_what_was_asked() {
        let (k, _, _) = grab(true, true, false);
        assert!(k.wanted());
        assert!(!k.active());
    }

    #[test]
    fn active_is_true_once_the_grab_takes() {
        let (k, _, _) = grab(true, true, true);
        assert!(k.active());
    }

    #[test]
    fn redundant_state_changes_do_not_re_apply_the_grab() {
        let (mut k, calls, _) = grab(true, true, true);
        let before = calls.borrow().len();
        k.set_fullscreen(true);
        k.set_focused(true);
        assert_eq!(calls.borrow().len(), before);
    }

    // --- KeyboardHandover ---

    #[allow(clippy::type_complexity)]
    fn handover(
        can_block: bool,
    ) -> (KeyboardHandover, Rc<RefCell<Vec<bool>>>, Rc<RefCell<Vec<bool>>>) {
        let (s, runner) = shortcuts(can_block);
        let grabs = Rc::new(RefCell::new(Vec::new()));
        let g = grabs.clone();
        let h = KeyboardHandover::new(
            s,
            Box::new(move |w| {
                g.borrow_mut().push(w);
                w
            }),
        );
        (h, runner, grabs)
    }

    #[test]
    fn blocking_desktop_shortcuts_is_preferred() {
        let (mut h, runner, _) = handover(true);
        assert!(h.apply(true));
        assert_eq!(*runner.borrow(), vec![true]);
    }

    #[test]
    fn a_keyboard_grab_is_not_taken_when_blocking_works() {
        let (mut h, _, grabs) = handover(true);
        h.apply(true);
        assert!(!grabs.borrow().contains(&true));
    }

    #[test]
    fn a_keyboard_grab_is_the_fallback_elsewhere() {
        let (mut h, _, grabs) = handover(false);
        assert!(h.apply(true));
        assert_eq!(*grabs.borrow(), vec![true]);
    }

    #[test]
    fn the_fallback_reports_what_the_grab_achieved() {
        let (s, _) = shortcuts(false);
        let mut h = KeyboardHandover::new(s, Box::new(|_| false));
        assert!(!h.apply(true));
    }

    #[test]
    fn releasing_both_unblocks_and_ungrabs() {
        let (mut h, runner, grabs) = handover(true);
        h.apply(true);
        h.release();
        assert_eq!(*runner.borrow(), vec![true, false]);
        assert_eq!(*grabs.borrow(), vec![false, false]);
    }

    #[test]
    fn a_fallback_grab_is_dropped_by_apply_false() {
        let (mut h, _, grabs) = handover(false);
        h.apply(true);
        assert!(!h.apply(false));
        assert_eq!(*grabs.borrow(), vec![true, false]);
    }

    #[test]
    fn blocking_works_apply_true_then_false() {
        let (mut h, runner, grabs) = handover(true);
        h.apply(true);
        h.apply(false);
        assert_eq!(*grabs.borrow(), vec![false, false]);
        assert_eq!(*runner.borrow(), vec![true, false]);
    }

    #[test]
    fn a_failed_block_releases_before_taking_the_grab() {
        let (mut h, runner, _) = handover(false);
        h.apply(true);
        assert_eq!(*runner.borrow(), vec![true, false]);
    }

    #[test]
    fn block_and_grab_are_never_both_on() {
        let sequences: [&[bool]; 4] = [
            &[true, false, true],
            &[true, true, false],
            &[false, true, true, false],
            &[true, false, false, true],
        ];
        for can_block in [true, false] {
            for seq in sequences {
                let (s, _) = shortcuts(can_block);
                let grabbed = Rc::new(RefCell::new(false));
                let g = grabbed.clone();
                let mut h = KeyboardHandover::new(
                    s,
                    Box::new(move |w| {
                        *g.borrow_mut() = w;
                        w
                    }),
                );
                for &w in seq {
                    h.apply(w);
                    assert!(!(h.shortcuts.blocked() && *grabbed.borrow()), "{seq:?}");
                }
            }
        }
    }

    #[test]
    fn release_all_logs_in_test_hook() {
        let dir = std::env::temp_dir().join(format!("vnc-rel-{}", std::process::id()));
        std::env::set_var("VNC_CLIENT_TEST_RELEASE_LOG", &dir);
        release_all();
        release_all();
        std::env::remove_var("VNC_CLIENT_TEST_RELEASE_LOG");
        assert_eq!(std::fs::read_to_string(&dir).unwrap(), "release\nrelease\n");
        let _ = std::fs::remove_file(dir);
    }
}
