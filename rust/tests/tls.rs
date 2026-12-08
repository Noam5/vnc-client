//! VeNCrypt X509 over real TLS against the fake server. Ported from the
//! VeNCrypt and trust-prompt cases in tests/test_end_to_end.py.

mod common;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use common::fake_server::{serve, CertKey, ClientMessage, FakeConfig, Recorder, TLS_NONE, TLS_VNC, X509_NONE, X509_VNC};
use tokio::net::TcpStream;
use vnc_client::error::ClientError;
use vnc_client::security::tls::{AskFn, CertInfo, RustlsUpgrade, TlsPolicy, TrustAnswer};
use vnc_client::security::{handshake, ServerInit, Stream};

const PASSWORD: &str = common::fake_server::PASSWORD;

type Outcome = Result<(Stream, ServerInit), ClientError>;

/// One certificate for the whole binary; key generation is not free.
fn certificate() -> &'static CertKey {
    static CERT: OnceLock<CertKey> = OnceLock::new();
    CERT.get_or_init(|| CertKey::self_signed(&["test-vnc-server", "localhost"]))
}

fn vencrypt() -> FakeConfig {
    FakeConfig { vencrypt: Some(certificate().clone()), ..FakeConfig::default() }
}

/// What the prompt was shown, in order.
type Asked = Arc<Mutex<Vec<CertInfo>>>;

/// A prompt that always gives `answer` and remembers what it was shown.
fn prompt(answer: TrustAnswer) -> (AskFn, Asked) {
    let asked = Asked::default();
    let seen = asked.clone();
    let ask: AskFn = Box::new(move |info| {
        seen.lock().unwrap().push(info);
        Box::pin(async move { answer })
    });
    (ask, asked)
}

fn interactive() -> TlsPolicy {
    TlsPolicy { interactive: true, ..TlsPolicy::default() }
}

fn pinned(fingerprint: &str) -> TlsPolicy {
    TlsPolicy { fingerprint: Some(fingerprint.to_string()), interactive: true, ..TlsPolicy::default() }
}

async fn connect_as(config: FakeConfig, host: &str, policy: TlsPolicy, answer: TrustAnswer) -> (Outcome, Recorder, Asked) {
    let (port, recorder) = serve(config);
    let (ask, asked) = prompt(answer);
    let mut upgrade = RustlsUpgrade::new(policy, ask).expect("RustlsUpgrade::new");
    let stream: Stream = Box::new(TcpStream::connect(("127.0.0.1", port)).await.expect("connect"));
    let outcome = tokio::time::timeout(Duration::from_secs(10), handshake(stream, host, Some(PASSWORD), 32, &mut upgrade))
        .await
        .expect("handshake hung");
    (outcome, recorder, asked)
}

async fn connect(config: FakeConfig, policy: TlsPolicy, answer: TrustAnswer) -> (Outcome, Recorder, Asked) {
    connect_as(config, "127.0.0.1", policy, answer).await
}

fn init(outcome: Outcome) -> (Stream, ServerInit) {
    match outcome {
        Ok(done) => done,
        Err(e) => panic!("handshake failed: {e:?}"),
    }
}

fn trust_error(outcome: Outcome) -> String {
    match outcome {
        Err(ClientError::TlsTrust(m)) => m,
        Err(other) => panic!("expected TlsTrust, got {other:?}"),
        Ok((_, init)) => panic!("handshake succeeded: {init:?}"),
    }
}

fn unsupported(outcome: Outcome) -> String {
    match outcome {
        Err(ClientError::Unsupported(m)) => m,
        Err(other) => panic!("expected Unsupported, got {other:?}"),
        Ok((_, init)) => panic!("handshake succeeded: {init:?}"),
    }
}

fn asked_count(asked: &Asked) -> usize {
    asked.lock().unwrap().len()
}

/// A file in the temporary directory, removed when dropped.
struct TempFile(PathBuf);

