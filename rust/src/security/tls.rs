//! VeNCrypt over rustls, and the policy that decides whether a server's
//! certificate is trusted. Ported from `TlsPolicy`, `describe_certificate`
//! and `_negotiate_vencrypt` in security.py.
//!
//! The order matters: the TLS handshake completes, then `TlsPolicy::verify`
//! (and, if it says so, the person) decides about the certificate, and only
//! then is the encrypted stream handed back for the password to go through.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::pem::{Error as PemError, PemObject};
use rustls::pki_types::{CertificateDer, DnsName, ServerName, UnixTime};
use rustls::{CertificateError, DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::error::ClientError;
use crate::security::{
    choose_subtype, inner_auth, subtype_name, BoxFuture, Stream, TlsUpgrade, TLS_NONE, TLS_VNC,
};

const VENCRYPT_VERSION: [u8; 2] = [0, 2];

const ANONYMOUS_TLS: &str = "server only offers anonymous TLS (TLSVnc/TLSNone), which this client cannot use; \
                             configure an X.509 certificate on the server";

/// A certificate reduced to what a person needs in order to judge it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CertInfo {
    /// SHA-256 of the DER certificate, 64 lowercase hex digits.
    pub fingerprint: String,
    pub subject: String,
    pub issuer: String,
    pub self_signed: bool,
    pub not_before: SystemTime,
    pub not_after: SystemTime,
}

impl CertInfo {
    /// The fingerprint in colon-separated pairs, for reading aloud.
    pub fn grouped_fingerprint(&self) -> String {
        let pairs: Vec<&str> = self
            .fingerprint
            .as_bytes()
            .chunks(2)
            .map(|pair| std::str::from_utf8(pair).unwrap_or("??"))
            .collect();
        pairs.join(":")
    }

    /// Outside its validity period: expired, or not yet valid.
    pub fn expired(&self) -> bool {
        let now = SystemTime::now();
        !(self.not_before <= now && now <= self.not_after)
    }
}

/// SHA-256 of `der`, as 64 lowercase hex digits.
fn fingerprint(der: &[u8]) -> String {
    Sha256::digest(der).iter().map(|b| format!("{b:02x}")).collect()
}

fn system_time(unix_seconds: i64) -> SystemTime {
    let offset = Duration::from_secs(unix_seconds.unsigned_abs());
    if unix_seconds >= 0 {
        UNIX_EPOCH + offset
    } else {
        UNIX_EPOCH - offset
    }
}

/// Summarise a DER certificate for presentation to the user.
pub fn describe_certificate(der: &[u8]) -> Result<CertInfo, ClientError> {
    let unreadable = |detail: String| ClientError::TlsTrust(format!("the server's TLS certificate could not be read: {detail}"));
    let (rest, cert) = x509_parser::parse_x509_certificate(der).map_err(|e| unreadable(e.to_string()))?;
    if !rest.is_empty() {
        return Err(unreadable(format!("{} bytes after the certificate", rest.len())));
    }
    let validity = cert.validity();
    Ok(CertInfo {
        fingerprint: fingerprint(der),
        subject: rfc4514(cert.subject()),
        issuer: rfc4514(cert.issuer()),
        self_signed: cert.subject().as_raw() == cert.issuer().as_raw(),
        not_before: system_time(validity.not_before.timestamp()),
        not_after: system_time(validity.not_after.timestamp()),
    })
}

/// A distinguished name in the style of Python's `Name.rfc4514_string()`:
/// the last RDN first, RDNs joined by ",", attributes within one by "+",
/// with the same short names and escaping.
fn rfc4514(name: &x509_parser::x509::X509Name<'_>) -> String {
    let rdns: Vec<String> = name
        .iter_rdn()
        .map(|rdn| {
            let attributes: Vec<String> = rdn
                .iter()
                .map(|attribute| format!("{}={}", attribute_name(attribute.attr_type()), attribute_value(attribute)))
                .collect();
            attributes.join("+")
        })
        .collect();
    rdns.into_iter().rev().collect::<Vec<_>>().join(",")
}

