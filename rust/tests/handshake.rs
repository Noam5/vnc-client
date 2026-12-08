//! The RFB handshake against the fake server on a real socket. Ported from
//! tests/test_handshake.py and the handshake parts of tests/test_end_to_end.py.

mod common;

use std::time::{Duration, Instant};

use common::fake_server::{serve, ClientMessage, FakeConfig, Recorder, FAILURE_REASON};
use tokio::net::TcpStream;
use vnc_client::error::ClientError;
use vnc_client::protocol::messages::ENCODINGS;
use vnc_client::protocol::pixel::PixelFormat;
use vnc_client::protocol::ProtocolError;
use vnc_client::security::{handshake, BoxFuture, NoTls, ServerInit, Stream, TlsUpgrade};

/// security.vnc_auth_response("secret", bytes(range(16))).
const SECRET_RESPONSE: [u8; 16] =
    [0xee, 0x22, 0x53, 0x9f, 0x33, 0xa5, 0x98, 0x3e, 0xc1, 0x2f, 0x9c, 0x2e, 0xdb, 0xc9, 0x95, 0xdd];

type Outcome = Result<(Stream, ServerInit), ClientError>;

async fn connect(port: u16) -> Stream {
    Box::new(TcpStream::connect(("127.0.0.1", port)).await.expect("connect"))
}

async fn run_with(config: FakeConfig, password: Option<&str>, bits: u8, tls: &mut dyn TlsUpgrade) -> (Outcome, Recorder) {
    let (port, recorder) = serve(config);
    let stream = connect(port).await;
    let outcome = tokio::time::timeout(Duration::from_secs(10), handshake(stream, "127.0.0.1", password, bits, tls))
        .await
        .expect("handshake hung");
    (outcome, recorder)
}

async fn run(config: FakeConfig, password: Option<&str>) -> (Outcome, Recorder) {
    run_with(config, password, 32, &mut NoTls).await
}

fn secret() -> FakeConfig {
    FakeConfig { password: Some("secret".into()), ..FakeConfig::default() }
}

fn init(outcome: Outcome) -> (Stream, ServerInit) {
    match outcome {
        Ok(done) => done,
        Err(e) => panic!("handshake failed: {e:?}"),
    }
}

fn error(outcome: Outcome) -> ClientError {
    match outcome {
        Ok((_, init)) => panic!("handshake succeeded: {init:?}"),
        Err(e) => e,
    }
}

/// Stands in for VeNCrypt: remembers the host and returns the stream as is.
struct PassThrough {
    hosts: Vec<String>,
    inner: Result<u8, &'static str>,
}

impl TlsUpgrade for PassThrough {
    fn upgrade<'a>(&'a mut self, stream: Stream, host: &'a str) -> BoxFuture<'a, Result<(Stream, u8), ClientError>> {
        self.hosts.push(host.to_string());
        let inner = self.inner;
        Box::pin(async move {
            match inner {
                Ok(auth) => Ok((stream, auth)),
                Err(why) => Err(ClientError::TlsTrust(why.to_string())),
            }
        })
    }
}

// --- tests/test_handshake.py -------------------------------------------------

#[tokio::test]
async fn handshake_completes_and_reads_server_init() {
    let config = FakeConfig { width: 800, height: 600, name: "my-desktop".into(), ..secret() };
    let (outcome, _) = run(config, Some("secret")).await;
    let (_, init) = init(outcome);
    assert_eq!(init, ServerInit { width: 800, height: 600, name: "my-desktop".into() });
}

#[tokio::test]
async fn client_sends_version_auth_choice_and_challenge_response() {
    let (outcome, recorder) = run(secret(), Some("secret")).await;
    let (stream, _) = init(outcome);
    drop(stream);
    let seen = recorder.wait_until(|r| r.client_closed);
    assert_eq!(seen.client_version.as_deref(), Some("RFB 003.008"));
    assert_eq!(seen.security_choice, Some(2));
    assert_eq!(seen.auth_response, Some(SECRET_RESPONSE));
    assert_eq!(seen.auth_ok, Some(true));
    assert_eq!(seen.client_init, Some(1), "ClientInit, shared");
    // Then our own terms, and nothing else: the first update request is the
    // session's job, not the handshake's.
    assert_eq!(
        seen.messages,
        vec![
            ClientMessage::SetPixelFormat(PixelFormat::for_bits(32).unwrap().to_bytes()),
            ClientMessage::SetEncodings(ENCODINGS.to_vec()),
        ]
    );
    assert!(ENCODINGS.contains(&1), "CopyRect");
    assert_eq!(seen.error, None);
}