impl TempFile {
    fn new(tag: &str, contents: &str) -> TempFile {
        let path = std::env::temp_dir().join(format!("vnc-client-tls-{}-{tag}.pem", std::process::id()));
        std::fs::write(&path, contents).unwrap();
        TempFile(path)
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

// --- VeNCrypt X509Vnc over real TLS ---

#[tokio::test]
async fn vencrypt_session_works_end_to_end() {
    let (outcome, recorder, asked) = connect(vencrypt(), pinned(&certificate().fingerprint()), TrustAnswer::Reject).await;
    let (_stream, init) = init(outcome);
    assert_eq!((init.width, init.height, init.name.as_str()), (320, 240, "smoke-desktop"));

    // Everything after the upgrade has to keep working through TLS.
    let seen = recorder.wait_until(|r| r.messages.len() >= 2);
    assert!(seen.tls_established);
    assert_eq!(seen.chosen_subtype, Some(X509_VNC));
    assert_eq!(seen.security_choice, Some(19));
    assert_eq!(seen.auth_ok, Some(true), "VNC auth must run inside the tunnel");
    assert_eq!(seen.client_init, Some(1));
    assert!(matches!(seen.messages[0], ClientMessage::SetPixelFormat(_)));
    assert!(matches!(seen.messages[1], ClientMessage::SetEncodings(_)));
    assert_eq!(asked_count(&asked), 0);
}

#[tokio::test]
async fn pinned_fingerprint_with_colons_and_capitals_is_accepted() {
    let fingerprint = certificate().fingerprint();
    let noisy: Vec<String> = fingerprint.as_bytes().chunks(2).map(|p| String::from_utf8_lossy(p).to_uppercase()).collect();
    let (outcome, _recorder, _asked) = connect(vencrypt(), pinned(&noisy.join(":")), TrustAnswer::Reject).await;
    assert_eq!(init(outcome).1.width, 320);
}

#[tokio::test]
async fn mismatched_fingerprint_aborts_the_connection() {
    let (outcome, recorder, asked) = connect(vencrypt(), pinned(&"11".repeat(32)), TrustAnswer::Once).await;
    assert_eq!(
        trust_error(outcome),
        format!(
            "certificate fingerprint mismatch: expected {}, server presented {}",
            "1".repeat(64),
            certificate().fingerprint()
        )
    );
    // It must fail on the certificate, before ever sending the password.
    let seen = recorder.wait_until(|r| r.client_closed);
    assert!(seen.tls_established);
    assert_eq!(seen.auth_ok, None);
    assert_eq!(asked_count(&asked), 0, "a changed certificate is a mismatch, not a question");
}

#[tokio::test]
async fn no_trust_policy_reports_the_actual_fingerprint() {
    let (outcome, recorder, _asked) = connect(vencrypt(), TlsPolicy::default(), TrustAnswer::Once).await;
    let message = trust_error(outcome);
    assert!(message.contains(&certificate().fingerprint()), "{message}");
    assert!(message.contains("--tls-fingerprint"), "{message}");
    assert_eq!(recorder.wait_until(|r| r.client_closed).auth_ok, None);
}

#[tokio::test]
async fn insecure_connects_without_asking() {
    let policy = TlsPolicy { insecure: true, interactive: true, ..TlsPolicy::default() };
    let (outcome, recorder, asked) = connect(vencrypt(), policy, TrustAnswer::Reject).await;
    init(outcome);
    assert_eq!(recorder.snapshot().auth_ok, Some(true));
    assert_eq!(asked_count(&asked), 0);
}

#[tokio::test]
async fn a_server_without_the_certificates_key_is_refused_even_when_the_fingerprint_matches() {
    // Without a CA file every chain is accepted during the handshake and
    // judged afterwards, but the handshake signature must still be checked:
    // otherwise anyone could replay the pinned (public) certificate.
    let impostor = certificate().with_key_of(&CertKey::self_signed(&["impostor"]));
    let config = FakeConfig { vencrypt: Some(impostor), ..FakeConfig::default() };
    let (outcome, recorder, asked) = connect(config, pinned(&certificate().fingerprint()), TrustAnswer::Once).await;
    let message = trust_error(outcome);
    assert!(message.contains("BadSignature"), "{message}");
    let seen = recorder.wait_until(|r| r.client_closed || r.error.is_some());
    assert!(!seen.tls_established);
    assert_eq!(seen.auth_ok, None);
    assert_eq!(asked_count(&asked), 0);
}

// --- interactive trust decisions over real TLS ---

#[tokio::test]
async fn an_accepted_trust_prompt_lets_the_session_connect() {
    let (outcome, recorder, asked) = connect(vencrypt(), interactive(), TrustAnswer::Once).await;
    assert_eq!(init(outcome).1.width, 320);

    let asked = asked.lock().unwrap();
    assert_eq!(asked.len(), 1, "the prompt must be asked exactly once");
    assert_eq!(asked[0].fingerprint, certificate().fingerprint());
    assert!(asked[0].self_signed);
    assert_eq!(asked[0].subject, "CN=test-vnc-server");
    let seen = recorder.snapshot();
    assert!(seen.tls_established);
    assert_eq!(seen.auth_ok, Some(true));
}

#[tokio::test]
async fn trusting_always_lets_the_session_connect() {
    let (outcome, recorder, asked) = connect(vencrypt(), interactive(), TrustAnswer::Always).await;
    init(outcome);
    assert_eq!(asked_count(&asked), 1);
    assert_eq!(recorder.snapshot().auth_ok, Some(true));
}

#[tokio::test]
async fn a_declined_trust_prompt_stops_before_the_password_is_sent() {
    let (outcome, recorder, asked) = connect(vencrypt(), interactive(), TrustAnswer::Reject).await;
    assert_eq!(trust_error(outcome), "certificate declined");
    assert_eq!(asked_count(&asked), 1);
    let seen = recorder.wait_until(|r| r.client_closed);
    assert!(seen.tls_established);
    assert_eq!(seen.auth_ok, None, "password must not be sent to an untrusted cert");
}

#[tokio::test]
async fn the_prompt_is_never_asked_when_a_fingerprint_is_pinned() {
    for fingerprint in [certificate().fingerprint(), "22".repeat(32)] {
        let (_outcome, _recorder, asked) = connect(vencrypt(), pinned(&fingerprint), TrustAnswer::Once).await;
        assert_eq!(asked_count(&asked), 0, "pinned {fingerprint}");
    }
}

// --- sub-types ---

#[tokio::test]
async fn x509_is_chosen_over_anonymous_tls() {
    let config = FakeConfig { vencrypt_subtypes: vec![TLS_VNC, TLS_NONE, X509_NONE, X509_VNC], ..vencrypt() };
    let (outcome, recorder, _asked) = connect(config, pinned(&certificate().fingerprint()), TrustAnswer::Reject).await;
    init(outcome);
    assert_eq!(recorder.snapshot().chosen_subtype, Some(X509_VNC));
}

#[tokio::test]
async fn x509_none_runs_no_inner_authentication() {
    let config = FakeConfig { vencrypt_subtypes: vec![X509_NONE], ..vencrypt() };
    let (outcome, recorder, _asked) = connect(config, pinned(&certificate().fingerprint()), TrustAnswer::Reject).await;
    init(outcome);
    let seen = recorder.snapshot();
    assert_eq!(seen.chosen_subtype, Some(X509_NONE));
    assert!(seen.tls_established);
    assert_eq!(seen.auth_ok, None, "X509None has no password step");
    assert_eq!(seen.client_init, Some(1));
}

#[tokio::test]
async fn anonymous_only_offers_fail_before_tls() {
    for offer in [vec![TLS_VNC], vec![TLS_NONE], vec![TLS_VNC, TLS_NONE]] {
        let config = FakeConfig { vencrypt_subtypes: offer.clone(), ..vencrypt() };
        let (outcome, recorder, asked) = connect(config, interactive(), TrustAnswer::Once).await;
        assert_eq!(
            unsupported(outcome),
            "server only offers anonymous TLS (TLSVnc/TLSNone), which this client cannot use; \
             configure an X.509 certificate on the server",
            "{offer:?}"
        );
        let seen = recorder.wait_until(|r| r.client_closed);
        assert_eq!(seen.chosen_subtype, None, "{offer:?}: no sub-type may be chosen");
        assert!(!seen.tls_established, "{offer:?}");
        assert_eq!(asked_count(&asked), 0);
    }
}

// --- server names ---

#[tokio::test]
async fn a_host_name_is_sent_as_sni_and_an_ip_address_is_not() {
    let fingerprint = certificate().fingerprint();
    let (outcome, recorder, _asked) = connect_as(vencrypt(), "localhost", pinned(&fingerprint), TrustAnswer::Reject).await;
    init(outcome);
    assert_eq!(recorder.snapshot().sni.as_deref(), Some("localhost"));

    let (outcome, recorder, _asked) = connect(vencrypt(), pinned(&fingerprint), TrustAnswer::Reject).await;
    init(outcome);
    let seen = recorder.snapshot();
    assert!(seen.tls_established);
    assert_eq!(seen.sni, None);
}

// --- a CA file ---

#[tokio::test]
async fn a_ca_that_issued_the_certificate_is_trusted_even_when_the_name_differs() {
    // The certificate names test-vnc-server and localhost, not 127.0.0.1:
    // VNC servers are usually reached by address, so the name is not checked.
    let ca = TempFile::new("issuer", &certificate().cert_pem);
    let policy = TlsPolicy { ca_file: Some(ca.0.clone()), ..TlsPolicy::default() };
    let (outcome, recorder, asked) = connect(vencrypt(), policy, TrustAnswer::Reject).await;
    init(outcome);
    assert_eq!(recorder.snapshot().auth_ok, Some(true));
    assert_eq!(asked_count(&asked), 0);
}

#[tokio::test]
async fn a_ca_that_did_not_issue_the_certificate_fails_the_handshake() {
    let stranger = CertKey::self_signed(&["stranger"]);
    let ca = TempFile::new("stranger", &stranger.cert_pem);
    let policy = TlsPolicy { ca_file: Some(ca.0.clone()), interactive: true, ..TlsPolicy::default() };
    // Connect by a name the certificate does carry, so only the chain is wrong.
    let (outcome, recorder, asked) = connect_as(vencrypt(), "localhost", policy.clone(), TrustAnswer::Once).await;
    let message = trust_error(outcome);
    assert!(message.contains("UnknownIssuer") || message.contains("unknown issuer"), "{message}");
    assert_eq!(asked_count(&asked), 0, "a CA failure is not a question for the user");
    let seen = recorder.wait_until(|r| r.client_closed || r.error.is_some());
    assert!(!seen.tls_established);
    assert_eq!(seen.auth_ok, None);

    // A name mismatch must not hide an untrusted chain.
    let (outcome, _recorder, _asked) = connect(vencrypt(), policy, TrustAnswer::Once).await;
    trust_error(outcome);
}

#[test]
fn an_unreadable_ca_file_fails_before_connecting() {
    let (ask, _asked) = prompt(TrustAnswer::Once);
    let policy = TlsPolicy { ca_file: Some("/nonexistent/vnc-ca.pem".into()), ..TlsPolicy::default() };
    assert!(matches!(RustlsUpgrade::new(policy, ask), Err(ClientError::Unsupported(_))));
}

// --- a server that stops offering VeNCrypt ---

const DOWNGRADE: &str = "the server no longer offers encryption (VeNCrypt); refusing to send the password \
                         unencrypted. If the server was reconfigured on purpose, ";

/// A server that once offered VeNCrypt but now asks for plain VNC auth.
fn downgraded() -> FakeConfig {
    FakeConfig { security_types: Some(vec![2]), ..FakeConfig::default() }
}

/// The handshake was refused before anything after the security types went out.
fn nothing_sent(recorder: &Recorder) {
    let seen = recorder.wait_until(|r| r.client_closed || r.error.is_some());
    assert_eq!(seen.auth_response, None, "the password reached the server");
    assert_eq!(seen.security_choice, None, "a security type was chosen");
}

#[tokio::test]
async fn a_stored_pin_refuses_a_server_that_no_longer_offers_vencrypt() {
    let policy = TlsPolicy {
        fingerprint: Some(certificate().fingerprint()),
        pinned_in: Some("/home/someone/.config/vnc-client/known_hosts".into()),
        interactive: true,
        ..TlsPolicy::default()
    };
    let (outcome, recorder, asked) = connect(downgraded(), policy, TrustAnswer::Once).await;
    assert_eq!(
        trust_error(outcome),
        format!("{DOWNGRADE}remove its line from /home/someone/.config/vnc-client/known_hosts.")
    );
    nothing_sent(&recorder);
    assert_eq!(asked_count(&asked), 0);
}

#[tokio::test]
async fn a_fingerprint_flag_refuses_a_server_that_no_longer_offers_vencrypt() {
    let policy = TlsPolicy { fingerprint: Some(certificate().fingerprint()), ..TlsPolicy::default() };
    let (outcome, recorder, _asked) = connect(downgraded(), policy, TrustAnswer::Once).await;
    assert_eq!(trust_error(outcome), format!("{DOWNGRADE}drop the --tls-fingerprint option."));
    nothing_sent(&recorder);
}

#[tokio::test]
async fn a_ca_flag_refuses_a_server_that_no_longer_offers_vencrypt() {
    let ca = TempFile::new("downgrade", &certificate().cert_pem);
    let policy = TlsPolicy { ca_file: Some(ca.0.clone()), ..TlsPolicy::default() };
    let (outcome, recorder, _asked) = connect(downgraded(), policy, TrustAnswer::Once).await;
    assert_eq!(trust_error(outcome), format!("{DOWNGRADE}drop the --tls-ca option."));
    nothing_sent(&recorder);
}

#[tokio::test]
async fn an_insecure_flag_refuses_a_server_that_no_longer_offers_vencrypt() {
    let policy = TlsPolicy { insecure: true, ..TlsPolicy::default() };
    // Not even a server with no authentication at all.
    let config = FakeConfig { security_types: Some(vec![1]), password: None, ..FakeConfig::default() };
    let (outcome, recorder, _asked) = connect(config, policy, TrustAnswer::Once).await;
    assert_eq!(trust_error(outcome), format!("{DOWNGRADE}drop the --tls-insecure option."));
    nothing_sent(&recorder);
}

#[tokio::test]
async fn without_a_pin_or_a_flag_a_server_without_vencrypt_still_connects() {
    for policy in [TlsPolicy::default(), interactive()] {
        let (outcome, recorder, asked) = connect(downgraded(), policy, TrustAnswer::Reject).await;
        init(outcome);
        assert_eq!(recorder.snapshot().auth_ok, Some(true));
        assert_eq!(asked_count(&asked), 0);
    }
}