fn attribute_name(oid: &x509_parser::der_parser::oid::Oid<'_>) -> String {
    let dotted = oid.to_id_string();
    let short = match dotted.as_str() {
        "2.5.4.3" => "CN",
        "2.5.4.7" => "L",
        "2.5.4.8" => "ST",
        "2.5.4.10" => "O",
        "2.5.4.11" => "OU",
        "2.5.4.6" => "C",
        "2.5.4.9" => "STREET",
        "0.9.2342.19200300.100.1.25" => "DC",
        "0.9.2342.19200300.100.1.1" => "UID",
        _ => return dotted,
    };
    short.to_string()
}

fn attribute_value(attribute: &x509_parser::x509::AttributeTypeAndValue<'_>) -> String {
    use x509_parser::der_parser::asn1_rs::Tag;

    let any = attribute.attr_value();
    let bytes = attribute.as_slice();
    let text = match any.tag() {
        Tag::BmpString => {
            let units: Vec<u16> = bytes.chunks(2).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect();
            Some(String::from_utf16_lossy(&units))
        }
        Tag::UniversalString => Some(
            bytes
                .chunks(4)
                .map(|c| {
                    let mut unit = [0u8; 4];
                    unit[..c.len()].copy_from_slice(c);
                    char::from_u32(u32::from_be_bytes(unit)).unwrap_or(char::REPLACEMENT_CHARACTER)
                })
                .collect(),
        ),
        // Teletex is close enough to Latin-1 for display.
        Tag::T61String => Some(bytes.iter().map(|&b| char::from(b)).collect()),
        _ => attribute.as_str().ok().map(str::to_string),
    };
    match text {
        Some(text) => escape_dn_value(&text),
        None => {
            // Not a string: RFC 4514 2.4's "#" and the hex of the BER value.
            let mut ber = vec![any.tag().0 as u8];
            ber.extend(der_length(bytes.len()));
            ber.extend_from_slice(bytes);
            format!("#{}", ber.iter().map(|b| format!("{b:02x}")).collect::<String>())
        }
    }
}

fn der_length(length: usize) -> Vec<u8> {
    if length < 0x80 {
        return vec![length as u8];
    }
    let bytes: Vec<u8> = length.to_be_bytes().into_iter().skip_while(|&b| b == 0).collect();
    let mut out = vec![0x80 | bytes.len() as u8];
    out.extend(bytes);
    out
}

/// cryptography's `_escape_dn_value`, RFC 4514 section 2.4.
fn escape_dn_value(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' | '"' | '+' | ',' | ';' | '<' | '>' => {
                out.push('\\');
                out.push(c);
            }
            '\0' => out.push_str("\\00"),
            _ => out.push(c),
        }
    }
    if out.starts_with('#') || out.starts_with(' ') {
        out.insert(0, '\\');
    }
    if out.ends_with(' ') {
        out.pop();
        out.push_str("\\ ");
    }
    out
}

/// How to decide whether a server's certificate is acceptable.
///
/// Checked in order: a CA validates the chain during the handshake, a pinned
/// fingerprint must match exactly, `insecure` accepts anything, and only if
/// none of those apply may a person be asked. A pinned fingerprint that does
/// not match is a mismatch to report, never a fresh question: re-prompting on
/// a changed certificate just teaches people to click through the warning.
#[derive(Clone, Debug, Default)]
pub struct TlsPolicy {
    pub fingerprint: Option<String>,
    /// The trusted-certificate file `fingerprint` was read from; `None` when
    /// it came from `--tls-fingerprint`.
    pub pinned_in: Option<PathBuf>,
    pub ca_file: Option<PathBuf>,
    pub insecure: bool,
    pub interactive: bool,
}

/// What the policy says about a certificate it did not refuse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Accept,
    /// Only a person can decide: show them this.
    Ask(CertInfo),
}

