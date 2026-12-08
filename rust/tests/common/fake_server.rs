//! A scripted RFB 3.8 server on a real socket, ported from
//! `tools/rfb_test_server.py`, that records what the client sends.
//!
//! `serve` runs the server on its own thread with its own tokio runtime, so it
//! works from `#[tokio::test]` and from plain `#[test]` functions alike, and a
//! test that blocks (on a `Recorder::wait_until`, say) never stalls it.
//!
//! After the handshake the server runs `FakeConfig::script`, answering the
//! client's update requests with its steps while recording every message.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use des::cipher::generic_array::GenericArray;
use des::cipher::{BlockEncrypt, KeyInit};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

pub const PASSWORD: &str = "testpw";
pub const CHALLENGE: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
/// 32bpp little-endian BGRA, as the Python test server announces.
pub const PIXEL_FORMAT_BGRA: [u8; 16] = [0x20, 0x18, 0, 1, 0, 0xff, 0, 0xff, 0, 0xff, 0x10, 0x08, 0, 0, 0, 0];
pub const FAILURE_REASON: &str = "authentication failed";

/// An RGB colour, as the scripted desktop is painted.
pub type Rgb = [u8; 3];
pub const RED: Rgb = [255, 0, 0];
pub const GREEN: Rgb = [0, 255, 0];
pub const BLUE: Rgb = [0, 0, 255];

/// What a scripted rectangle carries. Pixels are given as RGB and packed
/// into whatever pixel format the client last asked for when the update is
/// sent, as a real server does.
#[derive(Clone, Debug)]
pub enum Paint {
    /// Row-major, `w * h` pixels, sent as Raw (encoding 0).
    Raw(Vec<Rgb>),
    /// Row-major, `w * h` pixels, sent as ZLib (encoding 6) on the
    /// connection's one zlib stream.
    Zlib(Vec<Rgb>),
    /// CopyRect (encoding 1) from this source position.
    CopyRect { src_x: u16, src_y: u16 },
}

/// One rectangle of a scripted update.
#[derive(Clone, Debug)]
pub struct RectSpec {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub paint: Paint,
}

impl RectSpec {
    pub fn raw(x: u16, y: u16, w: u16, h: u16, pixels: Vec<Rgb>) -> RectSpec {
        assert_eq!(pixels.len(), usize::from(w) * usize::from(h), "pixel count");
        RectSpec { x, y, w, h, paint: Paint::Raw(pixels) }
    }

    pub fn zlib(x: u16, y: u16, w: u16, h: u16, pixels: Vec<Rgb>) -> RectSpec {
        assert_eq!(pixels.len(), usize::from(w) * usize::from(h), "pixel count");
        RectSpec { x, y, w, h, paint: Paint::Zlib(pixels) }
    }

    pub fn solid(x: u16, y: u16, w: u16, h: u16, colour: Rgb) -> RectSpec {
        RectSpec::raw(x, y, w, h, vec![colour; usize::from(w) * usize::from(h)])
    }

    pub fn copy(x: u16, y: u16, w: u16, h: u16, src_x: u16, src_y: u16) -> RectSpec {
        RectSpec { x, y, w, h, paint: Paint::CopyRect { src_x, src_y } }
    }
}

/// The synthetic desktop of `tools/rfb_test_server.py` (`frame_rgb`): red
/// left half, blue right half, and a 40-row green block across columns
/// 100..220 (clipped to the screen) that moves down with `tick`.
pub fn scene(width: u16, height: u16, tick: u32) -> Vec<Rgb> {
    let (w, h) = (usize::from(width), usize::from(height));
    let block_y = 40 + (tick as usize * 7) % 120;
    let mut pixels = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let green = (block_y..block_y + 40).contains(&y) && (100..220).contains(&x);
            pixels.push(if green {
                GREEN
            } else if x < w / 2 {
                RED
            } else {
                BLUE
            });
        }
    }
    pixels
}

/// How the scene is sent in one update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SceneEncoding {
    /// One full-screen Raw rectangle.
    Raw,
    /// One full-screen ZLib rectangle.
    Zlib,
    /// Four horizontal bands, alternately Raw and ZLib, as an incremental
    /// update from a real server would be (`tiled_update_message`).
    Tiled,
}

