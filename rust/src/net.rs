//! The network thread: owns the socket, the parser, the request pipeline and
//! the framebuffer's contents, and talks to the UI through two channels.
//!
//! `connect` spawns a `std::thread` running a single-threaded tokio runtime.
//! The UI sends `Command`s (from synchronous code, since the sender never
//! blocks) and receives `NetEvent`s on a `std::sync::mpsc` channel; `wake` is
//! called after every event so the UI's event loop can notice. Whatever
//! happens, the last event is exactly one `NetEvent::Closed`.
//!
//! The session loop is a `select!` over commands, socket reads and the
//! pipeline's deadline. Reads are pushed into the incremental parser, so a
//! message that is still arriving is never half-consumed, and nothing ever
//! has to time out part-way through a rectangle.

use std::any::Any;
use std::net::SocketAddr;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot, Notify};

use crate::error::ClientError;
use crate::protocol::framebuffer::Framebuffer;
use crate::protocol::messages::{client_cut_text, set_pixel_format, update_request};
use crate::protocol::parser::{Parser, ServerMessage};
use crate::protocol::pipeline::{Action, MessageKind, Pipeline, PIPELINE_DEPTH};
use crate::protocol::pixel::{PixelFormat, DEPTHS};
use crate::security::tls::{AskFn, CertInfo, RustlsUpgrade, TlsPolicy, TrustAnswer};
use crate::security::{handshake, ServerInit, Stream};

/// Bounds the TCP connect and the whole handshake, not counting time spent
/// waiting for the person to answer a trust prompt.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long closing the stream may wait, for a TLS peer that never answers
/// the shutdown.
pub const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long `Connection::stop` waits for the thread before leaving it.
const STOP_TIMEOUT: Duration = Duration::from_secs(2);
const READ_BUFFER: usize = 64 * 1024;

const HANDSHAKE_TIMEOUT: &str = "the server stopped answering during the connection handshake (15s)";

/// Where to connect, and how. `Debug` never shows the password.
#[derive(Clone)]
pub struct ConnectParams {
    pub host: String,
    pub port: u16,
    pub password: Option<String>,
    pub tls: TlsPolicy,
    /// Bits per pixel to ask for: 8, 16 or 32.
    pub bits: u8,
}

/// What the UI asks of the network thread. `Debug` shows only the size of
/// typed bytes and clipboard text, never their contents.
pub enum Command {
    /// Bytes to write as they are: key and pointer events.
    Send(Vec<u8>),
    /// Ask for the whole screen again.
    Refresh,
    /// Switch colour depth, once updates in flight have arrived. A depth
    /// already in use, or one that does not exist, is ignored.
    SetDepth(u8),
    /// The local clipboard, for the server.
    CutText(String),
    Stop,
}

impl std::fmt::Debug for ConnectParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectParams")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("tls", &self.tls)
            .field("bits", &self.bits)
            .finish()
    }
}

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Command::Send(bytes) => write!(f, "Send({} bytes)", bytes.len()),
            Command::Refresh => write!(f, "Refresh"),
            Command::SetDepth(bits) => write!(f, "SetDepth({bits})"),
            Command::CutText(text) => write!(f, "CutText({} chars)", text.chars().count()),
            Command::Stop => write!(f, "Stop"),
        }
    }
}

/// What the network thread tells the UI.
pub enum NetEvent {
    /// Only a person can decide whether to trust this certificate. Answer
    /// with `send`; dropping the sender rejects it.
    TrustPrompt(CertInfo, oneshot::Sender<TrustAnswer>),
    Connected { width: u16, height: u16, name: String, framebuffer: Arc<Mutex<Framebuffer>> },
    /// The framebuffer changed (or was cleared for a new format).
    Frame,
    /// The server's clipboard.
    CutText(String),
    Bell,
    /// The connection is over; always the last event.
    Closed(Result<(), ClientError>),
}

/// The UI's side of a connection.
pub struct Connection {
    pub commands: mpsc::UnboundedSender<Command>,
    pub events: std::sync::mpsc::Receiver<NetEvent>,
    thread: Option<JoinHandle<()>>,
    /// Disconnects when the thread ends, however it ends.
    finished: std::sync::mpsc::Receiver<()>,
}