impl TlsPolicy {
    /// Why the connection must not go ahead unencrypted, for a server that
    /// does not offer VeNCrypt; `None` when it may. A pinned fingerprint, a
    /// CA file or `--tls-insecure` all say TLS was expected here: a server
    /// that stops offering it could be someone in the middle, so the
    /// password is not sent in its place.
    pub fn plaintext_refusal(&self) -> Option<String> {
        let remedy = match (&self.fingerprint, &self.pinned_in) {
            (Some(_), Some(file)) => format!("remove its line from {}", file.display()),
            _ => {
                let flags: Vec<&str> = [
                    (self.fingerprint.is_some(), "--tls-fingerprint"),
                    (self.ca_file.is_some(), "--tls-ca"),
                    (self.insecure, "--tls-insecure"),
                ]
                .into_iter()
                .filter_map(|(set, flag)| set.then_some(flag))
                .collect();
                match flags.as_slice() {
                    [] => return None,
                    [flag] => format!("drop the {flag} option"),
                    [init @ .., last] => format!("drop the {} and {last} options", init.join(", ")),
                }
            }
        };
        Some(format!(
            "the server no longer offers encryption (VeNCrypt); refusing to send the password unencrypted. If \
             the server was reconfigured on purpose, {remedy}."
        ))
    }

    /// Decide about the certificate the server presented (DER).
    pub fn verify(&self, der: &[u8]) -> Result<Verdict, ClientError> {
        let actual = fingerprint(der);
        if self.ca_file.is_some() {
            return Ok(Verdict::Accept); // the handshake already validated the chain
        }
        if let Some(pinned) = &self.fingerprint {
            let expected = pinned.replace(':', "").trim().to_lowercase();
            let length = expected.chars().count();
            if length != 64 {
                return Err(ClientError::Unsupported(format!(
                    "--tls-fingerprint should be a 64-character SHA-256 hex digest, got {length} characters"
                )));
            }
            if expected != actual {
                return Err(ClientError::TlsTrust(format!(
                    "certificate fingerprint mismatch: expected {expected}, server presented {actual}"
                )));
            }
            return Ok(Verdict::Accept);
        }
        if self.insecure {
            return Ok(Verdict::Accept);
        }
        if self.interactive {
            return Ok(Verdict::Ask(describe_certificate(der)?));
        }
        Err(ClientError::TlsTrust(format!(
            "the server's TLS certificate is not trusted (SHA-256 {actual}). Pin it with --tls-fingerprint \
             {actual}, validate it with --tls-ca <file>, or accept any certificate with --tls-insecure."
        )))
    }
}

/// A person's answer to "do you trust this certificate?". Remembering an
/// `Always` is the caller's business; here it only means accept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrustAnswer {
    Reject,
    Once,
    Always,
}

pub type AskFn = Box<dyn FnMut(CertInfo) -> BoxFuture<'static, TrustAnswer> + Send>;

/// Accepts any certificate chain and name: without a CA file, trust is
/// decided after the handshake by `TlsPolicy::verify`. The handshake
/// signatures are still checked, so the peer must hold the key of the
/// certificate it presented, and that certificate is what gets judged.
#[derive(Debug)]
struct DeferredTrust {
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for DeferredTrust {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// Validates the chain against the CA file but not the name: VNC servers
/// are usually reached by address, and their certificates name the host.
///
/// `WebPkiServerVerifier` checks the chain (and validity dates) first and the
/// name last, so `NotValidForName` can only come from a chain that already
/// validated.
#[derive(Debug)]
struct ChainOnly {
    webpki: Arc<WebPkiServerVerifier>,
}

impl ServerCertVerifier for ChainOnly {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match self.webpki.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now) {
            Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            )) => Ok(ServerCertVerified::assertion()),
            other => other,
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.webpki.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.webpki.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.webpki.supported_verify_schemes()
    }

    fn root_hint_subjects(&self) -> Option<&[rustls::DistinguishedName]> {
        self.webpki.root_hint_subjects()
    }
}

/// A PEM error as a person should read it: an unreadable file says why.
fn pem_error(e: PemError) -> String {
    match e {
        PemError::Io(io) => io.to_string(),
        other => other.to_string(),
    }
}

/// Read the CA file's certificates into a verifier.
fn chain_only(path: &Path, provider: Arc<CryptoProvider>) -> Result<ChainOnly, ClientError> {
    let unusable = |detail: String| ClientError::Unsupported(format!("cannot use the CA file {}: {detail}", path.display()));
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(path)
        .map_err(|e| unusable(pem_error(e)))?
        .collect::<Result<_, _>>()
        .map_err(|e| unusable(pem_error(e)))?;
    if certs.is_empty() {
        return Err(unusable("no certificates found in it".to_string()));
    }
    let mut roots = rustls::RootCertStore::empty();
    for cert in certs {
        roots.add(cert).map_err(|e| unusable(e.to_string()))?;
    }
    let webpki = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider)
        .build()
        .map_err(|e| unusable(e.to_string()))?;
    Ok(ChainOnly { webpki })
}