/// One update carrying the whole scene.
pub fn scene_update(width: u16, height: u16, tick: u32, encoding: SceneEncoding) -> ServerStep {
    let pixels = scene(width, height, tick);
    let rects = match encoding {
        SceneEncoding::Raw => vec![RectSpec::raw(0, 0, width, height, pixels)],
        SceneEncoding::Zlib => vec![RectSpec::zlib(0, 0, width, height, pixels)],
        SceneEncoding::Tiled => {
            let tiles = 4u16;
            let band = height / tiles;
            (0..tiles)
                .map(|index| {
                    let y = index * band;
                    let h = if index < tiles - 1 { band } else { height - y };
                    let start = usize::from(y) * usize::from(width);
                    let piece = pixels[start..start + usize::from(h) * usize::from(width)].to_vec();
                    if index % 2 == 0 {
                        RectSpec::raw(0, y, width, h, piece)
                    } else {
                        RectSpec::zlib(0, y, width, h, piece)
                    }
                })
                .collect()
        }
    };
    ServerStep::Update(rects)
}

/// What the server does after the handshake, in order. Client messages are
/// recorded throughout, whatever step the script is on. When the script ends
/// the server keeps the connection open, recording, until the client leaves.
#[derive(Clone, Debug)]
pub enum ServerStep {
    /// Wait for an unanswered update request, then answer it with these
    /// rectangles. With `FakeConfig::merge_requests` the update answers
    /// every request outstanding at that moment.
    Update(Vec<RectSpec>),
    Bell,
    CutText(String),
    /// SetColourMapEntries with this many (black) colours.
    ColourMap(u16),
    /// Close the connection.
    Close,
    /// Wait for an update request, send half of a full-screen Raw
    /// rectangle, then close.
    CloseMidMessage,
    /// Wait until at least this many update requests are unanswered.
    WaitForRequests(u32),
    /// Wait until the test calls `Recorder::release`, once per `Gate`.
    Gate,
    /// Stop reading from the client (from the next message on), leaving the
    /// connection open, so the client's writes eventually block.
    StopReading,
    /// Close the connection with a reset (SO_LINGER 0) instead of a FIN.
    Reset,
}

/// VeNCrypt sub-types, as the server offers them.
pub const TLS_NONE: u32 = 257;
pub const TLS_VNC: u32 = 258;
pub const X509_NONE: u32 = 260;
pub const X509_VNC: u32 = 261;

/// The certificate and key the server presents for VeNCrypt X509*.
#[derive(Clone, Debug)]
pub struct CertKey {
    pub cert_der: Vec<u8>,
    /// PKCS#8.
    pub key_der: Vec<u8>,
    /// The certificate as PEM, for a CA file.
    pub cert_pem: String,
}

impl CertKey {
    /// A throwaway self-signed certificate (ECDSA P-256), valid for `names`
    /// as subject alternative names, with the first as its common name.
    pub fn self_signed(names: &[&str]) -> CertKey {
        let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        let mut params = rcgen::CertificateParams::new(names.clone()).expect("certificate params");
        let mut dn = rcgen::DistinguishedName::new();
        dn.push(rcgen::DnType::CommonName, names.first().cloned().unwrap_or_default());
        params.distinguished_name = dn;
        let key = rcgen::KeyPair::generate().expect("key pair");
        let cert = params.self_signed(&key).expect("self-signed certificate");
        CertKey { cert_der: cert.der().to_vec(), key_der: key.serialize_der(), cert_pem: cert.pem() }
    }

    /// SHA-256 of the DER certificate, as 64 lowercase hex digits.
    pub fn fingerprint(&self) -> String {
        Sha256::digest(&self.cert_der).iter().map(|b| format!("{b:02x}")).collect()
    }

    /// This certificate, presented by a server that holds `other`'s key
    /// instead of its own: an impostor replaying a public certificate.
    pub fn with_key_of(&self, other: &CertKey) -> CertKey {
        CertKey { key_der: other.key_der.clone(), ..self.clone() }
    }

    fn server_config(&self) -> Arc<rustls::ServerConfig> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(self.key_der.clone().into());
        let signing_key = provider.key_provider.load_private_key(key).expect("private key");
        // Not `with_single_cert`, which would refuse a key that does not
        // match the certificate, as `with_key_of` needs.
        let certified = rustls::sign::CertifiedKey::new(vec![self.cert_der.clone().into()], signing_key);
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("protocol versions")
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(Always(Arc::new(certified))));
        Arc::new(config)
    }
}