impl Connection {
    /// Ask the thread to stop and wait up to two seconds for it. A thread
    /// that does not finish in time is left to finish on its own.
    pub fn stop(self) {
        let _ = self.commands.send(Command::Stop);
        let finished = matches!(
            self.finished.recv_timeout(STOP_TIMEOUT),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) | Ok(())
        );
        if finished {
            if let Some(thread) = self.thread {
                let _ = thread.join();
            }
        }
    }
}

/// Connect in the background. Never panics; every outcome, including a
/// failure to start the thread, ends with exactly one `NetEvent::Closed`.
pub fn connect(params: ConnectParams, wake: Box<dyn Fn() + Send>) -> Connection {
    connect_with_timeout(params, wake, CONNECT_TIMEOUT)
}

/// `connect` with a different connection timeout, for tests. The timeout
/// message still names the real 15 s bound.
#[doc(hidden)]
pub fn connect_with_timeout(params: ConnectParams, wake: Box<dyn Fn() + Send>, timeout: Duration) -> Connection {
    connect_with_hooks(params, wake, TestHooks { timeout, resolve: None })
}

/// Resolves a host name to addresses; runs on the blocking pool, as tokio's
/// own resolver does.
#[doc(hidden)]
pub type Resolver = Arc<dyn Fn(&str, u16) -> std::io::Result<Vec<SocketAddr>> + Send + Sync>;

/// Test-only knobs. Not part of the API.
#[doc(hidden)]
#[derive(Clone)]
pub struct TestHooks {
    pub timeout: Duration,
    /// Replaces the system resolver, so a test can make a lookup hang.
    pub resolve: Option<Resolver>,
}

/// `connect` with test hooks.
#[doc(hidden)]
pub fn connect_with_hooks(params: ConnectParams, wake: Box<dyn Fn() + Send>, hooks: TestHooks) -> Connection {
    let (commands, command_rx) = mpsc::unbounded_channel();
    let (event_tx, events) = std::sync::mpsc::channel();
    let (finished_tx, finished) = std::sync::mpsc::channel::<()>();
    let emitter = Emitter { events: event_tx, wake: Arc::new(Mutex::new(wake)) };

    let thread_emitter = emitter.clone();
    let spawned = std::thread::Builder::new().name("vnc-network".to_string()).spawn(move || {
        let _finished = finished_tx;
        let outcome = catch_unwind(AssertUnwindSafe(|| run(params, command_rx, &thread_emitter, hooks)))
            .unwrap_or_else(|panic| {
                Err(ClientError::Io(std::io::Error::other(format!(
                    "the network thread failed: {}",
                    panic_message(panic.as_ref())
                ))))
            });
        thread_emitter.send(NetEvent::Closed(outcome));
    });
    let thread = match spawned {
        Ok(thread) => Some(thread),
        Err(e) => {
            emitter.send(NetEvent::Closed(Err(ClientError::Io(e))));
            None
        }
    };
    // Only the thread may hold the event sender now, so the channel
    // disconnects once it has sent `Closed`.
    drop(emitter);
    Connection { commands, events, thread, finished }
}

fn panic_message(panic: &(dyn Any + Send)) -> String {
    if let Some(text) = panic.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = panic.downcast_ref::<String>() {
        text.clone()
    } else {
        "unknown panic".to_string()
    }
}

/// Sends events and wakes the UI after each.
#[derive(Clone)]
struct Emitter {
    events: std::sync::mpsc::Sender<NetEvent>,
    wake: Arc<Mutex<Box<dyn Fn() + Send>>>,
}

impl Emitter {
    /// False if the UI has gone.
    fn send(&self, event: NetEvent) -> bool {
        if self.events.send(event).is_err() {
            return false;
        }
        (self.wake.lock().unwrap_or_else(PoisonError::into_inner))();
        true
    }
}