/// The name rustls checks the certificate against and sends as SNI: an IP
/// address (sent as no SNI at all) or a DNS name.
fn server_name(host: &str) -> Result<ServerName<'static>, ClientError> {
    let bare = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    // An IPv6 zone ("fe80::1%eth0") is local routing, not part of the name.
    let address = bare.split('%').next().unwrap_or(bare);
    if let Ok(ip) = address.parse::<IpAddr>() {
        return Ok(ServerName::IpAddress(ip.into()));
    }
    DnsName::try_from(host.to_string())
        .map(ServerName::DnsName)
        .map_err(|_| ClientError::Unsupported(format!("{host:?} is not a host name or IP address TLS can use")))
}

/// A failed TLS handshake: a certificate the CA did not vouch for is a trust
/// failure; anything else stays an I/O error.
fn handshake_error(e: std::io::Error) -> ClientError {
    let tls = e.get_ref().and_then(|inner| inner.downcast_ref::<rustls::Error>());
    if let Some(err @ rustls::Error::InvalidCertificate(_)) = tls {
        return ClientError::TlsTrust(format!("the server's TLS certificate was rejected: {err}"));
    }
    e.into()
}

/// The VeNCrypt sub-negotiation, up to the point where TLS starts. Returns
/// the sub-type the server accepted, which is always an X.509 one.
async fn negotiate(stream: &mut Stream) -> Result<u32, ClientError> {
    let mut version = [0u8; 2];
    stream.read_exact(&mut version).await?;
    if version < VENCRYPT_VERSION {
        return Err(ClientError::Unsupported(format!(
            "server speaks VeNCrypt {}.{}; this client needs 0.2",
            version[0], version[1]
        )));
    }
    stream.write_all(&VENCRYPT_VERSION).await?;
    stream.flush().await?;
    if stream.read_u8().await? != 0 {
        return Err(ClientError::Unsupported("server rejected VeNCrypt version 0.2".to_string()));
    }

    let count = stream.read_u8().await?;
    let mut offered = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        offered.push(stream.read_u32().await?);
    }
    let subtype = choose_subtype(&offered)?;
    // Anonymous TLS cannot authenticate the server at all; never fall back
    // to it, and say so before choosing anything.
    if matches!(subtype, TLS_VNC | TLS_NONE) {
        return Err(ClientError::Unsupported(ANONYMOUS_TLS.to_string()));
    }
    stream.write_all(&subtype.to_be_bytes()).await?;
    stream.flush().await?;
    // Note the asymmetry with the version acknowledgement: here 1 means
    // proceed, whereas there 0 did.
    if stream.read_u8().await? != 1 {
        return Err(ClientError::Unsupported(format!(
            "server refused VeNCrypt sub-type {}",
            subtype_name(subtype)
        )));
    }
    Ok(subtype)
}

/// VeNCrypt with rustls.
pub struct RustlsUpgrade {
    policy: TlsPolicy,
    ask: AskFn,
    config: Arc<rustls::ClientConfig>,
}