/// Presents the same certificate to every client.
#[derive(Debug)]
struct Always(Arc<rustls::sign::CertifiedKey>);

impl rustls::server::ResolvesServerCert for Always {
    fn resolve(&self, _hello: rustls::server::ClientHello<'_>) -> Option<Arc<rustls::sign::CertifiedKey>> {
        Some(self.0.clone())
    }
}

#[derive(Clone, Debug)]
pub struct FakeConfig {
    /// `Some`: offer VNC authentication with this password. `None`: offer
    /// no authentication (security type 1).
    pub password: Option<String>,
    /// `false` reproduces TigerVNC: after a failed SecurityResult it sends
    /// no reason and keeps the connection open.
    pub send_failure_reason: bool,
    /// The reason sent after a failed SecurityResult.
    pub failure_reason: String,
    /// Declare this reason length instead and send no reason bytes.
    pub declared_failure_reason_length: Option<u32>,
    pub width: u16,
    pub height: u16,
    pub name: String,
    pub script: Vec<ServerStep>,
    /// Answer every outstanding update request with one update, as
    /// libvncserver (and so krfb) does, instead of one update per request.
    pub merge_requests: bool,
    /// `Some`: offer VeNCrypt (19) instead, presenting this certificate.
    /// The inner authentication still follows `password`.
    pub vencrypt: Option<CertKey>,
    /// The VeNCrypt version the server announces.
    pub vencrypt_version: [u8; 2],
    /// The VeNCrypt sub-types the server offers.
    pub vencrypt_subtypes: Vec<u32>,

    // Handshake variations.
    /// What the server sends first.
    pub greeting: Vec<u8>,
    /// Hang up right after the greeting.
    pub close_after_greeting: bool,
    /// Send a security-type count of 0 with this reason.
    pub refuse: Option<String>,
    /// Offer exactly these security types instead of deriving them.
    pub security_types: Option<Vec<u8>>,
    /// Declare this name length in ServerInit and send no name bytes.
    pub declared_name_length: Option<u32>,
    /// Say nothing more once the VeNCrypt TLS handshake is done.
    pub stall_after_tls: bool,
}

impl Default for FakeConfig {
    fn default() -> FakeConfig {
        FakeConfig {
            password: Some(PASSWORD.to_string()),
            send_failure_reason: true,
            failure_reason: FAILURE_REASON.to_string(),
            declared_failure_reason_length: None,
            width: 320,
            height: 240,
            name: "smoke-desktop".to_string(),
            script: Vec::new(),
            merge_requests: false,
            vencrypt: None,
            vencrypt_version: [0, 2],
            vencrypt_subtypes: vec![X509_VNC],
            greeting: b"RFB 003.008\n".to_vec(),
            close_after_greeting: false,
            refuse: None,
            security_types: None,
            declared_name_length: None,
            stall_after_tls: false,
        }
    }
}

/// A client-to-server message, as received.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientMessage {
    SetPixelFormat([u8; 16]),
    SetEncodings(Vec<i32>),
    UpdateRequest { incremental: bool, x: u16, y: u16, w: u16, h: u16 },
    Key { keysym: u32, down: bool },
    Pointer { mask: u8, x: u16, y: u16 },
    CutText(String),
}

/// Everything the server saw.
#[derive(Clone, Debug, Default)]
pub struct Recorded {
    pub client_version: Option<String>,
    pub security_choice: Option<u8>,
    pub auth_response: Option<[u8; 16]>,
    /// Whether the DES response matched; `None` when no VNC auth ran.
    pub auth_ok: Option<bool>,
    pub client_init: Option<u8>,
    /// Client messages after ServerInit, in order.
    pub messages: Vec<ClientMessage>,
    /// The client closed its end (or reset it).
    pub client_closed: bool,
    /// Anything the server did not expect.
    pub error: Option<String>,
    /// The VeNCrypt sub-type the client chose.
    pub chosen_subtype: Option<u32>,
    /// The server completed a TLS handshake with the client.
    pub tls_established: bool,
    /// The server name the client sent in its TLS hello, if any.
    pub sni: Option<String>,
    /// Connections accepted.
    pub connections: u32,
    /// FramebufferUpdate messages sent by the script (including a partial
    /// one from `CloseMidMessage`).
    pub updates_sent: u32,
    /// The script ran to its end (or to a `Close`).
    pub script_done: bool,
}

