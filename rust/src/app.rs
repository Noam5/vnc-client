//! The application flow: a direct attempt for scripting, or the connection
//! dialog until a session succeeds or the person quits. The equivalent of
//! `main`, `_attempt`, `_dialog_loop`, `_tls_policy` and `_screen` in
//! `vnc_client.py`, and of the SDL settings made at the top of that file.

use std::path::PathBuf;

use clap::CommandFactory;
use sdl2::{Sdl, VideoSubsystem};

use crate::cli::{describe_error, resolve_password, split_target, Args, DEFAULT_PORT};
use crate::error::ClientError;
use crate::launcher;
use crate::log::SessionLog;
use crate::net::ConnectParams;
use crate::security::tls::{CertInfo, TlsPolicy, TrustAnswer};
use crate::session::{self, py_repr, Hooks};
use crate::store::Store;
use crate::ui::dialogs::{self, ConnectDialog, Outcome, TrustDialog};
use crate::ui::geometry::{parse_screen, SINGLE};

/// Must match `StartupWMClass` in the desktop entry (see launcher.rs), or
/// the taskbar shows a generic icon for the running window instead of ours.
pub const WM_CLASS: &str = "vnc-client";

/// The session log, in the store's directory.
pub const LOG_NAME: &str = "session.log";

/// SDL settings that must be made before SDL initialises. Set at normal
/// priority, so the same variable in the environment still wins, as with
/// Python's `os.environ.setdefault`.
pub fn set_hints() {
    sdl2::hint::set("SDL_VIDEO_X11_WMCLASS", WM_CLASS);
    // SDL minimizes an exclusive fullscreen window on every focus loss so the
    // desktop video mode can be restored. Ours is desktop fullscreen already,
    // so all that did was send the viewer to the taskbar on each Alt+Tab.
    sdl2::hint::set("SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS", "0");
    // Linear filtering when the desktop is drawn scaled.
    sdl2::hint::set("SDL_RENDER_SCALE_QUALITY", "1");
}

/// Which remote screen is streamed, remembering a choice made explicitly.
///
/// `given` is a choice from the dialog or the command line, or `None` to use
/// whatever was remembered for this host. A single screen is the default and
/// is remembered as nothing at all.
pub fn screen(host: &str, port: u16, given: Option<&str>, store: &Store) -> String {
    if let Some(given) = given {
        store.remember_layout(host, port, if given == SINGLE { None } else { Some(given) });
        return given.to_string();
    }
    // A hand edit gone wrong should cost the correction, not the session.
    parse_screen(store.layout_for(host, port).as_deref().unwrap_or(SINGLE)).unwrap_or_else(|_| SINGLE.to_string())
}

/// How to judge the server's certificate, if it offers VeNCrypt, and a note
/// for the session log when the trusted-certificate file could not be read.
///
/// Explicit flags win. Otherwise a previously trusted fingerprint is pinned,
/// and only an interactive run may ask the person about an unknown one: a
/// scripted invocation should fail with a message rather than open a window.
/// A trusted-certificate file that exists but cannot be read means no pin
/// and no prompt: a pinned certificate must never quietly become a
/// first-time question, so a TLS server is refused with the usual "not
/// trusted" message, while servers without TLS still connect.
pub fn tls_policy(host: &str, port: u16, args: &Args, store: &Store, interactive: bool) -> (TlsPolicy, Option<String>) {
    let fingerprint = args.tls_fingerprint.clone().filter(|f| !f.is_empty());
    let ca_file = args.tls_ca.clone().filter(|f| !f.as_os_str().is_empty());
    if fingerprint.is_some() || ca_file.is_some() || args.tls_insecure {
        return (TlsPolicy { fingerprint, pinned_in: None, ca_file, insecure: args.tls_insecure, interactive: false }, None);
    }
    match store.try_fingerprint_for(host, port) {
        Ok(Some(known)) => (
            TlsPolicy { fingerprint: Some(known), pinned_in: Some(store.known_hosts_file()), ..TlsPolicy::default() },
            None,
        ),
        Ok(None) => (TlsPolicy { interactive, ..TlsPolicy::default() }, None),
        Err(err) => (
            TlsPolicy { fingerprint: None, pinned_in: None, ca_file: None, insecure: false, interactive: false },
            Some(format!(
                "trusted-certificate file {} could not be read: {err}; certificates will not be prompted for",
                store.known_hosts_file().display()
            )),
        ),
    }
}