impl RustlsUpgrade {
    /// Reads the CA file now, so a bad `--tls-ca` fails before connecting.
    pub fn new(policy: TlsPolicy, ask: AskFn) -> Result<RustlsUpgrade, ClientError> {
        // An explicit provider, so nothing depends on a process-wide default.
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let verifier: Arc<dyn ServerCertVerifier> = match &policy.ca_file {
            Some(path) => Arc::new(chain_only(path, provider.clone())?),
            None => Arc::new(DeferredTrust { algorithms: provider.signature_verification_algorithms }),
        };
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| ClientError::Unsupported(format!("TLS configuration: {e}")))?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        Ok(RustlsUpgrade { policy, ask, config: Arc::new(config) })
    }

    async fn run(&mut self, mut stream: Stream, host: &str) -> Result<(Stream, u8), ClientError> {
        let name = server_name(host)?;
        let subtype = negotiate(&mut stream).await?;
        let inner = inner_auth(subtype)
            .ok_or_else(|| ClientError::Unsupported(format!("VeNCrypt sub-type {} is not supported", subtype_name(subtype))))?;

        let connector = tokio_rustls::TlsConnector::from(self.config.clone());
        let tls = connector.connect(name, stream).await.map_err(handshake_error)?;
        let der = tls
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|chain| chain.first())
            .ok_or_else(|| ClientError::TlsTrust("the server presented no TLS certificate".to_string()))?
            .to_vec();

        // The password only goes through once this has accepted.
        match self.policy.verify(&der)? {
            Verdict::Accept => {}
            Verdict::Ask(info) => match (self.ask)(info).await {
                TrustAnswer::Reject => return Err(ClientError::TlsTrust("certificate declined".to_string())),
                TrustAnswer::Once | TrustAnswer::Always => {}
            },
        }
        Ok((Box::new(tls), inner))
    }
}

impl TlsUpgrade for RustlsUpgrade {
    fn upgrade<'a>(&'a mut self, stream: Stream, host: &'a str) -> BoxFuture<'a, Result<(Stream, u8), ClientError>> {
        Box::pin(self.run(stream, host))
    }

