//! The interactive session: the network thread, the window, input, the
//! clipboard and auto refresh, all driven from the UI thread. The equivalent
//! of `run()` and `pump_ui()` in `vnc_client.py`.
//!
//! The loop never spins: it sleeps in `SDL_WaitEventTimeout` until the next
//! thing it has to do (a typing tick, a clipboard poll, an auto refresh, at
//! most [`MAX_WAIT`] away), and the network thread pushes a [`WakeEvent`]
//! after every event it sends, so frames and clipboard text are handled as
//! they arrive. The window is drawn only when a frame arrived or something
//! else changed what it shows, and never while minimised.
//!
//! Whatever way the session ends, the desktop gets its keyboard shortcuts
//! back and the network thread is stopped.

use std::sync::mpsc::TryRecvError;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use sdl2::event::{Event, WindowEvent};
use sdl2::{EventPump, EventSubsystem, Sdl, VideoSubsystem};

use crate::clipboard::{ClipboardSync, LocalClipboard, SdlClipboard, MAX_BYTES};
use crate::error::ClientError;
use crate::input::{
    from_sdl, keysyms_for_text, AutoRefresh, InputTranslator, PendingText, AUTO_REFRESH_DELAY,
    PERIODIC_REFRESH,
};
use crate::log::SessionLog;
use crate::net::{self, Command, ConnectParams, Connection, NetEvent};
use crate::protocol::framebuffer::Framebuffer;
use crate::protocol::messages::key_event;
use crate::protocol::pixel::mode_name;
use crate::security::tls::{CertInfo, TrustAnswer};
use crate::shortcuts::ShortcutBlocker;
use crate::ui::geometry::screen_layout;
use crate::ui::window::Window;

/// How often queued clipboard text is typed: once a frame, as `UI_INTERVAL`.
pub const TYPING_TICK: Duration = Duration::from_millis(16);
/// Keys typed per tick, as `TYPED_PER_TICK` in Python.
pub const TYPED_PER_TICK: usize = 4;
/// How often the local clipboard is polled: `CLIPBOARD_TICKS` (20) frames.
pub const CLIPBOARD_POLL: Duration = Duration::from_millis(333);
/// The longest the loop sleeps without being woken.
pub const MAX_WAIT: Duration = Duration::from_millis(100);

/// The custom SDL event the network thread pushes to wake the UI thread. It
/// carries nothing; the loop just reads the network channel when it wakes.
pub struct WakeEvent;

/// The wake event, as pushed. Registered with
/// `EventSubsystem::register_custom_event::<WakeEvent>()` by the first
/// session in the process, so other code can tell it apart with
/// `Event::as_user_event_type`.
pub const WAKE_EVENT: WakeEvent = WakeEvent;

static WAKE_REGISTERED: OnceLock<Result<(), String>> = OnceLock::new();

/// Register [`WakeEvent`], once per process: rust-sdl2 keeps custom event
/// types in a process-wide table that refuses a second registration, and
/// SDL never reuses an event number, so one registration outlives `SDL_Quit`.
fn register_wake(events: &EventSubsystem) -> Result<(), String> {
    WAKE_REGISTERED.get_or_init(|| events.register_custom_event::<WakeEvent>()).clone()
}

/// What the session asks of its caller.
pub struct Hooks<'a> {
    /// Ask a person about a certificate no policy could decide on. Called on
    /// the UI thread before the window exists, with no event pump held, so
    /// it may run a dialog of its own.
    pub prompt: &'a mut dyn FnMut(&CertInfo) -> TrustAnswer,
    /// The server accepted us; called before the window opens.
    pub on_connected: &'a mut dyn FnMut(),
    /// The person chose a new colour depth.
    pub on_colours: &'a mut dyn FnMut(u8),
    /// The person chose a new screen placement.
    pub on_screen: &'a mut dyn FnMut(&str),
}

/// Replacements for the desktop pieces a test cannot use. Not part of the API.
#[doc(hidden)]
pub struct TestPlatform {
    /// Stands in for kglobalaccel; also selects the software renderer.
    pub blocker: Box<dyn ShortcutBlocker>,
    /// Stands in for the SDL clipboard when given.
    pub clipboard: Option<Box<dyn LocalClipboard>>,
}