/// What the trust dialog's outcome means, remembering an `Always`.
pub fn trust_answer(outcome: Outcome, store: &Store, host: &str, port: u16, fingerprint: &str) -> TrustAnswer {
    match outcome {
        Outcome::Always => {
            store.trust(host, port, fingerprint);
            TrustAnswer::Always
        }
        Outcome::Once => TrustAnswer::Once,
        _ => TrustAnswer::Reject,
    }
}

/// Show why connecting failed, with the depth and screen the next attempt
/// would use for this host.
pub fn after_failure(dialog: &mut ConnectDialog, store: &Store, host: &str, port: u16, message: &str) {
    dialog.set_error(message);
    // A depth changed mid-session should be what the dialog shows next.
    dialog.colours = store.depth_for(host, port).unwrap_or(dialog.colours);
    dialog.screen = screen(host, port, None, store);
}

/// What one run of the client needs.
pub struct App<'a> {
    pub sdl: &'a Sdl,
    pub video: &'a VideoSubsystem,
    pub args: &'a Args,
    pub store: &'a Store,
}

impl App<'_> {
    /// Run one session. `None` on success, otherwise a message to show.
    pub fn attempt(
        &self,
        host: &str,
        port: u16,
        password: Option<String>,
        interactive: bool,
        colours: u8,
        screen: Option<String>,
    ) -> Option<String> {
        let mut prompt = |info: &CertInfo| {
            let mut dialog = TrustDialog::new(info.clone(), format!("{host}:{port}"));
            let outcome = dialogs::run(self.sdl, self.video, &mut dialog, "Unrecognised certificate");
            trust_answer(outcome, self.store, host, port, &info.fingerprint)
        };
        self.attempt_with_prompt(host, port, password, interactive, colours, screen, &mut prompt)
    }

    /// [`App::attempt`] with the certificate prompt replaced. Not part of
    /// the API: tests use it to see whether a prompt was asked for.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn attempt_with_prompt(
        &self,
        host: &str,
        port: u16,
        password: Option<String>,
        interactive: bool,
        colours: u8,
        screen: Option<String>,
        prompt: &mut dyn FnMut(&CertInfo) -> TrustAnswer,
    ) -> Option<String> {
        let store = self.store;
        let (tls, note) = tls_policy(host, port, self.args, store, interactive);
        let chosen = self::screen(host, port, screen.as_deref(), store);
        let mut log = SessionLog::new(store.root().join(LOG_NAME));
        log.write(&format!("connecting to {host}:{port} at {colours} bits per pixel"));
        if let Some(note) = note {
            log.write(&note);
        }
        let result = {
            let params = ConnectParams { host: host.to_string(), port, password, tls, bits: colours };
            let mut on_connected = || store.remember(host, port, Some(colours));
            let mut on_colours = |bits: u8| store.remember(host, port, Some(bits));
            let mut on_screen = |choice: &str| {
                self::screen(host, port, Some(choice), store);
            };
            let hooks = Hooks {
                prompt,
                on_connected: &mut on_connected,
                on_colours: &mut on_colours,
                on_screen: &mut on_screen,
            };
            session::run(self.sdl, self.video, params, chosen, &mut log, hooks)
        };
        match result {
            Ok(()) => {
                log.write("session ended");
                None
            }
            Err(err) => {
                if let ClientError::AuthRejected(Some(reason)) = &err {
                    // Already one capped line; escaped so it reads as one.
                    log.write(&format!("the server gave a reason: {}", py_repr(reason)));
                }
                let message = describe_error(&err, host, port);
                log.write(&format!("failed: {message}"));
                Some(message)
            }
        }
    }

    /// Ask for connection details, and keep asking if connecting fails.
    pub fn dialog_loop(&self, host: String, port: u16, password: String) -> i32 {
        let mut dialog = ConnectDialog::new(self.store, host, port, password, self.args.remote_screen.clone());
        loop {
            if dialogs::run(self.sdl, self.video, &mut dialog, "Connect to VNC") == Outcome::Quit {
                return 0;
            }
            let (host, port, password) = dialog.credentials();
            let (colours, screen) = (dialog.colours, dialog.screen.clone());
            match self.attempt(&host, port, password, true, colours, Some(screen)) {
                None => return 0,
                Some(problem) => after_failure(&mut dialog, self.store, &host, port, &problem),
            }
        }
    }
}