    fn plaintext_refusal(&self) -> Option<String> {
        self.policy.plaintext_refusal()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use crate::security::{PLAIN, TLS_NONE, TLS_VNC, X509_VNC};

    const DER: &[u8] = b"a fake certificate body";
    /// hashlib.sha256(b"a fake certificate body").hexdigest()
    const DER_SHA256: &str = "e279727b32b836fc1fb48b699cb748feaea7994e2f9de78e7f8a81831acd05fb";

    fn pinned(fingerprint: &str) -> TlsPolicy {
        TlsPolicy { fingerprint: Some(fingerprint.to_string()), ..TlsPolicy::default() }
    }

    fn trust_message(r: Result<Verdict, ClientError>) -> String {
        match r {
            Err(ClientError::TlsTrust(m)) => m,
            other => panic!("expected TlsTrust, got {other:?}"),
        }
    }

    /// A self-signed certificate whose subject and issuer are CN=`name`.
    fn certificate(name: &str) -> Vec<u8> {
        let mut params = rcgen::CertificateParams::new(vec![name.to_string()]).unwrap();
        let mut dn = rcgen::DistinguishedName::new();
        dn.push(rcgen::DnType::CommonName, name);
        params.distinguished_name = dn;
        let key = rcgen::KeyPair::generate().unwrap();
        params.self_signed(&key).unwrap().der().to_vec()
    }

    fn sha256_hex(der: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(der).iter().map(|b| format!("{b:02x}")).collect()
    }

    fn info(not_before: SystemTime, not_after: SystemTime) -> CertInfo {
        CertInfo {
            fingerprint: DER_SHA256.to_string(),
            subject: "CN=x".into(),
            issuer: "CN=x".into(),
            self_signed: true,
            not_before,
            not_after,
        }
    }

    // --- TLS trust ---

    #[test]
    fn matching_fingerprint_is_trusted() {
        assert_eq!(pinned(DER_SHA256).verify(DER).unwrap(), Verdict::Accept);
    }

    #[test]
    fn fingerprint_comparison_ignores_case_and_colons() {
        let noisy: Vec<String> = DER_SHA256.as_bytes().chunks(2).map(|p| String::from_utf8_lossy(p).to_uppercase()).collect();
        assert_eq!(pinned(&noisy.join(":")).verify(DER).unwrap(), Verdict::Accept);
    }

    #[test]
    fn mismatched_fingerprint_is_rejected_and_reports_what_was_seen() {
        assert_eq!(
            trust_message(pinned(&"00".repeat(32)).verify(DER)),
            format!("certificate fingerprint mismatch: expected {}, server presented {DER_SHA256}", "0".repeat(64))
        );
    }

    #[test]
    fn insecure_accepts_any_certificate() {
        let policy = TlsPolicy { insecure: true, ..TlsPolicy::default() };
        assert_eq!(policy.verify(DER).unwrap(), Verdict::Accept);
    }

    #[test]
    fn no_trust_configured_fails_closed_but_offers_the_fingerprint() {
        assert_eq!(
            trust_message(TlsPolicy::default().verify(DER)),
            format!(
                "the server's TLS certificate is not trusted (SHA-256 {DER_SHA256}). Pin it with \
                 --tls-fingerprint {DER_SHA256}, validate it with --tls-ca <file>, or accept any \
                 certificate with --tls-insecure."
            )
        );
    }

    #[test]
    fn a_ca_file_defers_to_the_handshake_that_already_checked_it() {
        let policy = TlsPolicy { ca_file: Some("/some/ca.pem".into()), interactive: true, ..pinned(&"00".repeat(32)) };
        assert_eq!(policy.verify(DER).unwrap(), Verdict::Accept);
    }

    #[test]
    fn plaintext_is_allowed_only_when_nothing_asked_for_tls() {
        assert_eq!(TlsPolicy::default().plaintext_refusal(), None);
        assert_eq!(TlsPolicy { interactive: true, ..TlsPolicy::default() }.plaintext_refusal(), None);
        let all = TlsPolicy { ca_file: Some("/ca.pem".into()), insecure: true, ..pinned(&"00".repeat(32)) };
        let message = all.plaintext_refusal().unwrap();
        assert!(
            message.ends_with("drop the --tls-fingerprint, --tls-ca and --tls-insecure options."),
            "{message}"
        );
        let two = TlsPolicy { insecure: true, ..pinned(&"00".repeat(32)) };
        assert!(two.plaintext_refusal().unwrap().ends_with("drop the --tls-fingerprint and --tls-insecure options."));
    }

    #[test]
    fn fingerprint_of_wrong_length_is_rejected_as_a_typo() {
        match pinned("ab:cd").verify(DER) {
            Err(ClientError::Unsupported(m)) => assert_eq!(
                m,
                "--tls-fingerprint should be a 64-character SHA-256 hex digest, got 4 characters"
            ),
            other => panic!("expected Unsupported, got {other:?}"),
        }
    }

    // --- certificate description and interactive trust ---

    #[test]
    fn certificate_is_described_for_display() {
        let der = certificate("described-host");
        let info = describe_certificate(&der).unwrap();
        assert_eq!(info.fingerprint, sha256_hex(&der));
        assert_eq!(info.subject, "CN=described-host");
        assert_eq!(info.issuer, "CN=described-host");
        assert!(info.self_signed);
        assert!(!info.expired());
        assert!(info.not_before < SystemTime::now() && SystemTime::now() < info.not_after);
    }

    #[test]
    fn a_certificate_signed_by_another_is_not_self_signed() {
        let ca_key = rcgen::KeyPair::generate().unwrap();
        let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.distinguished_name.push(rcgen::DnType::CommonName, "issuing-ca");
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca = ca_params.self_signed(&ca_key).unwrap();
        let mut leaf_params = rcgen::CertificateParams::new(vec!["leaf-host".to_string()]).unwrap();
        leaf_params.distinguished_name.push(rcgen::DnType::CommonName, "leaf-host");
        let leaf = leaf_params.signed_by(&rcgen::KeyPair::generate().unwrap(), &ca, &ca_key).unwrap();
        let info = describe_certificate(leaf.der()).unwrap();
        assert_eq!(info.subject, "CN=leaf-host");
        assert_eq!(info.issuer, "CN=issuing-ca");
        assert!(!info.self_signed);
    }

    #[test]
    fn names_are_written_like_pythons_rfc4514_string() {
        let mut params = rcgen::CertificateParams::new(vec!["host".to_string()]).unwrap();
        let mut dn = rcgen::DistinguishedName::new();
        dn.push(rcgen::DnType::CountryName, "US");
        dn.push(rcgen::DnType::OrganizationName, "Acme, Inc.");
        dn.push(rcgen::DnType::CommonName, " #host+1 ");
        params.distinguished_name = dn;
        let der = params.self_signed(&rcgen::KeyPair::generate().unwrap()).unwrap().der().to_vec();
        // Name([C=US, O="Acme, Inc.", CN=" #host+1 "]).rfc4514_string()
        assert_eq!(describe_certificate(&der).unwrap().subject, r"CN=\ #host\+1\ ,O=Acme\, Inc.,C=US");
    }

    #[test]
    fn something_that_is_not_a_certificate_cannot_be_described() {
        assert!(matches!(describe_certificate(DER), Err(ClientError::TlsTrust(_))));
    }

    #[test]
    fn fingerprint_is_grouped_for_reading() {
        let der = certificate("described-host");
        let grouped = describe_certificate(&der).unwrap().grouped_fingerprint();
        assert_eq!(grouped.matches(':').count(), 31);
        assert_eq!(grouped.replace(':', ""), sha256_hex(&der));
        let fingerprint = sha256_hex(&der);
        assert!(grouped.starts_with(&format!("{}:{}:", &fingerprint[..2], &fingerprint[2..4])), "{grouped}");
    }

    #[test]
    fn expired_means_outside_the_validity_period() {
        let now = SystemTime::now();
        let day = Duration::from_secs(86_400);
        assert!(!info(now - day, now + day).expired());
        assert!(info(now - 2 * day, now - day).expired());
        assert!(info(now + day, now + 2 * day).expired(), "not yet valid counts too");
    }

    #[test]
    fn prompt_is_asked_when_nothing_else_decides() {
        let der = certificate("described-host");
        let policy = TlsPolicy { interactive: true, ..TlsPolicy::default() };
        match policy.verify(&der).unwrap() {
            Verdict::Ask(info) => {
                assert_eq!(info.fingerprint, sha256_hex(&der));
                assert!(info.self_signed);
            }
            other => panic!("expected Ask, got {other:?}"),
        }
    }

    #[test]
    fn prompt_is_not_asked_when_the_fingerprint_already_matches() {
        let der = certificate("described-host");
        let policy = TlsPolicy { interactive: true, ..pinned(&sha256_hex(&der)) };
        assert_eq!(policy.verify(&der).unwrap(), Verdict::Accept);
    }

    #[test]
    fn prompt_is_not_asked_when_running_insecure() {
        let policy = TlsPolicy { interactive: true, insecure: true, ..TlsPolicy::default() };
        assert_eq!(policy.verify(DER).unwrap(), Verdict::Accept);
    }

    #[test]
    fn a_known_but_changed_fingerprint_never_reaches_the_prompt() {
        let der = certificate("described-host");
        let policy = TlsPolicy { interactive: true, insecure: true, ..pinned(&"00".repeat(32)) };
        assert!(trust_message(policy.verify(&der)).contains("mismatch"));
    }

    // --- server names ---

    #[test]
    fn an_ip_address_is_an_ip_server_name_and_a_host_name_is_a_dns_name() {
        use rustls::pki_types::ServerName;
        assert!(matches!(server_name("127.0.0.1").unwrap(), ServerName::IpAddress(_)));
        assert!(matches!(server_name("::1").unwrap(), ServerName::IpAddress(_)));
        assert!(matches!(server_name("[::1]").unwrap(), ServerName::IpAddress(_)));
        match server_name("vnc.example.org").unwrap() {
            ServerName::DnsName(name) => assert_eq!(name.as_ref(), "vnc.example.org"),
            other => panic!("expected a DNS name, got {other:?}"),
        }
        assert!(matches!(server_name("not a host"), Err(ClientError::Unsupported(_))));
    }

    // --- the CA file ---

    #[test]
    fn a_missing_ca_file_fails_before_connecting() {
        let policy = TlsPolicy { ca_file: Some("/nonexistent/ca.pem".into()), ..TlsPolicy::default() };
        match RustlsUpgrade::new(policy, never_asked()) {
            Err(ClientError::Unsupported(m)) => assert!(m.contains("/nonexistent/ca.pem"), "{m}"),
            Err(other) => panic!("expected Unsupported, got {other:?}"),
            Ok(_) => panic!("a missing CA file was accepted"),
        }
    }

    #[test]
    fn a_ca_file_without_certificates_is_refused() {
        let path = std::env::temp_dir().join(format!("vnc-client-empty-ca-{}.pem", std::process::id()));
        std::fs::write(&path, "not a certificate\n").unwrap();
        let policy = TlsPolicy { ca_file: Some(path.clone()), ..TlsPolicy::default() };
        let result = RustlsUpgrade::new(policy, never_asked());
        std::fs::remove_file(&path).unwrap();
        match result {
            Err(ClientError::Unsupported(m)) => assert!(m.contains("no certificates"), "{m}"),
            Err(other) => panic!("expected Unsupported, got {other:?}"),
            Ok(_) => panic!("an empty CA file was accepted"),
        }
    }

    // --- VeNCrypt sub-negotiation on the wire ---

    fn never_asked() -> AskFn {
        Box::new(|info| panic!("the prompt must not be consulted: {info:?}"))
    }

    fn insecure() -> RustlsUpgrade {
        RustlsUpgrade::new(TlsPolicy { insecure: true, ..TlsPolicy::default() }, never_asked()).unwrap()
    }

    /// Run `upgrade` against a scripted server that sends `script` and
    /// records whatever the client sends until it hangs up.
    async fn scripted(script: Vec<u8>) -> (Result<u8, ClientError>, Vec<u8>) {
        let (client, mut server) = tokio::io::duplex(4096);
        server.write_all(&script).await.unwrap();
        let mut upgrade = insecure();
        let result = tokio::time::timeout(Duration::from_secs(5), upgrade.upgrade(Box::new(client), "127.0.0.1"))
            .await
            .expect("upgrade hung")
            .map(|(_, inner)| inner);
        let mut sent = Vec::new();
        server.read_to_end(&mut sent).await.unwrap();
        (result, sent)
    }

    fn subtypes(kinds: &[u32]) -> Vec<u8> {
        let mut bytes = vec![kinds.len() as u8];
        for kind in kinds {
            bytes.extend_from_slice(&kind.to_be_bytes());
        }
        bytes
    }

    fn unsupported(r: Result<u8, ClientError>) -> String {
        match r {
            Err(ClientError::Unsupported(m)) => m,
            other => panic!("expected Unsupported, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_vencrypt_version_below_0_2_is_refused() {
        let (result, sent) = scripted(vec![0, 1]).await;
        assert_eq!(unsupported(result), "server speaks VeNCrypt 0.1; this client needs 0.2");
        assert!(sent.is_empty(), "sent {sent:?}");
    }

    #[tokio::test]
    async fn a_rejected_vencrypt_version_is_reported() {
        let (result, sent) = scripted(vec![0, 2, 1]).await;
        assert_eq!(unsupported(result), "server rejected VeNCrypt version 0.2");
        assert_eq!(sent, [0, 2]);
    }

    #[tokio::test]
    async fn a_newer_vencrypt_version_is_answered_with_0_2() {
        let mut script = vec![0, 3, 0];
        script.extend(subtypes(&[X509_VNC]));
        script.push(0); // sub-type refused
        let (result, sent) = scripted(script).await;
        assert_eq!(unsupported(result), "server refused VeNCrypt sub-type X509Vnc");
        assert_eq!(sent, [0, 2, 0, 0, 1, 5]);
    }

    #[tokio::test]
    async fn anonymous_tls_is_refused_before_anything_is_chosen() {
        for offer in [vec![TLS_VNC], vec![TLS_NONE], vec![TLS_NONE, TLS_VNC]] {
            let mut script = vec![0, 2, 0];
            script.extend(subtypes(&offer));
            let (result, sent) = scripted(script).await;
            assert_eq!(
                unsupported(result),
                "server only offers anonymous TLS (TLSVnc/TLSNone), which this client cannot use; \
                 configure an X.509 certificate on the server"
            );
            assert_eq!(sent, [0, 2], "{offer:?}: the client must not pick a sub-type");
        }
    }

    #[tokio::test]
    async fn plain_is_refused_before_anything_is_chosen() {
        let mut script = vec![0, 2, 0];
        script.extend(subtypes(&[PLAIN]));
        let (result, sent) = scripted(script).await;
        assert!(unsupported(result).contains("Plain is refused"));
        assert_eq!(sent, [0, 2]);
    }

    #[test]
    fn the_upgrade_future_is_send() {
        fn is_send<T: Send>(_: &T) {}
        let (client, _server) = tokio::io::duplex(64);
        let mut upgrade = insecure();
        let future = upgrade.upgrade(Box::new(client), "host");
        is_send(&future);
    }
}