impl Recorded {
    pub fn pixel_formats(&self) -> Vec<[u8; 16]> {
        self.messages
            .iter()
            .filter_map(|m| match m {
                ClientMessage::SetPixelFormat(pf) => Some(*pf),
                _ => None,
            })
            .collect()
    }

    /// The most recent pixel format the client asked for.
    pub fn pixel_format(&self) -> Option<[u8; 16]> {
        self.pixel_formats().last().copied()
    }

    /// The most recent encodings list.
    pub fn encodings(&self) -> Option<Vec<i32>> {
        self.messages.iter().rev().find_map(|m| match m {
            ClientMessage::SetEncodings(e) => Some(e.clone()),
            _ => None,
        })
    }

    pub fn update_requests(&self) -> Vec<(bool, u16, u16)> {
        self.messages
            .iter()
            .filter_map(|m| match *m {
                ClientMessage::UpdateRequest { incremental, w, h, .. } => Some((incremental, w, h)),
                _ => None,
            })
            .collect()
    }

    pub fn key_events(&self) -> Vec<(u32, bool)> {
        self.messages
            .iter()
            .filter_map(|m| match *m {
                ClientMessage::Key { keysym, down } => Some((keysym, down)),
                _ => None,
            })
            .collect()
    }

    pub fn pointer_events(&self) -> Vec<(u8, u16, u16)> {
        self.messages
            .iter()
            .filter_map(|m| match *m {
                ClientMessage::Pointer { mask, x, y } => Some((mask, x, y)),
                _ => None,
            })
            .collect()
    }

    pub fn cut_texts(&self) -> Vec<String> {
        self.messages
            .iter()
            .filter_map(|m| match m {
                ClientMessage::CutText(t) => Some(t.clone()),
                _ => None,
            })
            .collect()
    }
}

/// What the server tasks write into, shared with every `Recorder`.
struct Shared {
    recorded: Mutex<Recorded>,
    /// One permit per `Recorder::release`, taken by a `ServerStep::Gate`.
    gate: tokio::sync::Semaphore,
}

/// The server side's handle: no shutdown guard, so the server's own tasks
/// never keep it alive.
#[derive(Clone)]
struct Sink(Arc<Shared>);

impl Sink {
    fn update(&self, f: impl FnOnce(&mut Recorded)) {
        f(&mut self.0.recorded.lock().unwrap())
    }
}

/// Stops the server when the last `Recorder` clone is dropped: dropping the
/// sender wakes the server thread, which then drops its runtime and with it
/// the listener and every connection.
struct Shutdown(#[allow(dead_code)] tokio::sync::oneshot::Sender<()>);

/// A handle on what the server saw, readable from the test at any time.
/// The server runs for as long as any clone of it is alive.
#[derive(Clone)]
pub struct Recorder {
    shared: Arc<Shared>,
    _shutdown: Arc<Shutdown>,
}

impl Recorder {
    pub fn snapshot(&self) -> Recorded {
        self.shared.recorded.lock().unwrap().clone()
    }

    /// Let the script past one `ServerStep::Gate`.
    pub fn release(&self) {
        self.shared.gate.add_permits(1);
    }

    /// Wait (blocking, up to 5 s) until `done` holds, and return what was
    /// recorded. Panics on timeout, showing the recording.
    pub fn wait_until(&self, done: impl Fn(&Recorded) -> bool) -> Recorded {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let seen = self.snapshot();
            if done(&seen) {
                return seen;
            }
            assert!(Instant::now() < deadline, "fake server never reached the expected state: {seen:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// The DES response the server expects, computed independently of the
/// client's implementation so the check is a real oracle.
pub fn des_response(password: &str, challenge: &[u8; 16]) -> [u8; 16] {
    let mut key = [0u8; 8];
    for (k, c) in key.iter_mut().zip(password.chars()) {
        *k = (c as u32 as u8).reverse_bits();
    }
    let cipher = des::Des::new(GenericArray::from_slice(&key));
    let mut out = *challenge;
    for block in out.chunks_mut(8) {
        cipher.encrypt_block(GenericArray::from_mut_slice(block));
    }
    out
}

/// Start the server on 127.0.0.1 with an OS-chosen port. It accepts any
/// number of connections, each with the same configuration, and records them
/// all into the one `Recorder`. Dropping every clone of the `Recorder` stops
/// the server and closes its connections.
pub fn serve(config: FakeConfig) -> (u16, Recorder) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().unwrap().port();
    let shared = Arc::new(Shared { recorded: Mutex::new(Recorded::default()), gate: tokio::sync::Semaphore::new(0) });
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let recorder = Recorder { shared: shared.clone(), _shutdown: Arc::new(Shutdown(stop)) };
    let sink = Sink(shared);
    let config = Arc::new(config);
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
        runtime.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).expect("listener");
            let accept = async {
                loop {
                    let Ok((socket, _)) = listener.accept().await else { return };
                    sink.update(|r| r.connections += 1);
                    let (config, rec) = (config.clone(), sink.clone());
                    tokio::spawn(async move {
                        match handle(socket, &config, &rec).await {
                            Ok(()) => {}
                            Err(e) if is_disconnect(&e) => rec.update(|r| r.client_closed = true),
                            Err(e) => rec.update(|r| r.error = Some(e.to_string())),
                        }
                    });
                }
            };
            tokio::select! {
                _ = stopped => {}
                _ = accept => {}
            }
        });
        // Dropping the runtime here cancels every connection task.
    });
    (port, recorder)
}

