//! The RFB handshake: version, security negotiation, VNC authentication,
//! ClientInit/ServerInit, and our pixel format and encodings.

pub mod tls;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::error::ClientError;
use crate::protocol::messages::{set_encodings, set_pixel_format, ENCODINGS};
use crate::protocol::parser::MAX_LENGTH;
use crate::protocol::pixel::PixelFormat;
use crate::protocol::ProtocolError;

/// RFB security types (RFC 6143 7.1.2, plus VeNCrypt as an extension).
pub const NONE: u8 = 1;
pub const VNC_AUTH: u8 = 2;
pub const VENCRYPT: u8 = 19;

/// VeNCrypt sub-types.
pub const PLAIN: u32 = 256;
pub const TLS_NONE: u32 = 257;
pub const TLS_VNC: u32 = 258;
pub const X509_NONE: u32 = 260;
pub const X509_VNC: u32 = 261;

pub type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// Anything the handshake and session can talk RFB over: TCP, or TLS on TCP.
pub trait AsyncReadWrite: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> AsyncReadWrite for T {}

pub type Stream = Box<dyn AsyncReadWrite>;

/// What the desktop said about itself in ServerInit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerInit {
    pub width: u16,
    pub height: u16,
    pub name: String,
}

/// Takes a connection through VeNCrypt.
///
/// Contract: `upgrade` is called right after the client has sent security
/// type 19. It performs everything from there up to and including the TLS
/// handshake and the trust decision (asking the user if need be), and returns
/// the encrypted stream with the authentication to run inside it: `NONE` (1)
/// or `VNC_AUTH` (2).
pub trait TlsUpgrade: Send {
    fn upgrade<'a>(&'a mut self, stream: Stream, host: &'a str) -> BoxFuture<'a, Result<(Stream, u8), ClientError>>;

    /// Why the handshake must stop when the server does not offer VeNCrypt,
    /// or `None` to carry on without TLS. Asked before anything else is
    /// sent, the security type included.
    fn plaintext_refusal(&self) -> Option<String> {
        None
    }
}

/// For when no TLS is configured: VeNCrypt fails cleanly.
pub struct NoTls;

impl TlsUpgrade for NoTls {
    fn upgrade<'a>(&'a mut self, _stream: Stream, _host: &'a str) -> BoxFuture<'a, Result<(Stream, u8), ClientError>> {
        Box::pin(async { Err(ClientError::Unsupported("TLS is not available".to_string())) })
    }
}

/// Most protective first. VeNCrypt leads so we never silently choose an
/// unencrypted path when the server would have given us an encrypted one.
const SECURITY_PREFERENCE: [u8; 3] = [VENCRYPT, VNC_AUTH, NONE];

/// X.509 before anonymous TLS: anonymous TLS cannot be authenticated at all.
/// Within each, the variant that also checks a password comes first.
const SUBTYPE_PREFERENCE: [u32; 4] = [X509_VNC, X509_NONE, TLS_VNC, TLS_NONE];

/// The most of a server's own words (a refusal or failure reason) that is
/// kept: the first line, up to this many characters.
pub const MAX_SERVER_TEXT: usize = 1024;

/// A server-supplied reason as it is shown and logged: its first line, cut
/// to [`MAX_SERVER_TEXT`] characters, so a hostile server cannot fill the
/// dialog or the log.
pub fn server_text(text: &str) -> String {
    text.split(['\r', '\n']).next().unwrap_or_default().chars().take(MAX_SERVER_TEXT).collect()
}

const CHALLENGE_SIZE: usize = 16;
const PASSWORD_LIMIT: usize = 8;

/// RFB 3.8 says a reason follows a failed SecurityResult, but real servers
/// (TigerVNC among them) send none and hold the connection open, so waiting
/// for it without a bound hangs instead of reporting the rejected password.
const REASON_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Pick the best security type we support from those on offer.
pub fn choose_security(offered: &[u8]) -> Result<u8, ClientError> {
    if let Some(&chosen) = SECURITY_PREFERENCE.iter().find(|kind| offered.contains(kind)) {
        return Ok(chosen);
    }
    let mut kinds = offered.to_vec();
    kinds.sort_unstable();
    kinds.dedup();
    let kinds: Vec<String> = kinds.iter().map(u8::to_string).collect();
    Err(ClientError::Unsupported(format!(
        "server offers no security type this client supports: {}",
        kinds.join(", ")
    )))
}