/// `--install` / `--uninstall`: report lines to stdout, an error to stderr.
fn run_launcher(args: &Args) -> i32 {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let result = if args.uninstall {
        launcher::uninstall(args.prefix.clone(), &home)
    } else {
        std::env::current_exe()
            .map_err(|e| format!("cannot find this program's own path: {e}"))
            .and_then(|exe| launcher::install(args.prefix.clone(), &home, &exe))
    };
    match result {
        Ok(lines) => {
            for line in lines {
                println!("{line}");
            }
            0
        }
        Err(err) => {
            eprintln!("vnc-client: {err}");
            1
        }
    }
}

/// Run the client; the process exit status. The caller releases the
/// desktop's shortcuts before and after.
pub fn main(args: Args) -> i32 {
    if args.install || args.uninstall {
        return run_launcher(&args);
    }

    let (host, port) = match args.host.as_deref().filter(|h| !h.is_empty()) {
        Some(target) => match split_target(target, args.port) {
            Ok(target) => target,
            Err(message) => {
                // A usage error, reported like clap's own.
                let err = Args::command().error(clap::error::ErrorKind::ValueValidation, message);
                let _ = err.print();
                return err.exit_code();
            }
        },
        None => (String::new(), args.port.filter(|&p| p != 0).unwrap_or(DEFAULT_PORT)),
    };
    let password = resolve_password(args.password.clone(), &|name| std::env::var(name).ok());
    let store = Store::new(None);

    set_hints();
    // One SDL context and video subsystem for the whole run. Each dialog and
    // session makes, and drops, its own event pump: SDL allows one at a time.
    let (sdl, video) = match sdl2::init().and_then(|sdl| sdl.video().map(|video| (sdl, video))) {
        Ok(pair) => pair,
        Err(err) => {
            eprintln!("vnc-client: cannot start SDL video: {err}");
            return 1;
        }
    };
    let app = App { sdl: &sdl, video: &video, args: &args, store: &store };

    if !host.is_empty() && password.is_some() {
        // Scripted: no dialog, and no certificate prompt either.
        if let Some(problem) = app.attempt(&host, port, password, false, args.colours, args.remote_screen.clone()) {
            eprintln!("{problem}");
            return 1;
        }
        return 0;
    }
    app.dialog_loop(host, port, password.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::tls::CertInfo;
    use crate::ui::geometry::{LEFT, RIGHT, SINGLE};
    use clap::Parser;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const FP_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const FP_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Dir {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let p = std::env::temp_dir().join(format!("vnc-app-test-{}-{}", std::process::id(), n));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Dir(p)
        }
        fn store(&self) -> Store {
            Store::new(Some(self.0.clone()))
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn args(extra: &[&str]) -> Args {
        Args::try_parse_from(std::iter::once("vnc-client").chain(extra.iter().copied())).unwrap()
    }

    // --- SDL settings (tests/test_sdl_hints.py)

    #[test]
    fn set_hints_name_the_window_class_and_keep_fullscreen_on_focus_loss() {
        // pygame's FULLSCREEN is SDL's exclusive fullscreen, which SDL
        // minimizes on every focus loss by default; ours is desktop
        // fullscreen, so that only sent the viewer to the taskbar.
        set_hints();
        assert_eq!(sdl2::hint::get("SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS").as_deref(), Some("0"));
        assert_eq!(sdl2::hint::get("SDL_VIDEO_X11_WMCLASS").as_deref(), Some(WM_CLASS));
        assert_eq!(sdl2::hint::get("SDL_RENDER_SCALE_QUALITY").as_deref(), Some("1"));
        assert_eq!(WM_CLASS, "vnc-client");
    }

    // --- which remote screen is streamed (tests/test_cli.py)

    #[test]
    fn a_screen_chosen_once_is_remembered_for_that_host() {
        let d = Dir::new();
        let store = d.store();
        assert_eq!(screen("h", 5900, Some(LEFT), &store), LEFT);
        assert_eq!(screen("h", 5900, None, &store), LEFT);
        assert_eq!(screen("other", 5900, None, &store), SINGLE);
    }

    #[test]
    fn choosing_single_forgets_a_remembered_screen() {
        let d = Dir::new();
        let store = d.store();
        screen("h", 5900, Some(RIGHT), &store);
        assert_eq!(screen("h", 5900, Some(SINGLE), &store), SINGLE);
        assert_eq!(store.layout_for("h", 5900), None);
    }

    #[test]
    fn a_corrupt_remembered_screen_is_ignored() {
        let d = Dir::new();
        let store = d.store();
        store.remember_layout("h", 5900, Some("garbage"));
        assert_eq!(screen("h", 5900, None, &store), SINGLE);
    }

    // --- the TLS policy (_tls_policy)

    #[test]
    fn explicit_tls_flags_win_over_a_stored_fingerprint() {
        let d = Dir::new();
        let store = d.store();
        store.trust("h", 5900, FP_A);
        let p = tls_policy("h", 5900, &args(&["h", "--tls-fingerprint", FP_B]), &store, true).0;
        assert_eq!(p.fingerprint.as_deref(), Some(FP_B));
        assert!(!p.interactive && !p.insecure && p.ca_file.is_none());

        let p = tls_policy("h", 5900, &args(&["h", "--tls-ca", "/ca.pem"]), &store, true).0;
        assert_eq!(p.ca_file, Some(PathBuf::from("/ca.pem")));
        assert!(p.fingerprint.is_none() && !p.interactive);

        let p = tls_policy("h", 5900, &args(&["h", "--tls-insecure"]), &store, true).0;
        assert!(p.insecure && p.fingerprint.is_none() && !p.interactive);
    }

    #[test]
    fn a_stored_fingerprint_is_pinned_and_never_prompted() {
        let d = Dir::new();
        let store = d.store();
        store.trust("h", 5900, FP_A);
        let p = tls_policy("h", 5900, &args(&["h"]), &store, true).0;
        assert_eq!(p.fingerprint.as_deref(), Some(FP_A));
        assert!(!p.interactive && !p.insecure && p.ca_file.is_none());
    }

    #[test]
    fn a_stored_fingerprint_names_the_file_it_came_from_and_a_flag_does_not() {
        let d = Dir::new();
        let store = d.store();
        store.trust("h", 5900, FP_A);
        let p = tls_policy("h", 5900, &args(&["h"]), &store, true).0;
        assert_eq!(p.pinned_in, Some(store.known_hosts_file()));
        let p = tls_policy("h", 5900, &args(&["h", "--tls-fingerprint", FP_B]), &store, true).0;
        assert_eq!(p.pinned_in, None);
        let p = tls_policy("h", 5901, &args(&["h"]), &store, true).0;
        assert_eq!(p.pinned_in, None);
    }

    #[test]
    fn only_an_interactive_run_may_ask_about_an_unknown_certificate() {
        let d = Dir::new();
        let store = d.store();
        store.trust("h", 5901, FP_A); // another port is another server
        let p = tls_policy("h", 5900, &args(&["h"]), &store, true).0;
        assert!(p.interactive && p.fingerprint.is_none() && !p.insecure && p.ca_file.is_none());
        let p = tls_policy("h", 5900, &args(&["h"]), &store, false).0;
        assert!(!p.interactive && p.fingerprint.is_none() && !p.insecure && p.ca_file.is_none());
    }

    #[test]
    fn readable_files_leave_no_note() {
        let d = Dir::new();
        let store = d.store();
        assert_eq!(tls_policy("h", 5900, &args(&["h"]), &store, true).1, None);
        store.trust("h", 5900, FP_A);
        assert_eq!(tls_policy("h", 5900, &args(&["h"]), &store, true).1, None);
    }

    #[test]
    fn an_unreadable_trusted_certificate_file_means_no_prompt_and_no_pin() {
        let d = Dir::new();
        let store = d.store();
        let mut bytes = format!("h:5900 sha256:{FP_A}\n").into_bytes();
        bytes.extend_from_slice(b"\xff\n");
        fs::write(store.known_hosts_file(), bytes).unwrap();
        for interactive in [true, false] {
            let (p, note) = tls_policy("h", 5900, &args(&["h"]), &store, interactive);
            assert!(!p.interactive && p.fingerprint.is_none() && p.ca_file.is_none() && !p.insecure, "{p:?}");
            assert_eq!(
                note.as_deref(),
                Some(
                    format!(
                        "trusted-certificate file {} could not be read: stream did not contain valid UTF-8; \
                         certificates will not be prompted for",
                        store.known_hosts_file().display()
                    )
                    .as_str()
                )
            );
        }
        // Explicit flags never consult the file.
        let (p, note) = tls_policy("h", 5900, &args(&["h", "--tls-insecure"]), &store, true);
        assert!(p.insecure && note.is_none());
    }

    // --- the certificate prompt's answer

    fn info() -> CertInfo {
        CertInfo {
            fingerprint: FP_B.to_string(),
            subject: "CN=test".into(),
            issuer: "CN=test".into(),
            self_signed: true,
            not_before: std::time::UNIX_EPOCH,
            not_after: std::time::UNIX_EPOCH,
        }
    }

    #[test]
    fn trusting_always_remembers_the_fingerprint() {
        let d = Dir::new();
        let store = d.store();
        assert_eq!(trust_answer(Outcome::Always, &store, "h", 5900, &info().fingerprint), TrustAnswer::Always);
        assert_eq!(store.fingerprint_for("h", 5900).as_deref(), Some(FP_B));
    }

    #[test]
    fn trusting_once_remembers_nothing() {
        let d = Dir::new();
        let store = d.store();
        assert_eq!(trust_answer(Outcome::Once, &store, "h", 5900, FP_B), TrustAnswer::Once);
        assert_eq!(store.fingerprint_for("h", 5900), None);
    }

    #[test]
    fn any_other_outcome_rejects() {
        let d = Dir::new();
        let store = d.store();
        for outcome in [Outcome::Reject, Outcome::Quit, Outcome::Connect] {
            assert_eq!(trust_answer(outcome, &store, "h", 5900, FP_B), TrustAnswer::Reject);
        }
        assert_eq!(store.fingerprint_for("h", 5900), None);
    }

    // --- the dialog after a failed attempt (_dialog_loop)

    #[test]
    fn a_failure_shows_its_message_and_the_host_s_remembered_settings() {
        let d = Dir::new();
        let store = d.store();
        let mut dialog = ConnectDialog::new(&store, "h".into(), 5900, String::new(), None);
        assert_eq!((dialog.colours, dialog.screen.as_str()), (32, SINGLE));
        // A depth and screen changed mid-session are what the dialog shows next.
        store.remember("h", 5900, Some(16));
        store.remember_layout("h", 5900, Some(LEFT));
        after_failure(&mut dialog, &store, "h", 5900, "Connection refused by h:5900: is a VNC server listening?");
        assert_eq!(dialog.error.as_deref(), Some("Connection refused by h:5900: is a VNC server listening?"));
        assert_eq!((dialog.colours, dialog.screen.as_str()), (16, LEFT));
    }

    #[test]
    fn a_failure_keeps_the_dialog_s_depth_when_none_is_remembered() {
        let d = Dir::new();
        let store = d.store();
        let mut dialog = ConnectDialog::new(&store, "h".into(), 5900, String::new(), None);
        dialog.colours = 8;
        dialog.screen = RIGHT.to_string();
        after_failure(&mut dialog, &store, "new", 5901, "nope");
        assert_eq!(dialog.error.as_deref(), Some("nope"));
        assert_eq!((dialog.colours, dialog.screen.as_str()), (8, SINGLE));
    }
}