/// Connect, open the window once the server accepts, and run the session
/// until the person disconnects or closes the window (`Ok`) or the
/// connection ends (its result).
pub fn run(
    sdl: &Sdl,
    video: &VideoSubsystem,
    params: ConnectParams,
    screen: String,
    log: &mut SessionLog,
    hooks: Hooks,
) -> Result<(), ClientError> {
    run_with(sdl, video, params, screen, log, hooks, None, None)
}

/// [`run`] with test replacements for the shortcut blocker and clipboard.
#[doc(hidden)]
pub fn run_for_test(
    sdl: &Sdl,
    video: &VideoSubsystem,
    params: ConnectParams,
    screen: String,
    log: &mut SessionLog,
    hooks: Hooks,
    platform: TestPlatform,
) -> Result<(), ClientError> {
    run_with(sdl, video, params, screen, log, hooks, Some(platform.blocker), platform.clipboard)
}

fn sdl_error(e: impl std::fmt::Display) -> ClientError {
    ClientError::Io(std::io::Error::other(e.to_string()))
}

/// The connection and, once it exists, the window. Dropping it is the one
/// way out of a session: keyboard first, then the network thread.
struct Live {
    connection: Option<Connection>,
    window: Option<Window>,
}

impl Drop for Live {
    fn drop(&mut self) {
        if let Some(window) = &mut self.window {
            window.release_keyboard();
        }
        if let Some(connection) = self.connection.take() {
            connection.stop();
        }
    }
}

/// What `Connected` brought.
struct Desktop {
    width: u16,
    height: u16,
    name: String,
    framebuffer: Arc<Mutex<Framebuffer>>,
}

#[allow(clippy::too_many_arguments)]
fn run_with(
    sdl: &Sdl,
    video: &VideoSubsystem,
    params: ConnectParams,
    screen: String,
    log: &mut SessionLog,
    mut hooks: Hooks,
    blocker: Option<Box<dyn ShortcutBlocker>>,
    clipboard: Option<Box<dyn LocalClipboard>>,
) -> Result<(), ClientError> {
    let events = sdl.event().map_err(sdl_error)?;
    register_wake(&events).map_err(sdl_error)?;
    let sender = events.event_sender();
    let wake: Box<dyn Fn() + Send> = Box::new(move || {
        // Fails only once SDL is gone, when nobody is waiting any more.
        let _ = sender.push_custom_event(WakeEvent);
    });
    video.text_input().start();

    let (host, port, bits) = (params.host.clone(), params.port, params.bits);
    let mut live = Live { connection: Some(net::connect(params, wake)), window: None };
    let mut pump = None;
    let connection = live.connection.as_ref().expect("just connected");
    let Some(desktop) = await_connection(sdl, connection, &mut pump, &mut hooks)? else {
        return Ok(());
    };
    // Again, now that no prompt can come: text input is process-wide, and a
    // prompt's dialog may have turned it off. Without it no key carries its
    // character, so Shift+a would reach the remote as 'a'.
    video.text_input().start();

    (hooks.on_connected)();
    let address = format!("{host}:{port}");
    let title = if desktop.name.is_empty() { address.clone() } else { format!("{} — {address}", desktop.name) };
    let (w, h) = (desktop.width, desktop.height);
    let mode = mode_name(bits);
    log.write(&format!("connected to {address} — {w}x{h} {mode}, desktop {}", py_repr(&desktop.name)));
    if let Some(layout) = screen_layout(&screen, w, h) {
        log.write(&format!("pointer placed for the {screen} screen, across a remote desktop of {layout}"));
    }

    let window = match blocker {
        Some(blocker) => Window::new_for_test(video, w, h, &title, bits, screen, blocker),
        None => Window::new(video, w, h, &title, bits, screen),
    }
    .map_err(|e| sdl_error(format!("could not open the window: {e}")))?;
    let window = live.window.insert(window);
    println!("Connected to {address} — {w}x{h} ({mode})");
    println!("  {}", log.describe());

    // Built after the window: the desktop clipboard needs video initialised.
    let local = clipboard.unwrap_or_else(|| Box::new(SdlClipboard::new(video.clipboard())));
    let clipboard = ClipboardSync::new(local, MAX_BYTES, log);

    let mut pump = match pump {
        Some(pump) => pump,
        None => sdl.event_pump().map_err(sdl_error)?,
    };
    let connection = live.connection.as_ref().expect("connected");
    let mut ui = Ui {
        connection,
        window,
        framebuffer: desktop.framebuffer,
        remote: (w, h),
        clipboard,
        translator: InputTranslator::new(),
        typing: Typing::new(Instant::now()),
        auto: AutoRefresh::new(AUTO_REFRESH_DELAY, Some(PERIODIC_REFRESH), Instant::now()),
        next_poll: Instant::now() + CLIPBOARD_POLL,
        frame: true,
        minimised: false,
    };
    ui.pump(&mut pump, log, &mut hooks)
}