fn is_disconnect(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
    )
}

/// TCP, or TLS on TCP once VeNCrypt has upgraded the connection.
trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

async fn handle(s: TcpStream, config: &FakeConfig, rec: &Sink) -> std::io::Result<()> {
    if config.script.iter().any(|step| matches!(step, ServerStep::Reset)) {
        s.set_zero_linger()?;
    }
    let mut s: Box<dyn Io> = Box::new(s);
    s.write_all(&config.greeting).await?;
    if config.close_after_greeting {
        return Ok(());
    }
    let mut version = [0u8; 12];
    s.read_exact(&mut version).await?;
    let version = String::from_utf8_lossy(&version).trim_end().to_string();
    rec.update(|r| r.client_version = Some(version));

    if let Some(reason) = &config.refuse {
        s.write_all(&[0]).await?;
        s.write_all(&(reason.len() as u32).to_be_bytes()).await?;
        s.write_all(reason.as_bytes()).await?;
        return wait_for_close(&mut s, rec).await;
    }

    let types = config.security_types.clone().unwrap_or_else(|| {
        if config.vencrypt.is_some() {
            vec![19]
        } else if config.password.is_some() {
            vec![2]
        } else {
            vec![1]
        }
    });
    s.write_all(&[types.len() as u8]).await?;
    s.write_all(&types).await?;
    let choice = s.read_u8().await?;
    rec.update(|r| r.security_choice = Some(choice));
    if !types.contains(&choice) {
        rec.update(|r| r.error = Some(format!("client chose security type {choice}, not offered")));
        return Ok(());
    }

    let vnc_auth = match choice {
        19 => {
            if let Some(cert) = &config.vencrypt {
                s.write_all(&config.vencrypt_version).await?;
                let mut version = [0u8; 2];
                s.read_exact(&mut version).await?;
                if version != [0, 2] {
                    s.write_all(&[1]).await?;
                    rec.update(|r| r.error = Some(format!("client chose VeNCrypt version {version:?}")));
                    return Ok(());
                }
                s.write_all(&[0]).await?;
                let mut offer = vec![config.vencrypt_subtypes.len() as u8];
                for subtype in &config.vencrypt_subtypes {
                    offer.extend_from_slice(&subtype.to_be_bytes());
                }
                s.write_all(&offer).await?;
                let subtype = s.read_u32().await?;
                rec.update(|r| r.chosen_subtype = Some(subtype));
                if !config.vencrypt_subtypes.contains(&subtype) {
                    s.write_all(&[0]).await?;
                    rec.update(|r| r.error = Some(format!("client chose sub-type {subtype}, not offered")));
                    return Ok(());
                }
                s.write_all(&[1]).await?;
                s.flush().await?;
                let acceptor = tokio_rustls::TlsAcceptor::from(cert.server_config());
                let tls = acceptor.accept(s).await?;
                let sni = tls.get_ref().1.server_name().map(str::to_string);
                rec.update(|r| {
                    r.tls_established = true;
                    r.sni = sni;
                });
                s = Box::new(tls);
                if config.stall_after_tls {
                    return wait_for_close(&mut s, rec).await;
                }
                // X509None and TLSNone carry no inner authentication.
                !matches!(subtype, X509_NONE | TLS_NONE) && config.password.is_some()
            } else {
                // No certificate: a null tunnel, so a test's own TlsUpgrade
                // can stand in for VeNCrypt. The inner auth follows the
                // password.
                config.password.is_some()
            }
        }
        2 => true,
        _ => false,
    };

    let ok = if vnc_auth {
        s.write_all(&CHALLENGE).await?;
        s.flush().await?;
        let mut response = [0u8; 16];
        s.read_exact(&mut response).await?;
        let expected = des_response(config.password.as_deref().unwrap_or(""), &CHALLENGE);
        let ok = response == expected;
        rec.update(|r| {
            r.auth_response = Some(response);
            r.auth_ok = Some(ok);
        });
        ok
    } else {
        true
    };

    s.write_all(&u32::from(!ok).to_be_bytes()).await?;
    if !ok {
        if config.send_failure_reason {
            match config.declared_failure_reason_length {
                Some(n) => s.write_all(&n.to_be_bytes()).await?,
                None => {
                    s.write_all(&(config.failure_reason.len() as u32).to_be_bytes()).await?;
                    s.write_all(config.failure_reason.as_bytes()).await?;
                }
            }
        }
        s.flush().await?;
        // Silent or not, keep the connection open until the client leaves.
        return wait_for_close(&mut s, rec).await;
    }

    let shared = s.read_u8().await?;
    rec.update(|r| r.client_init = Some(shared));

    let mut init = Vec::new();
    init.extend_from_slice(&config.width.to_be_bytes());
    init.extend_from_slice(&config.height.to_be_bytes());
    init.extend_from_slice(&PIXEL_FORMAT_BGRA);
    match config.declared_name_length {
        Some(n) => init.extend_from_slice(&n.to_be_bytes()),
        None => {
            init.extend_from_slice(&(config.name.len() as u32).to_be_bytes());
            init.extend_from_slice(config.name.as_bytes());
        }
    }
    s.write_all(&init).await?;
    s.flush().await?;

    session(s, config, rec).await
}