pub(crate) fn subtype_name(subtype: u32) -> String {
    match subtype {
        PLAIN => "Plain".to_string(),
        TLS_NONE => "TLSNone".to_string(),
        TLS_VNC => "TLSVnc".to_string(),
        X509_NONE => "X509None".to_string(),
        X509_VNC => "X509Vnc".to_string(),
        other => other.to_string(),
    }
}

/// Pick the best VeNCrypt sub-type we support from those on offer.
pub fn choose_subtype(offered: &[u32]) -> Result<u32, ClientError> {
    if let Some(&chosen) = SUBTYPE_PREFERENCE.iter().find(|kind| offered.contains(kind)) {
        return Ok(chosen);
    }
    let names: Vec<String> = offered.iter().map(|&kind| subtype_name(kind)).collect();
    let detail = if offered.contains(&PLAIN) {
        " (Plain is refused: it sends the password with no encryption)"
    } else {
        ""
    };
    Err(ClientError::Unsupported(format!(
        "server offers no usable VeNCrypt sub-type: {}{detail}",
        names.join(", ")
    )))
}

/// The authentication that runs inside the tunnel for a sub-type, or `None`
/// for a sub-type this client does not use.
pub fn inner_auth(subtype: u32) -> Option<u8> {
    match subtype {
        X509_VNC | TLS_VNC => Some(VNC_AUTH),
        X509_NONE | TLS_NONE => Some(NONE),
        _ => None,
    }
}

/// Whether VNC authentication can send this password: every character must
/// be Latin-1 (U+0000 to U+00FF), across the whole string, as Python's
/// `password.encode("latin-1")` requires.
pub fn password_is_sendable(password: &str) -> bool {
    password.chars().all(|c| u32::from(c) <= 0xff)
}

/// The DES response to a VNC Authentication challenge.
///
/// The key is the password as Latin-1, cut to eight bytes and zero-padded,
/// with each byte's bit order reversed.
///
/// Precondition: `password_is_sendable(password)`. Callers must check it
/// first; a character outside Latin-1 would otherwise be keyed as `?`, which
/// silently changes the password.
pub fn vnc_auth_response(password: &str, challenge: &[u8; 16]) -> [u8; 16] {
    use des::cipher::generic_array::GenericArray;
    use des::cipher::{BlockEncrypt, KeyInit};

    let mut key = [0u8; PASSWORD_LIMIT];
    for (slot, c) in key.iter_mut().zip(password.chars()) {
        let byte = u8::try_from(u32::from(c)).unwrap_or(b'?');
        *slot = byte.reverse_bits();
    }
    let cipher = des::Des::new(GenericArray::from_slice(&key));
    let mut response = *challenge;
    for block in response.chunks_exact_mut(8) {
        cipher.encrypt_block(GenericArray::from_mut_slice(block));
    }
    response
}

/// Read the RFB version line: up to 12 bytes, stopping at a newline or EOF.
async fn read_version(stream: &mut Stream) -> Result<Vec<u8>, ClientError> {
    let mut line = Vec::with_capacity(12);
    let mut byte = [0u8; 1];
    while line.len() < 12 {
        if stream.read(&mut byte).await? == 0 {
            break;
        }
        line.push(byte[0]);
        if byte[0] == b'\n' {
            break;
        }
    }
    Ok(line)
}

/// A u32 length and that many bytes of UTF-8, decoded leniently.
async fn read_text(stream: &mut Stream, what: &'static str) -> Result<String, ClientError> {
    let length = stream.read_u32().await?;
    if u64::from(length) > MAX_LENGTH as u64 {
        return Err(ProtocolError::TooLarge(what).into());
    }
    let mut text = vec![0u8; length as usize];
    stream.read_exact(&mut text).await?;
    Ok(String::from_utf8_lossy(&text).into_owned())
}