/// Before the window: answer trust prompts and wait for `Connected`. `None`
/// means the person quit first. The event pump is dropped around a prompt,
/// so the prompt can open a dialog with one of its own.
fn await_connection(
    sdl: &Sdl,
    connection: &Connection,
    pump: &mut Option<EventPump>,
    hooks: &mut Hooks,
) -> Result<Option<Desktop>, ClientError> {
    loop {
        loop {
            match connection.events.try_recv() {
                Ok(NetEvent::TrustPrompt(info, reply)) => {
                    *pump = None;
                    let answer = (hooks.prompt)(&info);
                    let _ = reply.send(answer);
                }
                Ok(NetEvent::Connected { width, height, name, framebuffer }) => {
                    return Ok(Some(Desktop { width, height, name, framebuffer }));
                }
                Ok(NetEvent::Closed(outcome)) => return outcome.map(|()| None),
                Ok(NetEvent::Frame | NetEvent::CutText(_) | NetEvent::Bell) => {}
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Err(ClientError::ConnectionClosed),
            }
        }
        let events = match pump {
            Some(events) => events,
            None => pump.insert(sdl.event_pump().map_err(sdl_error)?),
        };
        if let Some(first) = events.wait_event_timeout(millis(MAX_WAIT)) {
            let quit = std::iter::once(first).chain(events.poll_iter()).any(|e| matches!(e, Event::Quit { .. }));
            if quit {
                return Ok(None);
            }
        }
    }
}

/// The connected session's state on the UI thread.
struct Ui<'a> {
    connection: &'a Connection,
    window: &'a mut Window,
    framebuffer: Arc<Mutex<Framebuffer>>,
    remote: (u16, u16),
    clipboard: ClipboardSync,
    translator: InputTranslator,
    typing: Typing,
    auto: AutoRefresh,
    next_poll: Instant,
    /// A frame arrived since the last draw.
    frame: bool,
    minimised: bool,
}