/// The pixel format the client last asked for, as the server packs it.
#[derive(Clone, Copy, Debug)]
struct WireFormat {
    bits: u8,
    max: [u32; 3],
    shift: [u32; 3],
}

impl WireFormat {
    fn from_bytes(pf: &[u8; 16]) -> WireFormat {
        let max = |i: usize| u32::from(u16::from_be_bytes([pf[i], pf[i + 1]]));
        WireFormat {
            bits: pf[0],
            max: [max(4), max(6), max(8)],
            shift: [u32::from(pf[10]), u32::from(pf[11]), u32::from(pf[12])],
        }
    }

    /// Little-endian, true-colour; each channel narrowed with rounding, as
    /// `pack` in tools/rfb_test_server.py does.
    fn pack(&self, pixels: &[Rgb], out: &mut Vec<u8>) {
        let size = usize::from(self.bits / 8);
        for rgb in pixels {
            let mut value = 0u32;
            for channel in 0..3 {
                let narrowed = (u32::from(rgb[channel]) * self.max[channel] + 127) / 255;
                value |= narrowed << self.shift[channel];
            }
            out.extend_from_slice(&value.to_le_bytes()[..size]);
        }
    }
}

/// What the reading half has seen that the script waits on.
struct ConnState {
    /// Update requests not yet answered.
    pending: u32,
    format: WireFormat,
    /// The client has gone.
    closed: bool,
    /// `ServerStep::StopReading` has run.
    stop_reading: bool,
}

struct Conn {
    state: Mutex<ConnState>,
    changed: tokio::sync::Notify,
}

impl Conn {
    /// Wait until `ready` holds. False if the client left first.
    async fn wait(&self, ready: impl Fn(&ConnState) -> bool) -> bool {
        loop {
            // Registered before the check, so a change in between still wakes it.
            let changed = self.changed.notified();
            {
                let state = self.state.lock().unwrap();
                if ready(&state) {
                    return true;
                }
                if state.closed {
                    return false;
                }
            }
            changed.await;
        }
    }

    /// Wait for a request and mark it (or, merging, all of them) answered.
    /// Returns the format to answer in, or `None` if the client left.
    async fn take_request(&self, merge: bool) -> Option<WireFormat> {
        if !self.wait(|s| s.pending > 0).await {
            return None;
        }
        let mut state = self.state.lock().unwrap();
        state.pending = if merge { 0 } else { state.pending - 1 };
        Some(state.format)
    }
}