fn run(
    params: ConnectParams,
    mut commands: mpsc::UnboundedReceiver<Command>,
    emit: &Emitter,
    hooks: TestHooks,
) -> Result<(), ClientError> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let outcome = runtime.block_on(async {
        let mut queued = Vec::new();
        let Some((mut stream, init)) = establish(&params, &mut commands, &mut queued, emit, &hooks).await? else {
            return Ok(()); // stopped while connecting
        };
        let outcome = session(&mut stream, init, params.bits, commands, queued, emit).await;
        if !matches!(outcome, Ok(Close::Abrupt)) {
            // Bounded: a TLS peer may never answer the shutdown.
            let _ = tokio::time::timeout(CLOSE_TIMEOUT, stream.shutdown()).await;
        }
        outcome.map(|_| ())
    });
    // Not a plain drop: that waits for blocking-pool work to finish, and a
    // name lookup (getaddrinfo) abandoned by the timeout or by Stop can hang
    // for as long as the system resolver likes. Leave it behind instead.
    runtime.shutdown_background();
    outcome
}

/// The connection deadline, paused while a trust prompt awaits an answer:
/// that time is the person's, not the server's.
#[derive(Default)]
struct PromptClock {
    state: Mutex<ClockState>,
    /// Signalled when a prompt is answered, so the deadline is re-armed.
    resumed: Notify,
}

#[derive(Default)]
struct ClockState {
    paused: Duration,
    since: Option<Instant>,
}

impl PromptClock {
    fn state(&self) -> MutexGuard<'_, ClockState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stop the clock until the returned guard is dropped.
    fn pause(self: &Arc<Self>) -> Paused {
        self.state().since = Some(Instant::now());
        Paused(self.clone())
    }

    /// `None` while paused.
    fn deadline(&self, start: Instant, timeout: Duration) -> Option<Instant> {
        let state = self.state();
        match state.since {
            Some(_) => None,
            None => Some(start + timeout + state.paused),
        }
    }
}

struct Paused(Arc<PromptClock>);

impl Drop for Paused {
    fn drop(&mut self) {
        {
            let mut state = self.0.state();
            if let Some(since) = state.since.take() {
                state.paused += since.elapsed();
            }
        }
        self.0.resumed.notify_one();
    }
}

/// Asks the UI through a `TrustPrompt` event, with the clock paused.
fn ask_the_ui(emit: Emitter, clock: Arc<PromptClock>) -> AskFn {
    Box::new(move |info| {
        let (emit, clock) = (emit.clone(), clock.clone());
        Box::pin(async move {
            let _paused = clock.pause();
            let (answer, reply) = oneshot::channel();
            if !emit.send(NetEvent::TrustPrompt(info, answer)) {
                return TrustAnswer::Reject;
            }
            reply.await.unwrap_or(TrustAnswer::Reject)
        })
    })
}

async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await,
        None => std::future::pending().await,
    }
}

fn connect_error(e: std::io::Error) -> ClientError {
    if e.kind() == std::io::ErrorKind::ConnectionRefused {
        ClientError::Refused
    } else {
        ClientError::Io(e)
    }
}

async fn open_tcp(host: &str, port: u16, resolve: Option<Resolver>) -> std::io::Result<tokio::net::TcpStream> {
    let Some(resolve) = resolve else {
        return tokio::net::TcpStream::connect((host, port)).await;
    };
    let host = host.to_string();
    let addresses = tokio::task::spawn_blocking(move || resolve(&host, port)).await.map_err(std::io::Error::other)??;
    tokio::net::TcpStream::connect(&addresses[..]).await
}

/// TCP connect and handshake, within the timeout. `Ok(None)` means the UI
/// asked to stop. Other commands that arrive meanwhile are kept in `queued`.
async fn establish(
    params: &ConnectParams,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    queued: &mut Vec<Command>,
    emit: &Emitter,
    hooks: &TestHooks,
) -> Result<Option<(Stream, ServerInit)>, ClientError> {
    let timeout = hooks.timeout;
    let clock = Arc::new(PromptClock::default());
    // Always offered: it only runs if the server picks VeNCrypt. Built first
    // so a bad CA file fails before any connection is made.
    let mut upgrade = RustlsUpgrade::new(params.tls.clone(), ask_the_ui(emit.clone(), clock.clone()))?;
    let attempt = async {
        let tcp = open_tcp(&params.host, params.port, hooks.resolve.clone()).await.map_err(connect_error)?;
        // Input events are small and latency matters more than packing.
        let _ = tcp.set_nodelay(true);
        handshake(Box::new(tcp), &params.host, params.password.as_deref(), params.bits, &mut upgrade).await
    };
    tokio::pin!(attempt);

    let start = Instant::now();
    loop {
        let deadline = clock.deadline(start, timeout);
        let resumed = clock.resumed.notified();
        tokio::select! {
            biased;
            command = commands.recv() => match command {
                None | Some(Command::Stop) => return Ok(None),
                Some(other) => queued.push(other),
            },
            outcome = &mut attempt => return outcome.map(Some),
            _ = sleep_until(deadline) => {
                // Recomputed: a prompt may have paused the clock meanwhile.
                if clock.deadline(start, timeout).is_some_and(|at| Instant::now() >= at) {
                    return Err(ClientError::Timeout(HANDSHAKE_TIMEOUT.to_string()));
                }
            }
            _ = resumed => {}
        }
    }
}