impl Ui<'_> {
    fn send(&self, command: Command) {
        // A network thread that has gone has sent Closed, read next.
        let _ = self.connection.commands.send(command);
    }

    fn pump(&mut self, pump: &mut EventPump, log: &mut SessionLog, hooks: &mut Hooks) -> Result<(), ClientError> {
        loop {
            let wait = wait_ms(Instant::now(), [self.typing.deadline(), Some(self.next_poll), self.auto.next_due()]);
            let mut events = Vec::new();
            if let Some(first) = pump.wait_event_timeout(wait) {
                events.push(first);
                events.extend(pump.poll_iter());
            }
            self.window_events(&events);
            let batch = self.translator.translate(&from_sdl(events), self.window);
            let now = Instant::now();
            if !batch.payload.is_empty() {
                self.send(Command::Send(batch.payload));
            }
            if batch.quit {
                return Ok(());
            }
            if batch.input {
                self.auto.note_input(now);
            }
            if self.requests(log, hooks) {
                return Ok(());
            }

            if let Some(keys) = self.typing.tick(now) {
                self.send(Command::Send(keys));
            }
            if now >= self.next_poll {
                self.next_poll = now + CLIPBOARD_POLL;
                if let Some(text) = self.clipboard.poll(log) {
                    self.send(Command::CutText(text));
                }
            }
            if self.auto.due(now) {
                self.send(Command::Refresh);
            }

            if let Some(outcome) = self.network(log) {
                return outcome;
            }
            if !self.minimised && (self.frame || self.window.needs_redraw()) {
                self.window.draw(&self.framebuffer);
                self.frame = false;
            }
        }
    }

    /// Window state the translator does not track: minimising, and damage
    /// that needs the whole frame drawn again.
    fn window_events(&mut self, events: &[Event]) {
        for event in events {
            match event {
                Event::Window { win_event, .. } => match win_event {
                    WindowEvent::Minimized => self.minimised = true,
                    WindowEvent::Exposed | WindowEvent::Shown | WindowEvent::Restored => {
                        self.minimised = false;
                        self.window.invalidate();
                    }
                    WindowEvent::Maximized => self.minimised = false,
                    _ => {}
                },
                Event::RenderTargetsReset { .. } | Event::RenderDeviceReset { .. } => self.window.invalidate(),
                _ => {}
            }
        }
    }

    /// Act on toolbar buttons and shortcuts. True means disconnect.
    fn requests(&mut self, log: &mut SessionLog, hooks: &mut Hooks) -> bool {
        let requests = self.window.take_requests();
        if requests.disconnect {
            return true;
        }
        if let Some(bits) = requests.colours {
            self.send(Command::SetDepth(bits));
            log.write(&format!("colour depth changed to {bits} bits per pixel"));
            (hooks.on_colours)(bits);
        }
        if requests.paste {
            let text = self.clipboard.read_local().unwrap_or_default();
            let keysyms = keysyms_for_text(&text);
            log.write(&format!("clipboard: typing {} characters into the remote as keystrokes", keysyms.len()));
            self.typing.request(keysyms);
        }
        if requests.refresh {
            self.send(Command::Refresh);
        }
        if let Some(choice) = requests.screen {
            let (w, h) = self.remote;
            let across = match screen_layout(&choice, w, h) {
                Some(layout) => format!(", across a remote desktop of {layout}"),
                None => String::new(),
            };
            log.write(&format!("pointer now placed for the {choice} screen{across}"));
            (hooks.on_screen)(&choice);
        }
        false
    }

    /// Everything the network thread sent since last time. `Some` when the
    /// connection is over.
    fn network(&mut self, log: &mut SessionLog) -> Option<Result<(), ClientError>> {
        loop {
            match self.connection.events.try_recv() {
                Ok(NetEvent::Frame) => self.frame = true,
                Ok(NetEvent::CutText(text)) => {
                    self.clipboard.receive(&text, log);
                }
                Ok(NetEvent::Closed(outcome)) => return Some(outcome),
                // Dropping the sender declines: there is no one to ask now.
                Ok(NetEvent::TrustPrompt(_, reply)) => drop(reply),
                Ok(NetEvent::Bell | NetEvent::Connected { .. }) => {}
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => return Some(Err(ClientError::ConnectionClosed)),
            }
        }
    }
}

/// Clipboard text waiting to be typed, released [`TYPED_PER_TICK`] keys per
/// [`TYPING_TICK`] so a long paste does not flood the remote. `Debug`
/// shows how many keys wait, never which: they may be a pasted password.
struct Typing {
    queue: PendingText,
    next: Instant,
}

impl std::fmt::Debug for Typing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Typing").field("queue", &self.queue).field("next", &self.next).finish()
    }
}

impl Typing {
    fn new(now: Instant) -> Typing {
        Typing { queue: PendingText::new(), next: now }
    }

    fn request(&mut self, keysyms: Vec<u32>) {
        self.queue.request(keysyms);
    }

    /// Press and release pairs for the next few keys, if a tick is due.
    fn tick(&mut self, now: Instant) -> Option<Vec<u8>> {
        if self.queue.is_empty() || now < self.next {
            return None;
        }
        let mut out = Vec::new();
        for keysym in self.queue.take(TYPED_PER_TICK) {
            out.extend_from_slice(&key_event(keysym, true));
            out.extend_from_slice(&key_event(keysym, false));
        }
        self.next = now + TYPING_TICK;
        Some(out)
    }

    /// When the next tick is due, while anything is queued.
    fn deadline(&self) -> Option<Instant> {
        if self.queue.is_empty() {
            None
        } else {
            Some(self.next)
        }
    }
}