/// After ServerInit: record every client message on one task while the
/// script runs on this one.
async fn session(s: Box<dyn Io>, config: &FakeConfig, rec: &Sink) -> std::io::Result<()> {
    let (mut reader, mut writer) = tokio::io::split(s);
    let conn = Arc::new(Conn {
        state: Mutex::new(ConnState { pending: 0, format: WireFormat::from_bytes(&PIXEL_FORMAT_BGRA),
            closed: false,
            stop_reading: false,
        }),
        changed: tokio::sync::Notify::new(),
    });

    let reading = {
        let (conn, rec) = (conn.clone(), rec.clone());
        tokio::spawn(async move {
            let outcome = loop {
                if conn.state.lock().unwrap().stop_reading {
                    // Hold the connection open and never read again.
                    std::future::pending::<()>().await;
                }
                match read_client_message(&mut reader).await {
                    Ok(Some(message)) => {
                        {
                            let mut state = conn.state.lock().unwrap();
                            match &message {
                                ClientMessage::SetPixelFormat(pf) => state.format = WireFormat::from_bytes(pf),
                                ClientMessage::UpdateRequest { .. } => state.pending += 1,
                                _ => {}
                            }
                        }
                        rec.update(|r| r.messages.push(message));
                        conn.changed.notify_waiters();
                    }
                    Ok(None) => break Ok(()),
                    Err(e) => break Err(e),
                }
            };
            conn.state.lock().unwrap().closed = true;
            conn.changed.notify_waiters();
            match outcome {
                Ok(()) => rec.update(|r| r.client_closed = true),
                Err(e) if is_disconnect(&e) => rec.update(|r| r.client_closed = true),
                Err(e) => rec.update(|r| r.error = Some(e.to_string())),
            }
        })
    };

    let mut deflater = flate2::Compress::new(flate2::Compression::default(), true);
    for step in &config.script {
        match step {
            ServerStep::Update(rects) => {
                let Some(format) = conn.take_request(config.merge_requests).await else { break };
                let message = update_message(rects, &format, &mut deflater);
                writer.write_all(&message).await?;
                writer.flush().await?;
                rec.update(|r| r.updates_sent += 1);
            }
            ServerStep::Bell => {
                writer.write_all(&[2]).await?;
                writer.flush().await?;
            }
            ServerStep::CutText(text) => {
                // ServerCutText is Latin-1.
                let bytes: Vec<u8> = text.chars().map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?')).collect();
                let mut message = vec![3, 0, 0, 0];
                message.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
                message.extend_from_slice(&bytes);
                writer.write_all(&message).await?;
                writer.flush().await?;
            }
            ServerStep::ColourMap(count) => {
                let mut message = vec![1, 0, 0, 0];
                message.extend_from_slice(&count.to_be_bytes());
                message.resize(message.len() + 6 * usize::from(*count), 0);
                writer.write_all(&message).await?;
                writer.flush().await?;
            }
            ServerStep::WaitForRequests(n) => {
                if !conn.wait(|s| s.pending >= *n).await {
                    break;
                }
            }
            ServerStep::Gate => {
                let permit = rec.0.gate.acquire().await.expect("gate semaphore is never closed");
                permit.forget();
            }
            ServerStep::StopReading => conn.state.lock().unwrap().stop_reading = true,
            ServerStep::Reset => {
                rec.update(|r| r.script_done = true);
                // Both halves must go for the socket to close; with SO_LINGER
                // 0 (set in `handle`) the close is a reset.
                reading.abort();
                let _ = reading.await;
                drop(writer);
                return Ok(());
            }
            ServerStep::Close => {
                rec.update(|r| r.script_done = true);
                let _ = writer.shutdown().await;
                reading.abort();
                return Ok(());
            }
            ServerStep::CloseMidMessage => {
                let Some(format) = conn.take_request(config.merge_requests).await else { break };
                let pixels = vec![RED; usize::from(config.width) * usize::from(config.height)];
                let rects = [RectSpec::raw(0, 0, config.width, config.height, pixels)];
                let message = update_message(&rects, &format, &mut deflater);
                writer.write_all(&message[..message.len() / 2]).await?;
                writer.flush().await?;
                rec.update(|r| {
                    r.updates_sent += 1;
                    r.script_done = true;
                });
                let _ = writer.shutdown().await;
                reading.abort();
                return Ok(());
            }
        }
    }
    rec.update(|r| r.script_done = true);
    // Keep the connection, recording, until the client leaves.
    let _ = reading.await;
    Ok(())
}

