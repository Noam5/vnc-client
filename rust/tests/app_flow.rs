//! One connection attempt as the application makes it (`_attempt` in
//! vnc_client.py): what it says, what it logs and what it remembers. Only
//! attempts that end before a window opens are run here, so the desktop's
//! real shortcut service is never touched. SDL runs on the dummy video
//! driver and may be initialised on one thread at a time: `#[serial]`.

use std::fs;
use std::path::PathBuf;

mod common;

use clap::Parser;
use common::fake_server::{serve, CertKey, FakeConfig, PASSWORD};
use serial_test::serial;
use vnc_client::app::{App, LOG_NAME};
use vnc_client::cli::Args;
use vnc_client::security::tls::{CertInfo, TrustAnswer};
use vnc_client::store::Store;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let p = std::env::temp_dir().join(format!("vnc-app-flow-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Dir(p)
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

/// The log's messages without their `[HH:MM:SS] ` stamps.
fn logged(store: &Store) -> Vec<String> {
    fs::read_to_string(store.root().join(LOG_NAME))
        .unwrap()
        .lines()
        .map(|l| l.split_once("] ").map_or(l, |(_, m)| m).to_string())
        .collect()
}

fn with_app<T>(args: &Args, store: &Store, f: impl FnOnce(&App) -> T) -> T {
    sdl2::hint::set("SDL_VIDEODRIVER", "dummy");
    let sdl = sdl2::init().expect("SDL init");
    let video = sdl.video().expect("video subsystem");
    let app = App { sdl: &sdl, video: &video, args, store };
    f(&app)
}

#[test]
#[serial]
fn a_refused_attempt_is_described_logged_and_not_remembered() {
    let dir = Dir::new("refused");
    let store = Store::new(Some(dir.0.clone()));
    let args = args(&["127.0.0.1:1"]);
    // Port 1 refuses immediately.
    let message = with_app(&args, &store, |app| app.attempt("127.0.0.1", 1, Some("x".into()), false, 16, None));
    let expected = "Connection refused by 127.0.0.1:1: is a VNC server listening?";
    assert_eq!(message.as_deref(), Some(expected));
    assert_eq!(
        logged(&store),
        vec!["connecting to 127.0.0.1:1 at 16 bits per pixel".to_string(), format!("failed: {expected}")]
    );
    assert!(store.recent().is_empty(), "a host that never answered is not remembered");
}

#[test]
#[serial]
fn an_attempt_remembers_an_explicit_screen_choice() {
    let dir = Dir::new("screen");
    let store = Store::new(Some(dir.0.clone()));
    let args = args(&[]);
    with_app(&args, &store, |app| app.attempt("127.0.0.1", 1, None, true, 32, Some("left".into())));
    assert_eq!(store.layout_for("127.0.0.1", 1).as_deref(), Some("left"));
}

/// A trust file with a byte that is not UTF-8: it exists, but what it
/// trusts cannot be known.
fn unreadable_known_hosts(store: &Store, port: u16) {
    let mut bytes = format!("127.0.0.1:{port} sha256:").into_bytes();
    bytes.extend_from_slice(b"\xff\n");
    fs::write(store.known_hosts_file(), bytes).unwrap();
}

fn unreadable_note(store: &Store) -> String {
    format!(
        "trusted-certificate file {} could not be read: stream did not contain valid UTF-8; certificates will \
         not be prompted for",
        store.known_hosts_file().display()
    )
}

#[test]
#[serial]
fn an_unreadable_trust_file_never_prompts_about_a_tls_certificate() {
    let dir = Dir::new("known-hosts-tls");
    let store = Store::new(Some(dir.0.clone()));
    let cert = CertKey::self_signed(&["test-vnc-server", "localhost"]);
    let (port, _recorder) = serve(FakeConfig { vencrypt: Some(cert.clone()), ..FakeConfig::default() });
    unreadable_known_hosts(&store, port);
    let args = args(&[]);
    let mut prompted = 0;
    let mut prompt = |_: &CertInfo| {
        prompted += 1;
        TrustAnswer::Always
    };
    // Interactive, as from the dialog: still no prompt.
    let message = with_app(&args, &store, |app| {
        app.attempt_with_prompt("127.0.0.1", port, Some(PASSWORD.into()), true, 32, None, &mut prompt)
    });
    assert_eq!(prompted, 0, "the prompt hook was called");
    let fp = cert.fingerprint();
    let expected = format!(
        "TLS to 127.0.0.1:{port} not established: the server's TLS certificate is not trusted (SHA-256 {fp}). Pin \
         it with --tls-fingerprint {fp}, validate it with --tls-ca <file>, or accept any certificate with \
         --tls-insecure."
    );
    assert_eq!(message.as_deref(), Some(expected.as_str()));
    assert_eq!(
        logged(&store),
        vec![
            format!("connecting to 127.0.0.1:{port} at 32 bits per pixel"),
            unreadable_note(&store),
            format!("failed: {expected}"),
        ]
    );
}

#[test]
#[serial]
fn an_unreadable_trust_file_does_not_stop_a_server_without_tls() {
    let dir = Dir::new("known-hosts-plain");
    let store = Store::new(Some(dir.0.clone()));
    let (port, _recorder) = serve(FakeConfig::default());
    unreadable_known_hosts(&store, port);
    let args = args(&[]);
    // A wrong password ends the attempt at authentication, before any window
    // opens: the connection got past the TLS policy to the server.
    let message =
        with_app(&args, &store, |app| app.attempt("127.0.0.1", port, Some("wrong".into()), true, 32, None));
    let expected = format!("Authentication rejected by 127.0.0.1:{port}: check the password.");
    assert_eq!(message.as_deref(), Some(expected.as_str()));
    let log = logged(&store);
    assert_eq!(log[..2], [format!("connecting to 127.0.0.1:{port} at 32 bits per pixel"), unreadable_note(&store)]);
    assert_eq!(log.last(), Some(&format!("failed: {expected}")));
}

/// A server whose certificate was trusted before, and which now offers only
/// plain VNC authentication, is refused before the password goes out.
#[test]
#[serial]
fn a_trusted_server_that_stops_offering_tls_never_gets_the_password() {
    let dir = Dir::new("downgrade");
    let store = Store::new(Some(dir.0.clone()));
    let cert = CertKey::self_signed(&["test-vnc-server"]);
    let (port, recorder) = serve(FakeConfig::default());
    store.trust("127.0.0.1", port, &cert.fingerprint());
    let args = args(&[]);
    // A wrong password: should it be sent, the attempt still ends before a
    // window opens, as a rejected password.
    let message =
        with_app(&args, &store, |app| app.attempt("127.0.0.1", port, Some("wrong".into()), true, 32, None));
    let expected = format!(
        "TLS to 127.0.0.1:{port} not established: the server no longer offers encryption (VeNCrypt); refusing to \
         send the password unencrypted. If the server was reconfigured on purpose, remove its line from {}.",
        store.known_hosts_file().display()
    );
    assert_eq!(message.as_deref(), Some(expected.as_str()));
    let seen = recorder.wait_until(|r| r.client_closed || r.error.is_some());
    assert_eq!(seen.auth_response, None, "the password reached the server");
    assert_eq!(logged(&store).last(), Some(&format!("failed: {expected}")));
}

/// With nothing trusted and no TLS option, a server without TLS is used as before.
#[test]
#[serial]
fn an_untrusted_server_without_tls_still_gets_the_password() {
    let dir = Dir::new("no-pin");
    let store = Store::new(Some(dir.0.clone()));
    let (port, recorder) = serve(FakeConfig::default());
    let args = args(&[]);
    let message =
        with_app(&args, &store, |app| app.attempt("127.0.0.1", port, Some("wrong".into()), true, 32, None));
    let expected = format!("Authentication rejected by 127.0.0.1:{port}: check the password.");
    assert_eq!(message.as_deref(), Some(expected.as_str()));
    assert_eq!(recorder.snapshot().auth_ok, Some(false));
}

/// describe_error says only "check the password"; what the server said is
/// kept in the session log, on one line and escaped.
#[test]
#[serial]
fn a_rejected_password_logs_the_servers_reason() {
    let dir = Dir::new("auth-reason");
    let store = Store::new(Some(dir.0.clone()));
    let config = FakeConfig { failure_reason: "too many \"attempts\"\tslow down\nsecond line".into(), ..FakeConfig::default() };
    let (port, _recorder) = serve(config);
    let args = args(&[]);
    let message =
        with_app(&args, &store, |app| app.attempt("127.0.0.1", port, Some("wrong".into()), false, 32, None));
    let expected = format!("Authentication rejected by 127.0.0.1:{port}: check the password.");
    assert_eq!(message.as_deref(), Some(expected.as_str()));
    let log = logged(&store);
    assert_eq!(
        log[log.len() - 2..],
        [r#"the server gave a reason: 'too many "attempts"\tslow down'"#.to_string(), format!("failed: {expected}")]
    );
}