#[tokio::test]
async fn the_requested_colour_depth_reaches_the_wire() {
    for bits in [32, 16, 8] {
        let (outcome, recorder) = run_with(secret(), Some("secret"), bits, &mut NoTls).await;
        init(outcome);
        let seen = recorder.wait_until(|r| r.encodings().is_some());
        assert_eq!(seen.pixel_formats(), vec![PixelFormat::for_bits(bits).unwrap().to_bytes()], "{bits}");
    }
}

#[tokio::test]
async fn challenge_response_depends_on_the_password() {
    let mut responses = Vec::new();
    for password in ["secret", "another"] {
        let (_, recorder) = run(secret(), Some(password)).await;
        responses.push(recorder.wait_until(|r| r.auth_response.is_some()).auth_response);
    }
    assert_ne!(responses[0], responses[1]);
}

#[tokio::test]
async fn rejected_password_raises_permission_error() {
    let (outcome, _) = run(FakeConfig::default(), Some("wrong")).await;
    match error(outcome) {
        ClientError::AuthRejected(Some(reason)) => assert_eq!(reason, FAILURE_REASON),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_failed_handshake_closes_the_socket() {
    let (outcome, recorder) = run(FakeConfig::default(), Some("wrong")).await;
    assert!(matches!(error(outcome), ClientError::AuthRejected(_)));
    // The server holds its end open; it sees EOF only if the client closed.
    assert!(recorder.wait_until(|r| r.client_closed).client_closed);
}

#[tokio::test]
async fn server_that_is_not_vnc_is_rejected() {
    let config = FakeConfig { greeting: b"SSH-2.0-OpenSSH_9.6\r\n".to_vec(), ..FakeConfig::default() };
    let (outcome, _) = run(config, Some("secret")).await;
    assert!(matches!(error(outcome), ClientError::NotVnc));
}

#[tokio::test]
async fn password_required_when_server_demands_vnc_auth() {
    let (outcome, recorder) = run(FakeConfig::default(), None).await;
    assert!(matches!(error(outcome), ClientError::PasswordRequired));
    assert_eq!(recorder.wait_until(|r| r.client_closed).auth_response, None);
}

#[tokio::test]
async fn server_with_no_auth_needs_no_password() {
    let config = FakeConfig { password: None, ..FakeConfig::default() };
    let (outcome, recorder) = run(config, None).await;
    let (_, init) = init(outcome);
    assert_eq!((init.width, init.height), (320, 240));
    let seen = recorder.wait_until(|r| r.encodings().is_some());
    assert_eq!(seen.security_choice, Some(1));
    assert_eq!(seen.auth_ok, None, "no challenge was sent");
}

#[tokio::test]
async fn server_offering_nothing_we_support_is_reported() {
    let config = FakeConfig { security_types: Some(vec![16, 18]), ..FakeConfig::default() };
    let (outcome, _) = run(config, Some("secret")).await;
    match error(outcome) {
        ClientError::Unsupported(m) => assert!(m.contains("16, 18"), "{m}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn server_refusal_reason_is_surfaced() {
    let config = FakeConfig { refuse: Some("too many connections".into()), ..FakeConfig::default() };
    let (outcome, _) = run(config, Some("secret")).await;
    match error(outcome) {
        ClientError::Unsupported(m) => assert_eq!(m, "server refused the connection: too many connections"),
        other => panic!("{other:?}"),
    }
}

// --- tests/test_end_to_end.py, the handshake parts ---------------------------

#[tokio::test]
async fn session_authenticates_with_the_server() {
    let (outcome, recorder) = run(FakeConfig::default(), Some("testpw")).await;
    init(outcome);
    // The server recomputed the DES challenge response itself and it matched.
    let seen = recorder.wait_until(|r| r.encodings().is_some());
    assert_eq!(seen.client_version.as_deref(), Some("RFB 003.008"));
    assert_eq!(seen.auth_ok, Some(true));
}

#[tokio::test]
async fn wrong_password_is_rejected_by_the_server() {
    let (outcome, recorder) = run(FakeConfig::default(), Some("wrong-password")).await;
    assert!(matches!(error(outcome), ClientError::AuthRejected(_)));
    assert_eq!(recorder.snapshot().auth_ok, Some(false));
}

#[tokio::test]
async fn wrong_password_without_reason_fails_within_3s() {
    // RFB 3.8 says a reason follows a failed SecurityResult, but TigerVNC
    // sends none and holds the connection open. Waiting for the reason
    // without a bound would hang instead of reporting the bad password.
    let config = FakeConfig { send_failure_reason: false, ..FakeConfig::default() };
    let started = Instant::now();
    let (outcome, recorder) = run(config, Some("wrong-password")).await;
    let elapsed = started.elapsed();
    assert!(matches!(error(outcome), ClientError::AuthRejected(None)));
    assert!(elapsed < Duration::from_secs(3), "took {elapsed:?}");
    assert_eq!(recorder.snapshot().auth_ok, Some(false));
}

// --- beyond the Python tests -------------------------------------------------

#[tokio::test]
async fn huge_desktop_name_is_rejected() {
    // A 2 GiB name would be allocated, then waited for forever: the server
    // sends no name bytes at all and keeps the connection open.
    let config = FakeConfig { declared_name_length: Some(0x7fff_ffff), ..FakeConfig::default() };
    let (outcome, _) = run(config, Some("testpw")).await;
    assert!(matches!(error(outcome), ClientError::Protocol(ProtocolError::TooLarge(_))));
}

#[tokio::test]
async fn a_server_that_hangs_up_mid_handshake_is_a_closed_connection() {
    let config = FakeConfig { close_after_greeting: true, ..FakeConfig::default() };
    let (outcome, _) = run(config, Some("testpw")).await;
    assert!(matches!(error(outcome), ClientError::ConnectionClosed));
}

#[tokio::test]
async fn vencrypt_goes_through_the_tls_upgrade_and_runs_its_inner_auth() {
    let config = FakeConfig { security_types: Some(vec![2, 19]), ..FakeConfig::default() };
    let mut tls = PassThrough { hosts: Vec::new(), inner: Ok(2) };
    let (outcome, recorder) = run_with(config, Some("testpw"), 32, &mut tls).await;
    init(outcome);
    assert_eq!(tls.hosts, vec!["127.0.0.1".to_string()]);
    let seen = recorder.wait_until(|r| r.encodings().is_some());
    assert_eq!(seen.security_choice, Some(19));
    assert_eq!(seen.auth_ok, Some(true), "VNC auth must run inside the tunnel");
}

#[tokio::test]
async fn vencrypt_without_tls_support_is_unsupported() {
    let config = FakeConfig { security_types: Some(vec![19]), ..FakeConfig::default() };
    let (outcome, recorder) = run(config, Some("testpw")).await;
    match error(outcome) {
        ClientError::Unsupported(m) => assert_eq!(m, "TLS is not available"),
        other => panic!("{other:?}"),
    }
    assert_eq!(recorder.wait_until(|r| r.security_choice.is_some()).security_choice, Some(19));
}

#[tokio::test]
async fn a_rejected_tls_upgrade_never_sends_the_password() {
    let config = FakeConfig { security_types: Some(vec![19]), ..FakeConfig::default() };
    let mut tls = PassThrough { hosts: Vec::new(), inner: Err("certificate declined") };
    let (outcome, recorder) = run_with(config, Some("testpw"), 32, &mut tls).await;
    assert!(matches!(error(outcome), ClientError::TlsTrust(m) if m == "certificate declined"));
    assert_eq!(recorder.wait_until(|r| r.client_closed).auth_response, None);
}

#[tokio::test]
async fn an_unsupported_colour_depth_is_refused() {
    let (outcome, _) = run_with(FakeConfig::default(), Some("testpw"), 24, &mut NoTls).await;
    assert!(matches!(error(outcome), ClientError::Unsupported(m) if m.contains("24")));
}

// --- fix round 1 -------------------------------------------------------------

const NOT_LATIN1: &str = "the password contains characters VNC authentication cannot send (only Latin-1 is possible)";

#[tokio::test]
async fn a_password_vnc_auth_cannot_send_is_refused_before_the_challenge() {
    // "пароль" would otherwise silently become "??????".
    for password in ["\u{43f}\u{430}\u{440}\u{43e}\u{43b}\u{44c}", "testpwxx\u{100}"] {
        let (outcome, recorder) = run(FakeConfig::default(), Some(password)).await;
        match error(outcome) {
            ClientError::Unsupported(m) => assert_eq!(m, NOT_LATIN1),
            other => panic!("{password}: {other:?}"),
        }
        let seen = recorder.wait_until(|r| r.client_closed);
        assert_eq!(seen.security_choice, Some(2));
        assert_eq!(seen.auth_response, None, "{password}: nothing derived from it was sent");
    }
}

#[tokio::test]
async fn any_password_connects_to_a_server_without_auth() {
    let config = FakeConfig { password: None, ..FakeConfig::default() };
    let (outcome, _) = run(config, Some("\u{43f}\u{430}\u{440}\u{43e}\u{43b}\u{44c}")).await;
    init(outcome);
}

#[tokio::test]
async fn a_short_rfb_version_line_is_unrecognised() {
    let config = FakeConfig { greeting: b"RFB 3.8\n".to_vec(), ..FakeConfig::default() };
    let (outcome, _) = run(config, Some("testpw")).await;
    match error(outcome) {
        ClientError::Unsupported(m) => assert!(m.starts_with("unrecognised RFB version") && m.contains("RFB 3.8"), "{m}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_short_line_that_is_not_rfb_is_not_vnc() {
    let config = FakeConfig { greeting: b"HELLO\n".to_vec(), ..FakeConfig::default() };
    let (outcome, _) = run(config, Some("testpw")).await;
    assert!(matches!(error(outcome), ClientError::NotVnc));
}

#[tokio::test]
async fn an_empty_failure_reason_is_no_reason() {
    let config = FakeConfig { failure_reason: String::new(), ..FakeConfig::default() };
    let (outcome, _) = run(config, Some("wrong")).await;
    assert!(matches!(error(outcome), ClientError::AuthRejected(None)));
}

#[tokio::test]
async fn an_oversized_failure_reason_is_no_reason() {
    // The server declares 2 GiB and sends nothing: the client must neither
    // allocate it nor wait out the 2-second window for it.
    let config = FakeConfig { declared_failure_reason_length: Some(0x7fff_ffff), ..FakeConfig::default() };
    let started = Instant::now();
    let (outcome, _) = run(config, Some("wrong")).await;
    let elapsed = started.elapsed();
    assert!(matches!(error(outcome), ClientError::AuthRejected(None)));
    assert!(elapsed < Duration::from_secs(1), "took {elapsed:?}");
}

// --- server-supplied text is cut to one line of at most 1024 characters ------

#[tokio::test]
async fn a_refusal_reason_is_cut_to_its_first_line() {
    let config = FakeConfig { refuse: Some("too many connections\r\nfrom 10.0.0.9".into()), ..FakeConfig::default() };
    let (outcome, _) = run(config, Some("secret")).await;
    match error(outcome) {
        ClientError::Unsupported(m) => assert_eq!(m, "server refused the connection: too many connections"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_long_refusal_reason_is_cut_to_1024_characters() {
    let config = FakeConfig { refuse: Some("é".repeat(5000)), ..FakeConfig::default() };
    let (outcome, _) = run(config, Some("secret")).await;
    match error(outcome) {
        ClientError::Unsupported(m) => {
            assert_eq!(m, format!("server refused the connection: {}", "é".repeat(1024)))
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_failure_reason_is_cut_to_its_first_line_and_1024_characters() {
    let config = FakeConfig { failure_reason: format!("{}\nsecond line", "x".repeat(3000)), ..FakeConfig::default() };
    let (outcome, _) = run(config, Some("wrong")).await;
    match error(outcome) {
        ClientError::AuthRejected(Some(reason)) => assert_eq!(reason, "x".repeat(1024)),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_failure_reason_with_an_empty_first_line_is_no_reason() {
    let config = FakeConfig { failure_reason: "\nhidden below".into(), ..FakeConfig::default() };
    let (outcome, _) = run(config, Some("wrong")).await;
    assert!(matches!(error(outcome), ClientError::AuthRejected(None)));
}