/// A FramebufferUpdate carrying `rects`, packed in `format`.
fn update_message(rects: &[RectSpec], format: &WireFormat, deflater: &mut flate2::Compress) -> Vec<u8> {
    let mut out = vec![0, 0];
    out.extend_from_slice(&(rects.len() as u16).to_be_bytes());
    for rect in rects {
        for n in [rect.x, rect.y, rect.w, rect.h] {
            out.extend_from_slice(&n.to_be_bytes());
        }
        match &rect.paint {
            Paint::Raw(pixels) => {
                out.extend_from_slice(&0i32.to_be_bytes());
                format.pack(pixels, &mut out);
            }
            Paint::Zlib(pixels) => {
                out.extend_from_slice(&6i32.to_be_bytes());
                let mut raw = Vec::new();
                format.pack(pixels, &mut raw);
                let payload = deflate(deflater, &raw);
                out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
                out.extend_from_slice(&payload);
            }
            Paint::CopyRect { src_x, src_y } => {
                out.extend_from_slice(&1i32.to_be_bytes());
                out.extend_from_slice(&src_x.to_be_bytes());
                out.extend_from_slice(&src_y.to_be_bytes());
            }
        }
    }
    out
}

/// Compress `data` on the connection's stream and sync-flush it, as
/// `compressor.compress(raw) + compressor.flush(zlib.Z_SYNC_FLUSH)` does.
fn deflate(deflater: &mut flate2::Compress, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 2 + 64);
    let mut input = data;
    loop {
        if out.capacity() - out.len() < 64 {
            out.reserve(out.capacity().max(4096));
        }
        let before = deflater.total_in();
        deflater.compress_vec(input, &mut out, flate2::FlushCompress::Sync).expect("deflate");
        input = &input[(deflater.total_in() - before) as usize..];
        // The flush is complete once it stops filling the output.
        if input.is_empty() && out.len() < out.capacity() {
            return out;
        }
    }
}

/// Read until the client closes its end, then record that it did.
async fn wait_for_close(s: &mut (impl AsyncRead + Unpin + ?Sized), rec: &Sink) -> std::io::Result<()> {
    let mut sink = [0u8; 256];
    while s.read(&mut sink).await? > 0 {}
    rec.update(|r| r.client_closed = true);
    Ok(())
}

/// One client message, or `None` at a clean end of stream.
async fn read_client_message(s: &mut (impl AsyncRead + Unpin + ?Sized)) -> std::io::Result<Option<ClientMessage>> {
    let kind = match s.read_u8().await {
        Ok(k) => k,
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    };
    let message = match kind {
        0 => {
            let mut body = [0u8; 19];
            s.read_exact(&mut body).await?;
            ClientMessage::SetPixelFormat(body[3..].try_into().unwrap())
        }
        2 => {
            s.read_u8().await?;
            let count = s.read_u16().await?;
            let mut encodings = Vec::with_capacity(usize::from(count));
            for _ in 0..count {
                encodings.push(s.read_i32().await?);
            }
            ClientMessage::SetEncodings(encodings)
        }
        3 => {
            let incremental = s.read_u8().await? != 0;
            let (x, y, w, h) = (s.read_u16().await?, s.read_u16().await?, s.read_u16().await?, s.read_u16().await?);
            ClientMessage::UpdateRequest { incremental, x, y, w, h }
        }
        4 => {
            let down = s.read_u8().await? != 0;
            s.read_u16().await?;
            ClientMessage::Key { keysym: s.read_u32().await?, down }
        }
        5 => ClientMessage::Pointer { mask: s.read_u8().await?, x: s.read_u16().await?, y: s.read_u16().await? },
        6 => {
            let mut pad = [0u8; 3];
            s.read_exact(&mut pad).await?;
            let n = s.read_u32().await? as usize;
            let mut text = vec![0u8; n];
            s.read_exact(&mut text).await?;
            // ClientCutText is Latin-1.
            ClientMessage::CutText(text.iter().map(|&b| char::from(b)).collect())
        }
        other => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("unknown client message type {other}"),
            ))
        }
    };
    Ok(Some(message))
}