fn millis(d: Duration) -> u32 {
    // Rounded up: waking just before a deadline would only sleep again.
    u32::try_from(d.as_micros().div_ceil(1000)).unwrap_or(u32::MAX)
}

/// Milliseconds to sleep until the earliest deadline, at most [`MAX_WAIT`].
fn wait_ms(now: Instant, deadlines: impl IntoIterator<Item = Option<Instant>>) -> u32 {
    let wait = deadlines.into_iter().flatten().map(|d| d.saturating_duration_since(now)).min().unwrap_or(MAX_WAIT);
    millis(wait.min(MAX_WAIT))
}

/// `repr()` of a Python str, as the Python client logs the desktop name:
/// single quotes unless the text has one and no double quote, with
/// backslashes, the quote and control characters escaped. (Python also
/// escapes other non-printable characters, such as unassigned code points;
/// those are kept here.)
pub(crate) fn py_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_never_shows_text_waiting_to_be_typed() {
        let mut typing = Typing::new(Instant::now());
        typing.request(keysyms_for_text("secret"));
        let text = format!("{typing:?}");
        // The deadline is shown too, so look for the run of keysyms, not each.
        assert!(!text.contains("115, 101, 99"), "{text}");
        assert!(text.contains("6 keys"), "{text}");
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn typing_sends_at_most_four_keys_per_tick_as_press_and_release_pairs() {
        let t0 = Instant::now();
        let mut typing = Typing::new(t0);
        typing.request((1..=10).collect());

        let mut first = Vec::new();
        for keysym in 1..=4 {
            first.extend_from_slice(&key_event(keysym, true));
            first.extend_from_slice(&key_event(keysym, false));
        }
        assert_eq!(typing.tick(t0), Some(first));
        assert_eq!(typing.tick(t0 + ms(15)), None, "not until the next tick");
        assert_eq!(typing.deadline(), Some(t0 + TYPING_TICK));
        assert_eq!(typing.tick(t0 + TYPING_TICK).map(|b| b.len()), Some(4 * 2 * 8));
        assert_eq!(typing.tick(t0 + TYPING_TICK * 2).map(|b| b.len()), Some(2 * 2 * 8));
        assert_eq!(typing.tick(t0 + TYPING_TICK * 3), None);
        assert_eq!(typing.deadline(), None, "nothing queued, nothing to wake for");
    }

    #[test]
    fn a_paste_after_a_quiet_spell_types_at_once() {
        let t0 = Instant::now();
        let mut typing = Typing::new(t0);
        typing.request(vec![0x61]);
        assert!(typing.tick(t0).is_some());
        typing.request(vec![0x62]);
        assert!(typing.tick(t0 + ms(500)).is_some());
    }

    #[test]
    fn the_wait_is_until_the_earliest_deadline() {
        let t0 = Instant::now();
        assert_eq!(wait_ms(t0, [Some(t0 + ms(40)), None, Some(t0 + ms(16))]), 16);
        assert_eq!(wait_ms(t0, [Some(t0 + Duration::from_micros(15_200))]), 16, "rounded up");
    }

    #[test]
    fn the_wait_is_capped_and_never_negative() {
        let t0 = Instant::now();
        assert_eq!(wait_ms(t0, [None, None]), 100);
        assert_eq!(wait_ms(t0, [Some(t0 + Duration::from_secs(5))]), 100);
        assert_eq!(wait_ms(t0 + ms(50), [Some(t0)]), 0, "already due");
    }

    #[test]
    fn desktop_names_are_logged_as_python_repr_shows_them() {
        assert_eq!(py_repr("smoke-desktop"), "'smoke-desktop'");
        assert_eq!(py_repr(""), "''");
        assert_eq!(py_repr("bob's desktop"), "\"bob's desktop\"");
        assert_eq!(py_repr("it's \"x\""), "'it\\'s \"x\"'");
        assert_eq!(py_repr("a\\b\tc\nd\re\u{1}f\u{7f}"), "'a\\\\b\\tc\\nd\\re\\x01f\\x7f'");
        assert_eq!(py_repr("café ✓"), "'café ✓'");
    }
}