/// Take a fresh connection through the handshake: security, ClientInit and
/// ServerInit, then our pixel format and encodings. Nothing is sent after
/// SetEncodings; the first update request is the session's to make.
pub async fn handshake(
    stream: Stream,
    host: &str,
    password: Option<&str>,
    bits: u8,
    tls: &mut dyn TlsUpgrade,
) -> Result<(Stream, ServerInit), ClientError> {
    let pixel_format = PixelFormat::for_bits(bits).map_err(ClientError::Unsupported)?;
    let mut stream = stream;

    let version = read_version(&mut stream).await?;
    if version.is_empty() {
        return Err(ClientError::ConnectionClosed);
    }
    if !version.starts_with(b"RFB ") {
        return Err(ClientError::NotVnc);
    }
    if version.len() < 12 {
        if version.ends_with(b"\n") {
            let line = String::from_utf8_lossy(&version);
            return Err(ClientError::Unsupported(format!("unrecognised RFB version {:?}", line.trim_end())));
        }
        return Err(ClientError::ConnectionClosed); // hung up mid-line
    }
    stream.write_all(b"RFB 003.008\n").await?;
    stream.flush().await?;

    let count = stream.read_u8().await?;
    if count == 0 {
        let reason = server_text(&read_text(&mut stream, "refusal reason").await?);
        return Err(ClientError::Unsupported(format!("server refused the connection: {reason}")));
    }
    let mut offered = vec![0u8; usize::from(count)];
    stream.read_exact(&mut offered).await?;
    let mut chosen = choose_security(&offered)?;
    if chosen != VENCRYPT {
        if let Some(reason) = tls.plaintext_refusal() {
            return Err(ClientError::TlsTrust(reason));
        }
    }
    stream.write_all(&[chosen]).await?;
    stream.flush().await?;

    if chosen == VENCRYPT {
        let (upgraded, inner) = tls.upgrade(stream, host).await?;
        stream = upgraded;
        chosen = inner;
    }

    match chosen {
        NONE => {}
        VNC_AUTH => {
            let password = password.ok_or(ClientError::PasswordRequired)?;
            if !password_is_sendable(password) {
                return Err(ClientError::Unsupported(
                    "the password contains characters VNC authentication cannot send (only Latin-1 is possible)"
                        .to_string(),
                ));
            }
            let mut challenge = [0u8; CHALLENGE_SIZE];
            stream.read_exact(&mut challenge).await?;
            stream.write_all(&vnc_auth_response(password, &challenge)).await?;
            stream.flush().await?;
        }
        other => {
            return Err(ClientError::Unsupported(format!(
                "authentication type {other} inside VeNCrypt is not supported"
            )))
        }
    }

    if stream.read_u32().await? != 0 {
        // Either failure of the reason read is ignored: the connection is
        // being abandoned anyway.
        let reason = tokio::time::timeout(REASON_TIMEOUT, read_text(&mut stream, "failure reason")).await;
        let reason = match reason {
            Ok(Ok(text)) => Some(server_text(&text)).filter(|t| !t.is_empty()),
            _ => None,
        };
        return Err(ClientError::AuthRejected(reason));
    }

    stream.write_all(&[1]).await?; // ClientInit, sharing the desktop
    stream.flush().await?;

    let width = stream.read_u16().await?;
    let height = stream.read_u16().await?;
    let mut server_format = [0u8; 16]; // the server's preference, which we override
    stream.read_exact(&mut server_format).await?;
    let name = read_text(&mut stream, "desktop name").await?;

    // Always dictate the format rather than adapt to the server's: it is what
    // makes a lower colour depth possible, and means one decode path.
    stream.write_all(&set_pixel_format(&pixel_format)).await?;
    stream.write_all(&set_encodings(&ENCODINGS)).await?;
    stream.flush().await?;

    Ok((stream, ServerInit { width, height, name }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn challenge() -> [u8; 16] {
        (0u8..16).collect::<Vec<_>>().try_into().unwrap()
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn unsupported_message(r: Result<impl std::fmt::Debug, ClientError>) -> String {
        match r {
            Err(ClientError::Unsupported(m)) => m,
            other => panic!("expected Unsupported, got {other:?}"),
        }
    }

    // --- security type selection ---

    #[test]
    fn vencrypt_is_preferred_when_offered() {
        assert_eq!(choose_security(&[VNC_AUTH, VENCRYPT]).unwrap(), VENCRYPT);
    }

    #[test]
    fn vnc_auth_is_preferred_over_no_auth() {
        assert_eq!(choose_security(&[NONE, VNC_AUTH]).unwrap(), VNC_AUTH);
    }

    #[test]
    fn no_auth_is_used_when_it_is_all_there_is() {
        assert_eq!(choose_security(&[NONE]).unwrap(), NONE);
    }

    #[test]
    fn unsupported_security_types_are_refused() {
        let m = unsupported_message(choose_security(&[18, 16]));
        assert!(m.contains("16, 18"), "{m}");
    }

    // --- VeNCrypt sub-type policy ---

    #[test]
    fn x509_is_preferred_over_anonymous_tls() {
        assert_eq!(choose_subtype(&[TLS_VNC, X509_VNC]).unwrap(), X509_VNC);
    }

    #[test]
    fn authenticated_subtype_is_preferred_over_unauthenticated() {
        assert_eq!(choose_subtype(&[X509_NONE, X509_VNC]).unwrap(), X509_VNC);
    }

    #[test]
    fn anonymous_tls_is_accepted_when_it_is_all_there_is() {
        assert_eq!(choose_subtype(&[TLS_VNC]).unwrap(), TLS_VNC);
    }

    #[test]
    fn plain_subtype_is_refused_because_it_does_not_encrypt() {
        let m = unsupported_message(choose_subtype(&[PLAIN]));
        assert!(m.contains("Plain is refused"), "{m}");
    }

    #[test]
    fn unknown_subtypes_are_named_by_number() {
        let m = unsupported_message(choose_subtype(&[PLAIN, 7]));
        assert!(m.contains("Plain, 7"), "{m}");
    }

    #[test]
    fn subtype_says_which_inner_auth_follows_the_tunnel() {
        assert_eq!(inner_auth(X509_VNC), Some(VNC_AUTH));
        assert_eq!(inner_auth(TLS_VNC), Some(VNC_AUTH));
        assert_eq!(inner_auth(X509_NONE), Some(NONE));
        assert_eq!(inner_auth(TLS_NONE), Some(NONE));
        assert_eq!(inner_auth(PLAIN), None);
    }

    // --- VNC-DES challenge response ---

    #[test]
    fn challenge_response_matches_the_reference_implementation() {
        // From security.vnc_auth_response(password, bytes(range(16))).hex()
        for (password, expected) in [
            ("testpw", "7d9e197f50bd257cb12bb0b325fa508d"),
            ("secret", "ee22539f33a5983ec12f9c2edbc995dd"),
            ("longerthan8chars", "76543820b2c358fe359083c192fa77c9"),
        ] {
            assert_eq!(hex(&vnc_auth_response(password, &challenge())), expected, "{password}");
        }
    }

    #[test]
    fn passwords_are_truncated_to_eight_characters() {
        assert_eq!(vnc_auth_response("longerth", &challenge()), vnc_auth_response("longerthan8chars", &challenge()));
    }

    #[test]
    fn short_passwords_are_null_padded_not_rejected() {
        assert_eq!(vnc_auth_response("ab", &challenge()), vnc_auth_response("ab\0\0\0\0\0\0", &challenge()));
    }

    #[test]
    fn a_latin1_password_uses_one_byte_per_character() {
        // "é" is 0xe9 in Latin-1, not the two UTF-8 bytes.
        assert_eq!(vnc_auth_response("\u{e9}", &challenge()), vnc_auth_response("\u{e9}\0", &challenge()));
        assert_ne!(vnc_auth_response("\u{e9}", &challenge()), vnc_auth_response("\u{c3}\u{a9}", &challenge()));
    }

    #[test]
    fn only_latin1_passwords_are_sendable() {
        assert!(password_is_sendable("secret"));
        assert!(password_is_sendable(""));
        assert!(password_is_sendable("caf\u{e9}\u{ff}"));
        assert!(!password_is_sendable("\u{43f}\u{430}\u{440}\u{43e}\u{43b}\u{44c}")); // "пароль"
        // The whole string counts, not just the eight characters DES uses.
        assert!(!password_is_sendable("testpwxx\u{100}"));
    }

    // --- server-supplied text ---

    #[test]
    fn server_text_keeps_the_first_line_and_at_most_1024_characters() {
        assert_eq!(server_text("too many connections"), "too many connections");
        assert_eq!(server_text("first\r\nsecond"), "first");
        assert_eq!(server_text("first\rsecond"), "first");
        assert_eq!(server_text("\nsecond"), "");
        assert_eq!(server_text(""), "");
        assert_eq!(server_text(&"\u{e9}".repeat(2000)), "\u{e9}".repeat(1024));
    }

    // --- NoTls and the future's Send-ness ---

    #[tokio::test]
    async fn no_tls_reports_that_tls_is_unavailable() {
        let (client, _server) = tokio::io::duplex(64);
        let r = NoTls.upgrade(Box::new(client), "host").await;
        assert_eq!(unsupported_message(r.map(|_| ())), "TLS is not available");
    }

    #[test]
    fn the_handshake_future_is_send() {
        fn is_send<T: Send>(_: &T) {}
        let (client, _server) = tokio::io::duplex(64);
        let mut tls = NoTls;
        let future = handshake(Box::new(client), "host", None, 32, &mut tls);
        is_send(&future);
    }
}