enum Flow {
    Continue,
    Stop,
}

/// How a session ended without error.
enum Close {
    /// Shut the stream down politely (bounded by `CLOSE_TIMEOUT`).
    Graceful,
    /// Stopped while a write was blocked: the peer is not reading, so a TLS
    /// close_notify would only block too. Just drop the socket.
    Abrupt,
}

/// A reset or broken connection mid-session is the server going away, the
/// same as a clean end of stream.
fn session_io(e: std::io::Error) -> ClientError {
    use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset};
    match e.kind() {
        ConnectionReset | ConnectionAborted | BrokenPipe => ClientError::ConnectionClosed,
        _ => ClientError::from(e),
    }
}

/// The protocol state of a connected session.
struct Session<'a> {
    emit: &'a Emitter,
    framebuffer: Arc<Mutex<Framebuffer>>,
    parser: Parser,
    pipeline: Pipeline,
    width: u16,
    height: u16,
    /// The depth most recently asked for, applied or still pending.
    bits: u8,
    /// Written and flushed once per loop iteration.
    out: Vec<u8>,
}

impl Session<'_> {
    fn framebuffer(&self) -> MutexGuard<'_, Framebuffer> {
        self.framebuffer.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn perform(&mut self, actions: Vec<Action>) -> Result<(), ClientError> {
        for action in actions {
            match action {
                Action::Request { incremental } => {
                    self.out.extend_from_slice(&update_request(incremental, self.width, self.height))
                }
                Action::SetFormat(bits) => {
                    let format = PixelFormat::for_bits(bits).map_err(ClientError::Unsupported)?;
                    self.out.extend_from_slice(&set_pixel_format(&format));
                    self.framebuffer().set_format(format);
                    self.parser.set_bytes_per_pixel(format.bytes_per_pixel());
                    self.emit.send(NetEvent::Frame); // so the UI clears
                }
            }
        }
        Ok(())
    }

    fn on_message(&mut self, message: ServerMessage) -> Result<(), ClientError> {
        let kind = match message {
            ServerMessage::FramebufferUpdate(rects) => {
                let has_data = {
                    let mut framebuffer = self.framebuffer();
                    framebuffer.apply(&rects)?;
                    framebuffer.has_data()
                };
                self.emit.send(NetEvent::Frame);
                let actions = self.pipeline.on_message(MessageKind::Update, has_data, Instant::now());
                return self.perform(actions);
            }
            ServerMessage::CutText(text) => {
                self.emit.send(NetEvent::CutText(text));
                MessageKind::Other
            }
            ServerMessage::Bell => {
                self.emit.send(NetEvent::Bell);
                MessageKind::Other
            }
            ServerMessage::SetColourMap => MessageKind::Other, // true colour only
        };
        let actions = self.pipeline.on_message(kind, false, Instant::now());
        self.perform(actions)
    }

    fn on_command(&mut self, command: Command) -> Result<Flow, ClientError> {
        match command {
            Command::Send(bytes) => self.out.extend_from_slice(&bytes),
            Command::Refresh => {
                let actions = self.pipeline.request_refresh();
                self.perform(actions)?;
            }
            Command::SetDepth(bits) => {
                if bits != self.bits && DEPTHS.contains(&bits) {
                    self.bits = bits;
                    self.pipeline.request_switch(bits);
                }
            }
            Command::CutText(text) => self.out.extend_from_slice(&client_cut_text(&text)),
            Command::Stop => return Ok(Flow::Stop),
        }
        Ok(Flow::Continue)
    }
}

async fn session(
    stream: &mut Stream,
    init: ServerInit,
    bits: u8,
    mut commands: mpsc::UnboundedReceiver<Command>,
    queued: Vec<Command>,
    emit: &Emitter,
) -> Result<Close, ClientError> {
    let format = PixelFormat::for_bits(bits).map_err(ClientError::Unsupported)?;
    let framebuffer = Arc::new(Mutex::new(Framebuffer::new(init.width, init.height, format)));
    emit.send(NetEvent::Connected {
        width: init.width,
        height: init.height,
        name: init.name,
        framebuffer: framebuffer.clone(),
    });
    let mut s = Session {
        emit,
        framebuffer,
        parser: Parser::new(format.bytes_per_pixel()),
        pipeline: Pipeline::new(PIPELINE_DEPTH, Instant::now()),
        width: init.width,
        height: init.height,
        bits,
        out: Vec::new(),
    };
    let actions = s.pipeline.start();
    s.perform(actions)?;
    for command in queued {
        if let Flow::Stop = s.on_command(command)? {
            return Ok(Close::Graceful);
        }
    }

    let mut buf = Vec::with_capacity(READ_BUFFER);
    loop {
        // Write what is pending, still taking commands: a server that has
        // stopped reading must not keep Stop waiting. Commands that arrive
        // meanwhile add to a fresh buffer, written next, so order holds.
        while !s.out.is_empty() {
            let pending = std::mem::take(&mut s.out);
            let write = async {
                stream.write_all(&pending).await?;
                stream.flush().await
            };
            tokio::pin!(write);
            loop {
                tokio::select! {
                    biased;
                    written = &mut write => {
                        written.map_err(session_io)?;
                        break;
                    }
                    command = commands.recv() => {
                        let Some(command) = command else { return Ok(Close::Abrupt) };
                        if let Flow::Stop = s.on_command(command)? {
                            return Ok(Close::Abrupt);
                        }
                    }
                }
            }
        }
        let deadline = s.pipeline.deadline();
        tokio::select! {
            // Commands first: a command already queued is handled before
            // whatever the server sent after it, and Stop is never starved.
            biased;
            command = commands.recv() => {
                // A dropped sender means the UI is gone: stop.
                let Some(command) = command else { return Ok(Close::Graceful) };
                if let Flow::Stop = s.on_command(command)? {
                    return Ok(Close::Graceful);
                }
            }
            read = stream.read_buf(&mut buf) => {
                if read.map_err(session_io)? == 0 {
                    return Err(ClientError::ConnectionClosed);
                }
                s.parser.push(&buf);
                buf.clear();
                while let Some(message) = s.parser.next_message()? {
                    s.on_message(message)?;
                }
            }
            _ = sleep_until(deadline), if deadline.is_some() => {
                let actions = s.pipeline.on_deadline(Instant::now())?;
                s.perform(actions)?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_never_shows_the_password() {
        let params = ConnectParams {
            host: "example.org".to_string(),
            port: 5901,
            password: Some("hunter2-secret".to_string()),
            tls: TlsPolicy::default(),
            bits: 16,
        };
        let text = format!("{params:?}");
        assert!(!text.contains("hunter2-secret"), "{text}");
        assert!(text.contains("<redacted>") && text.contains("example.org") && text.contains("5901"), "{text}");
        let none = format!("{:?}", ConnectParams { password: None, ..params });
        assert!(none.contains("password: None"), "{none}");
    }

    #[test]
    fn debug_output_never_shows_typed_bytes_or_clipboard_text() {
        let sent = format!("{:?}", Command::Send(b"typed-secret".to_vec()));
        assert!(!sent.contains("116") && !sent.contains("typed-secret"), "{sent}"); // 116 = b't'
        assert!(sent.contains("12 bytes"), "{sent}");
        let text = format!("{:?}", Command::CutText("clipboard-secret \u{e9}".to_string()));
        assert!(!text.contains("clipboard-secret"), "{text}");
        assert!(text.contains("18 chars"), "{text}");
        assert_eq!(format!("{:?}", Command::SetDepth(8)), "SetDepth(8)");
        assert_eq!(format!("{:?}", Command::Refresh), "Refresh");
        assert_eq!(format!("{:?}", Command::Stop), "Stop");
    }
}
