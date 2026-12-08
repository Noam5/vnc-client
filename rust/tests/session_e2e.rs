//! The network thread against the fake server on a real socket: the
//! session-level cases of tests/test_end_to_end.py, the `pump_video` cases of
//! tests/test_input_session.py, and the connection's own guarantees (one
//! `Closed`, last; bounded connect; bounded stop).

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use common::fake_server::{
    scene_update, serve, CertKey, ClientMessage, FakeConfig, RectSpec, Recorded, Recorder, Rgb, SceneEncoding,
    ServerStep, PASSWORD, X509_VNC,
};
use vnc_client::error::ClientError;
use vnc_client::net::{self, Command, ConnectParams, Connection, NetEvent};
use vnc_client::protocol::framebuffer::Framebuffer;
use vnc_client::protocol::messages::{key_event, pointer_event};
use vnc_client::security::tls::{CertInfo, TlsPolicy, TrustAnswer};

/// The fake server's default desktop size, as tools/rfb_test_server.py.
const W: u16 = 320;
const H: u16 = 240;
const XK_H: u32 = 0x0068;
const CENTRE: (u16, u16) = (W / 2, H / 2);

const XRGB_RED: u32 = 0x00ff_0000;
const XRGB_GREEN: u32 = 0x0000_ff00;
const XRGB_BLUE: u32 = 0x0000_00ff;

/// The upper bound on waiting for anything that should happen promptly.
const WAIT: Duration = Duration::from_secs(5);
/// How long to watch for something that must *not* happen. Too short can
/// only let a failure slip through, never fail a correct client.
const SETTLE: Duration = Duration::from_millis(150);

const MESSAGE: &str = "the server stopped answering during the connection handshake (15s)";

fn certificate() -> &'static CertKey {
    static CERT: OnceLock<CertKey> = OnceLock::new();
    CERT.get_or_init(|| CertKey::self_signed(&["test-vnc-server", "localhost"]))
}

fn params(port: u16, bits: u8) -> ConnectParams {
    ConnectParams {
        host: "127.0.0.1".to_string(),
        port,
        password: Some(PASSWORD.to_string()),
        tls: TlsPolicy::default(),
        bits,
    }
}

fn updates(count: u32, encoding: SceneEncoding) -> Vec<ServerStep> {
    (1..=count).map(|tick| scene_update(W, H, tick, encoding)).collect()
}

fn update(tick: u32) -> ServerStep {
    scene_update(W, H, tick, SceneEncoding::Raw)
}

fn xrgb(rgb: Rgb) -> u32 {
    u32::from(rgb[0]) << 16 | u32::from(rgb[1]) << 8 | u32::from(rgb[2])
}

/// Every update request so far, as `(incremental, w, h)`.
fn requests(r: &Recorded) -> Vec<(bool, u16, u16)> {
    r.update_requests()
}

/// The client messages after the last SetPixelFormat.
fn after_last_format(r: &Recorded) -> Vec<ClientMessage> {
    let at = r.messages.iter().rposition(|m| matches!(m, ClientMessage::SetPixelFormat(_))).expect("a SetPixelFormat");
    r.messages[at + 1..].to_vec()
}

/// A connection plus everything it has reported so far.
struct Session {
    conn: Option<Connection>,
    framebuffer: Option<Arc<Mutex<Framebuffer>>>,
    connected: Option<(u16, u16, String)>,
    events: usize,
    frames: usize,
    bells: usize,
    cut_texts: Vec<String>,
    prompts: Vec<(CertInfo, tokio::sync::oneshot::Sender<TrustAnswer>)>,
    closed: Option<Result<(), ClientError>>,
}

impl Session {
    fn new(conn: Connection) -> Session {
        Session {
            conn: Some(conn),
            framebuffer: None,
            connected: None,
            events: 0,
            frames: 0,
            bells: 0,
            cut_texts: Vec::new(),
            prompts: Vec::new(),
            closed: None,
        }
    }

    fn start(params: ConnectParams) -> Session {
        Session::new(net::connect(params, Box::new(|| {})))
    }

    fn conn(&self) -> &Connection {
        self.conn.as_ref().expect("connection")
    }

    fn absorb(&mut self, event: NetEvent) {
        assert!(self.closed.is_none(), "an event arrived after Closed");
        self.events += 1;
        match event {
            NetEvent::TrustPrompt(info, answer) => self.prompts.push((info, answer)),
            NetEvent::Connected { width, height, name, framebuffer } => {
                assert!(self.connected.is_none(), "Connected twice");
                self.connected = Some((width, height, name));
                self.framebuffer = Some(framebuffer);
            }
            NetEvent::Frame => self.frames += 1,
            NetEvent::CutText(text) => self.cut_texts.push(text),
            NetEvent::Bell => self.bells += 1,
            NetEvent::Closed(outcome) => self.closed = Some(outcome),
        }
    }

    /// Take one event, waiting at most until `deadline`.
    fn pump(&mut self, deadline: Instant, what: &str) {
        let left = deadline.saturating_duration_since(Instant::now());
        match self.conn().events.recv_timeout(left) {
            Ok(event) => self.absorb(event),
            Err(RecvTimeoutError::Timeout) => panic!("timed out waiting for {what}"),
            Err(RecvTimeoutError::Disconnected) => panic!("the network thread ended without Closed, waiting for {what}"),
        }
    }

    /// Absorb events until `done` holds; the session must not close first.
    fn until(&mut self, what: &str, done: impl Fn(&Session) -> bool) {
        let deadline = Instant::now() + WAIT;
        while !done(self) {
            if let Some(outcome) = &self.closed {
                panic!("the session closed while waiting for {what}: {outcome:?}");
            }
            self.pump(deadline, what);
        }
    }

    fn frames(&mut self, n: usize) {
        self.until(&format!("{n} frames"), |s| s.frames >= n);
    }

    /// Wait for `Closed`, then check that it was the last event: the
    /// thread hangs up the channel without sending anything more.
    fn closed(&mut self) -> Result<(), ClientError> {
        let deadline = Instant::now() + WAIT;
        while self.closed.is_none() {
            self.pump(deadline, "Closed");
        }
        match self.conn().events.recv_timeout(WAIT) {
            Err(RecvTimeoutError::Disconnected) => {}
            Ok(_) => panic!("an event arrived after Closed"),
            Err(RecvTimeoutError::Timeout) => panic!("the network thread did not finish after Closed"),
        }
        self.closed.take().unwrap()
    }

    fn send(&self, command: Command) {
        self.conn().commands.send(command).expect("network thread gone");
    }

    fn with_fb<T>(&self, f: impl FnOnce(&Framebuffer) -> T) -> T {
        f(&self.framebuffer.as_ref().expect("not connected").lock().unwrap())
    }

    fn pixel(&self, x: u16, y: u16) -> u32 {
        self.with_fb(|fb| fb.pixels()[usize::from(y) * usize::from(fb.width()) + usize::from(x)])
    }

    fn bits(&self) -> u8 {
        self.with_fb(|fb| fb.format().bits)
    }

    fn has_data(&self) -> bool {
        self.with_fb(|fb| fb.has_data())
    }

    /// Red on the left and blue on the right, as the scene paints them.
    fn assert_red_left_blue_right(&self) {
        assert_eq!(self.pixel(10, 0), XRGB_RED, "left half should be red");
        assert_eq!(self.pixel(310, 0), XRGB_BLUE, "right half should be blue");
    }

    fn stop(mut self) {
        self.conn.take().expect("connection").stop();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            conn.stop();
        }
    }
}

fn no_error(recorder: &Recorder) {
    let seen = recorder.snapshot();
    assert_eq!(seen.error, None, "{seen:?}");
}

// --- tests/test_end_to_end.py ------------------------------------------------

#[test]
fn session_authenticates_streams_and_forwards_input() {
    let (port, recorder) = serve(FakeConfig { script: updates(3, SceneEncoding::Raw), ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.frames(2);

    let mut input = Vec::new();
    input.extend(key_event(XK_H, true));
    input.extend(key_event(XK_H, false));
    input.extend(pointer_event(0, CENTRE.0, CENTRE.1));
    input.extend(pointer_event(1, CENTRE.0, CENTRE.1));
    input.extend(pointer_event(0, CENTRE.0, CENTRE.1));
    session.send(Command::Send(input));
    let seen = recorder.wait_until(|r| r.key_events().len() == 2 && r.pointer_events().len() == 3);
    session.stop();

    // The server recomputed the DES challenge response itself and it matched.
    assert_eq!(seen.client_version.as_deref(), Some("RFB 003.008"));
    assert_eq!(seen.auth_ok, Some(true));

    let requests = requests(&seen);
    assert!(requests.len() >= 2, "{requests:?}");
    assert_eq!(requests[0], (false, W, H), "first request must ask for the whole screen");
    assert!(requests[1..].iter().all(|r| r.0), "later requests must be incremental: {requests:?}");

    assert_eq!(seen.key_events(), vec![(XK_H, true), (XK_H, false)]);
    let pointers = seen.pointer_events();
    assert!(pointers.contains(&(1, CENTRE.0, CENTRE.1)), "button press never reached the server");
    assert!(pointers.contains(&(0, CENTRE.0, CENTRE.1)), "button release never reached the server");
    no_error(&recorder);
}

#[test]
fn framebuffer_decodes_with_the_right_channel_order() {
    let (port, recorder) = serve(FakeConfig { script: updates(1, SceneEncoding::Raw), ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.frames(1);

    // Red on the left and blue on the right, BGRA on the wire. Swapped
    // channels would silently invert them.
    session.assert_red_left_blue_right();
    let green_rows = (0..H).filter(|&y| session.pixel(160, y) == XRGB_GREEN).count();
    assert_eq!(green_rows, 40);
    session.stop();
    no_error(&recorder);
}

#[test]
fn a_session_at_each_colour_depth_decodes_correctly() {
    for bits in [32u8, 16, 8] {
        let (port, recorder) = serve(FakeConfig { script: updates(1, SceneEncoding::Raw), ..FakeConfig::default() });
        let mut session = Session::start(params(port, bits));
        session.frames(1);
        let formats = recorder.snapshot().pixel_formats();
        assert_eq!(formats.len(), 1, "{bits}: {formats:?}");
        assert_eq!(formats[0][0], bits, "the server never saw SetPixelFormat for {bits}");
        assert_eq!(session.bits(), bits);
        session.assert_red_left_blue_right();
        session.stop();
        no_error(&recorder);
    }
}

#[test]
fn switching_depth_mid_session_renegotiates_and_still_decodes() {
    let script = vec![update(1), ServerStep::Gate, update(2), update(3), update(4), update(5)];
    let (port, recorder) = serve(FakeConfig { script, ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.frames(1);
    recorder.wait_until(|r| requests(r).len() == 3);

    session.send(Command::SetDepth(16));
    recorder.release();
    session.until("a frame at 16 bits", |s| s.bits() == 16 && s.has_data());

    let formats = recorder.snapshot().pixel_formats();
    assert_eq!(formats.len(), 2, "expected an opening format and a switch, got {formats:?}");
    assert_eq!(formats[1][0], 16);
    // The picture must survive the change, not turn to noise.
    session.assert_red_left_blue_right();
    session.stop();
    no_error(&recorder);
}

#[test]
fn a_copyrect_update_is_applied_to_the_framebuffer() {
    // Out of the blue right half into the red left half. Tick 3 keeps the
    // green block below the copied rows.
    let (w, h) = (W / 4, H / 4);
    let script = vec![update(3), ServerStep::Update(vec![RectSpec::copy(0, 0, w, h, W / 2, 0)])];
    let (port, recorder) = serve(FakeConfig { script, ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.frames(2);

    for y in 0..h {
        for x in 0..w {
            assert_eq!(session.pixel(x, y), XRGB_BLUE, "({x}, {y}) was not copied");
        }
    }
    assert_eq!(session.pixel(w, 0), XRGB_RED, "the copy spilled past its rectangle");
    session.stop();
    no_error(&recorder);
}

#[test]
fn a_session_survives_the_encodings_a_real_server_picks() {
    for bits in [32u8, 16, 8] {
        for encoding in [SceneEncoding::Zlib, SceneEncoding::Tiled] {
            let (port, recorder) = serve(FakeConfig { script: updates(3, encoding), ..FakeConfig::default() });
            let mut session = Session::start(params(port, bits));
            // Several updates, so the one zlib stream must stay in step.
            session.frames(3);
            assert_eq!(recorder.snapshot().pixel_format().unwrap()[0], bits);
            session.assert_red_left_blue_right();
            session.stop();
            no_error(&recorder);
        }
    }
}

#[test]
fn a_session_survives_a_bell_or_a_clipboard_message() {
    for message in [ServerStep::Bell, ServerStep::CutText("remote clipboard".into())] {
        let mut script = updates(6, SceneEncoding::Raw);
        script.insert(2, message.clone());
        let (port, recorder) = serve(FakeConfig { script, ..FakeConfig::default() });
        let mut session = Session::start(params(port, 32));
        // The interleaved message must not desynchronise the stream.
        session.frames(6);
        assert!(session.has_data());
        session.assert_red_left_blue_right();
        session.stop();
        no_error(&recorder);
    }
}

#[test]
fn vencrypt_session_works_end_to_end() {
    let config = FakeConfig { vencrypt: Some(certificate().clone()), script: updates(3, SceneEncoding::Raw), ..FakeConfig::default() };
    let (port, recorder) = serve(config);
    let mut p = params(port, 32);
    p.tls = TlsPolicy { fingerprint: Some(certificate().fingerprint()), ..TlsPolicy::default() };
    let mut session = Session::start(p);
    session.frames(2);

    let seen = recorder.snapshot();
    assert!(seen.tls_established);
    assert_eq!(seen.chosen_subtype, Some(X509_VNC));
    assert_eq!(seen.auth_ok, Some(true), "VNC auth must run inside the tunnel");
    // Everything after the upgrade has to keep working through TLS.
    assert!(requests(&seen).len() >= 2);
    assert_eq!(session.pixel(10, 0), XRGB_RED);
    session.stop();
    recorder.wait_until(|r| r.client_closed);
    no_error(&recorder);
}

// --- pump_video in tests/test_input_session.py --------------------------------

#[test]
fn the_pump_keeps_requests_in_flight_to_hide_the_round_trip() {
    let script = vec![update(1), ServerStep::CutText("x".into()), update(2)];
    let (port, recorder) = serve(FakeConfig { script, ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.frames(2);
    // Opening request, two to reach a depth of two, then one to replenish
    // after the second video update; none for the clipboard message.
    recorder.wait_until(|r| requests(r).len() >= 4);
    std::thread::sleep(SETTLE);
    assert_eq!(requests(&recorder.snapshot()), vec![(false, W, H), (true, W, H), (true, W, H), (true, W, H)]);
    session.stop();
}

#[test]
fn the_opening_request_is_not_pipelined() {
    let script = vec![ServerStep::Gate, update(1)];
    let (port, recorder) = serve(FakeConfig { script, ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    recorder.wait_until(|r| !requests(r).is_empty());
    std::thread::sleep(SETTLE);
    assert_eq!(requests(&recorder.snapshot()), vec![(false, W, H)], "only one request before the first update");

    recorder.release();
    session.frames(1);
    recorder.wait_until(|r| requests(r).len() == 3);
    session.stop();
}

#[test]
fn a_pending_depth_change_waits_for_updates_already_in_flight() {
    let script = vec![update(1), ServerStep::Gate, update(2), ServerStep::Gate, update(3), update(4)];
    let (port, recorder) = serve(FakeConfig { script, ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.frames(1);
    recorder.wait_until(|r| requests(r).len() == 3);

    session.send(Command::SetDepth(8));
    recorder.release();
    session.frames(2);
    std::thread::sleep(SETTLE);
    // One of the two requests in flight is still unanswered, and its update
    // will be encoded in the old format.
    assert_eq!(recorder.snapshot().pixel_formats().len(), 1, "switched with an update still in flight");

    recorder.release();
    session.until("a frame at 8 bits", |s| s.bits() == 8 && s.has_data());
    let formats = recorder.snapshot().pixel_formats();
    assert_eq!(formats.len(), 2, "the change must be applied exactly once: {formats:?}");
    assert_eq!(formats[1][0], 8);
    session.assert_red_left_blue_right();
    session.stop();
    no_error(&recorder);
}

#[test]
fn a_depth_change_goes_through_on_a_server_that_merges_requests() {
    // krfb answers both pipelined requests with one update; waiting for an
    // answer to each would hang the switch forever.
    let script = vec![update(1), ServerStep::WaitForRequests(2), ServerStep::Gate, update(2), update(3)];
    let (port, recorder) = serve(FakeConfig { script, merge_requests: true, ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.frames(1);
    recorder.wait_until(|r| requests(r).len() == 3);

    session.send(Command::SetDepth(16));
    recorder.release();
    session.until("a frame at 16 bits", |s| s.bits() == 16 && s.has_data());

    // The script holds one update for the two pipelined requests, so the
    // switch can only have finished on silence. (Waited on, not read: the
    // server counts an update after writing it.)
    let seen = recorder.wait_until(|r| r.updates_sent == 3);
    assert_eq!(seen.pixel_formats().len(), 2);
    assert_eq!(seen.pixel_format().unwrap()[0], 16);
    // The new format is followed by a request, or nothing would ever arrive.
    assert!(matches!(after_last_format(&seen).first(), Some(ClientMessage::UpdateRequest { incremental: false, .. })));
    session.assert_red_left_blue_right();
    session.stop();
    no_error(&recorder);
}

#[test]
fn a_switch_asks_for_one_full_frame_not_a_pipeline_of_them() {
    let script = vec![update(1), ServerStep::Gate, update(2), update(3), ServerStep::Gate, update(4)];
    let (port, recorder) = serve(FakeConfig { script, ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.frames(1);
    recorder.wait_until(|r| requests(r).len() == 3);

    session.send(Command::SetDepth(16));
    recorder.release();
    recorder.wait_until(|r| r.pixel_formats().len() == 2 && !after_last_format(r).is_empty());
    std::thread::sleep(SETTLE);
    let after = after_last_format(&recorder.snapshot());
    assert_eq!(
        after,
        vec![ClientMessage::UpdateRequest { incremental: false, x: 0, y: 0, w: W, h: H }],
        "exactly one request after the switch"
    );
    // Three updates, then a Frame for the cleared screen in the new format.
    session.frames(4);
    assert_eq!((session.bits(), session.has_data()), (16, false), "the old picture must be dropped");

    recorder.release();
    session.until("a frame at 16 bits", |s| s.bits() == 16 && s.has_data());
    session.stop();
}

#[test]
fn a_depth_change_is_consumed_once() {
    let script = vec![update(1), ServerStep::Gate, update(2), update(3), update(4), update(5), update(6)];
    let (port, recorder) = serve(FakeConfig { script, ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.frames(1);
    recorder.wait_until(|r| requests(r).len() == 3);
    session.send(Command::SetDepth(8));
    recorder.release();
    // The switch frame, then every remaining update.
    session.until("all updates", |s| s.frames >= 7);
    recorder.wait_until(|r| r.script_done);
    std::thread::sleep(SETTLE);
    assert_eq!(recorder.snapshot().pixel_formats().len(), 2);
    session.stop();
}

#[test]
fn no_pending_change_means_no_format_calls() {
    let (port, recorder) = serve(FakeConfig { script: updates(4, SceneEncoding::Raw), ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.frames(4);
    std::thread::sleep(SETTLE);
    assert_eq!(recorder.snapshot().pixel_formats().len(), 1);
    assert_eq!(session.frames, 4, "a Frame for each update and nothing else");
    session.stop();
}

#[test]
fn a_refresh_gets_a_full_frame_from_a_server_that_went_quiet() {
    // libvncserver merges requests and says nothing when nothing changed;
    // a non-incremental request counts as a change to the whole screen.
    let script = vec![update(1), ServerStep::WaitForRequests(3), update(2)];
    let (port, recorder) = serve(FakeConfig { script, merge_requests: true, ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.frames(1);
    recorder.wait_until(|r| requests(r).len() == 2 + 1 && r.updates_sent == 1);
    std::thread::sleep(SETTLE);
    assert_eq!(recorder.snapshot().updates_sent, 1, "the opening frame, then silence");

    session.send(Command::Refresh);
    session.frames(2);
    let seen = recorder.snapshot();
    assert_eq!(requests(&seen)[3], (false, W, H), "the refresh asked for the whole screen");
    session.stop();
}

#[test]
fn changes_still_arrive_after_a_refresh_on_a_merging_server() {
    // Counting the refresh as one more request in flight would leave the
    // client believing a request was outstanding when none was.
    let mut script = vec![update(1), ServerStep::WaitForRequests(3)];
    script.extend((2..=5).map(update));
    let (port, recorder) = serve(FakeConfig { script, merge_requests: true, ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.frames(1);
    recorder.wait_until(|r| requests(r).len() == 3);
    session.send(Command::Refresh);
    session.frames(5);
    session.stop();
    no_error(&recorder);
}

#[test]
fn clipboard_text_from_the_server_is_handed_to_the_ui() {
    let script = vec![update(1), ServerStep::CutText("from the remote".into())];
    let (port, _recorder) = serve(FakeConfig { script, ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.until("cut text", |s| !s.cut_texts.is_empty());
    assert_eq!(session.cut_texts, vec!["from the remote".to_string()]);
    session.stop();
}

#[test]
fn local_clipboard_text_reaches_the_server() {
    let (port, recorder) = serve(FakeConfig { script: updates(1, SceneEncoding::Raw), ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.frames(1);
    session.send(Command::CutText("copied locally".into()));
    let seen = recorder.wait_until(|r| !r.cut_texts().is_empty());
    assert_eq!(seen.cut_texts(), vec!["copied locally".to_string()]);
    session.stop();
}

#[test]
fn a_bell_does_not_count_as_a_frame() {
    let script = vec![update(1), ServerStep::Bell, ServerStep::Bell, update(2)];
    let (port, recorder) = serve(FakeConfig { script, ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.until("two frames and two bells", |s| s.frames >= 2 && s.bells >= 2);
    recorder.wait_until(|r| requests(r).len() >= 4);
    std::thread::sleep(SETTLE);
    assert_eq!(requests(&recorder.snapshot()).len(), 4, "bells must not replenish the pipeline");
    assert_eq!((session.frames, session.bells), (2, 2));
    session.stop();
}

#[test]
fn a_colour_map_is_ignored_and_the_stream_stays_in_sync() {
    let script = vec![update(1), ServerStep::ColourMap(3), update(2)];
    let (port, recorder) = serve(FakeConfig { script, ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.frames(2);
    session.assert_red_left_blue_right();
    session.stop();
    no_error(&recorder);
}

#[test]
fn the_current_or_an_invalid_depth_changes_nothing() {
    let script = vec![update(1), ServerStep::Gate, update(2), update(3), update(4)];
    let (port, recorder) = serve(FakeConfig { script, ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.frames(1);
    recorder.wait_until(|r| requests(r).len() == 3);
    session.send(Command::SetDepth(32));
    session.send(Command::SetDepth(24));
    recorder.release();
    session.frames(4);
    std::thread::sleep(SETTLE);
    assert_eq!(recorder.snapshot().pixel_formats().len(), 1);
    assert_eq!(session.bits(), 32);
    session.stop();
}

// --- the brief's own cases ----------------------------------------------------

#[test]
fn first_frame_pixels_match_server() {
    let (w, h) = (64u16, 48u16);
    let pixels: Vec<Rgb> = (0..h)
        .flat_map(|y| (0..w).map(move |x| [(x * 4) as u8, (y * 5) as u8, (x + y) as u8]))
        .collect();
    let expected: Vec<u32> = pixels.iter().map(|&p| xrgb(p)).collect();
    let script = vec![ServerStep::Update(vec![RectSpec::raw(0, 0, w, h, pixels)])];
    let (port, _recorder) = serve(FakeConfig { width: w, height: h, script, ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));

    let deadline = Instant::now() + WAIT;
    session.pump(deadline, "Connected");
    assert_eq!(session.connected, Some((w, h, "smoke-desktop".to_string())), "Connected comes first");
    session.pump(deadline, "Frame");
    assert_eq!(session.frames, 1, "then Frame");
    assert!(session.has_data());
    session.with_fb(|fb| assert!(fb.pixels() == expected.as_slice(), "framebuffer differs from what the server sent"));
    session.stop();
}

#[test]
fn bell_mid_stream_keeps_the_stream_in_sync() {
    let script = vec![update(1), ServerStep::Bell, update(2)];
    let (port, recorder) = serve(FakeConfig { script, ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.until("two frames and a bell", |s| s.frames >= 2 && s.bells >= 1);
    assert_eq!((session.frames, session.bells), (2, 1));
    session.assert_red_left_blue_right();
    assert!(session.closed.is_none());
    session.stop();
    no_error(&recorder);
}

#[test]
fn server_closing_mid_message_ends_with_connection_closed() {
    let (port, _recorder) = serve(FakeConfig { script: vec![ServerStep::CloseMidMessage], ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.until("Connected", |s| s.connected.is_some());
    let started = Instant::now();
    let outcome = session.closed();
    assert!(started.elapsed() < Duration::from_secs(2), "took {:?}", started.elapsed());
    assert!(matches!(outcome, Err(ClientError::ConnectionClosed)), "{outcome:?}");
    assert_eq!(session.frames, 0, "half a rectangle must not be drawn");
}

#[test]
fn server_closing_between_messages_ends_with_connection_closed() {
    let (port, _recorder) = serve(FakeConfig { script: vec![update(1), ServerStep::Close], ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    let outcome = session.closed();
    assert!(matches!(outcome, Err(ClientError::ConnectionClosed)), "{outcome:?}");
    assert_eq!(session.frames, 1);
}

#[test]
fn stop_returns_within_two_seconds() {
    let (port, recorder) = serve(FakeConfig { script: updates(1, SceneEncoding::Raw), ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.frames(1);
    let started = Instant::now();
    session.stop();
    assert!(started.elapsed() < Duration::from_secs(2), "took {:?}", started.elapsed());
    recorder.wait_until(|r| r.client_closed);
}

#[test]
fn stop_during_a_stalled_handshake_returns_within_two_seconds() {
    // Says nothing at all, so the client waits for a version line.
    let (port, recorder) = serve(FakeConfig { greeting: Vec::new(), ..FakeConfig::default() });
    let session = Session::start(params(port, 32));
    recorder.wait_until(|r| r.connections == 1);
    let started = Instant::now();
    session.stop();
    assert!(started.elapsed() < Duration::from_secs(2), "took {:?}", started.elapsed());
}

#[test]
fn depth_switch_then_full_frame_in_new_format() {
    let script = vec![update(1), ServerStep::Gate, update(2), update(3), update(4)];
    let (port, recorder) = serve(FakeConfig { script, ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.frames(1);
    recorder.wait_until(|r| requests(r).len() == 3);
    session.send(Command::SetDepth(16));
    recorder.release();
    session.until("a frame at 16 bits", |s| s.bits() == 16 && s.has_data());

    let seen = recorder.snapshot();
    assert_eq!(seen.pixel_format().unwrap()[0], 16, "SetPixelFormat(16) was sent");
    assert!(
        matches!(after_last_format(&seen).first(), Some(ClientMessage::UpdateRequest { incremental: false, .. })),
        "a non-incremental request follows the new format: {:?}",
        seen.messages
    );
    // Pure primaries survive RGB565 exactly.
    session.assert_red_left_blue_right();
    session.stop();
    no_error(&recorder);
}

// --- connecting ---------------------------------------------------------------

#[test]
fn a_stalled_handshake_times_out() {
    let (port, _recorder) = serve(FakeConfig { greeting: Vec::new(), ..FakeConfig::default() });
    let started = Instant::now();
    let mut session = Session::new(net::connect_with_timeout(params(port, 32), Box::new(|| {}), Duration::from_millis(300)));
    let outcome = session.closed();
    assert!(started.elapsed() < Duration::from_secs(2), "took {:?}", started.elapsed());
    match outcome {
        Err(ClientError::Timeout(message)) => assert_eq!(message, MESSAGE),
        other => panic!("expected a timeout, got {other:?}"),
    }
}

#[test]
fn time_spent_on_the_trust_prompt_does_not_count_against_the_timeout() {
    let config = FakeConfig { vencrypt: Some(certificate().clone()), script: updates(1, SceneEncoding::Raw), ..FakeConfig::default() };
    let (port, recorder) = serve(config);
    let mut p = params(port, 32);
    p.tls = TlsPolicy { interactive: true, ..TlsPolicy::default() };
    // Long enough to reach the prompt (TCP, RFB, TLS) on a loaded machine,
    // short enough that the person's wait below clearly exceeds it.
    let timeout = Duration::from_secs(1);
    let mut session = Session::new(net::connect_with_timeout(p, Box::new(|| {}), timeout));
    session.until("the trust prompt", |s| !s.prompts.is_empty());

    // The person takes longer than the whole connection timeout to decide.
    std::thread::sleep(timeout * 3);
    let (info, answer) = session.prompts.pop().unwrap();
    assert_eq!(info.fingerprint, certificate().fingerprint());
    answer.send(TrustAnswer::Once).unwrap();
    session.frames(1);
    assert_eq!(recorder.snapshot().auth_ok, Some(true));
    session.stop();
}

#[test]
fn the_timeout_resumes_once_the_trust_prompt_is_answered() {
    let config = FakeConfig { vencrypt: Some(certificate().clone()), stall_after_tls: true, ..FakeConfig::default() };
    let (port, _recorder) = serve(config);
    let mut p = params(port, 32);
    p.tls = TlsPolicy { interactive: true, ..TlsPolicy::default() };
    // Long enough to reach the prompt (TCP, RFB, TLS) on a loaded machine,
    // short enough that the person's wait below clearly exceeds it.
    let timeout = Duration::from_secs(1);
    let mut session = Session::new(net::connect_with_timeout(p, Box::new(|| {}), timeout));
    session.until("the trust prompt", |s| !s.prompts.is_empty());
    // Answered after the original deadline has passed, so the clock must be
    // re-armed when the answer comes, not merely extended.
    std::thread::sleep(timeout * 2);
    let (_, answer) = session.prompts.pop().unwrap();
    answer.send(TrustAnswer::Once).unwrap();

    // The server says nothing after the trust decision.
    let answered = Instant::now();
    match session.closed() {
        Err(ClientError::Timeout(message)) => assert_eq!(message, MESSAGE),
        other => panic!("expected a timeout, got {other:?}"),
    }
    assert!(answered.elapsed() < Duration::from_secs(2), "took {:?}", answered.elapsed());
}

#[test]
fn a_dropped_trust_prompt_is_a_rejection() {
    let config = FakeConfig { vencrypt: Some(certificate().clone()), ..FakeConfig::default() };
    let (port, recorder) = serve(config);
    let mut p = params(port, 32);
    p.tls = TlsPolicy { interactive: true, ..TlsPolicy::default() };
    let mut session = Session::start(p);
    session.until("the trust prompt", |s| !s.prompts.is_empty());
    session.prompts.clear(); // drops the answer sender

    match session.closed() {
        Err(ClientError::TlsTrust(message)) => assert_eq!(message, "certificate declined"),
        other => panic!("expected a trust failure, got {other:?}"),
    }
    assert_eq!(recorder.snapshot().auth_ok, None, "the password must not be sent");
}

#[test]
fn an_unreadable_ca_file_fails_without_connecting() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut p = params(listener.local_addr().unwrap().port(), 32);
    p.tls = TlsPolicy { ca_file: Some("/nonexistent/vnc-client-test-ca.pem".into()), ..TlsPolicy::default() };
    let mut session = Session::start(p);
    let outcome = session.closed();
    assert!(outcome.is_err(), "{outcome:?}");
    assert!(session.connected.is_none());
    let accepted = listener.accept();
    assert!(
        matches!(&accepted, Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
        "a connection was attempted: {accepted:?}"
    );
}

#[test]
fn a_refused_connection_is_reported_as_refused() {
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let mut session = Session::start(params(port, 32));
    let outcome = session.closed();
    assert!(matches!(outcome, Err(ClientError::Refused)), "{outcome:?}");
}

#[test]
fn a_rejected_password_ends_the_connection_with_the_reason() {
    let (port, _recorder) = serve(FakeConfig::default());
    let mut p = params(port, 32);
    p.password = Some("wrong-password".into());
    let mut session = Session::start(p);
    let outcome = session.closed();
    assert!(matches!(outcome, Err(ClientError::AuthRejected(Some(_)))), "{outcome:?}");
}

#[test]
fn wake_is_called_for_every_event() {
    let (port, _recorder) = serve(FakeConfig { script: vec![update(1), ServerStep::Close], ..FakeConfig::default() });
    let wakes = Arc::new(AtomicUsize::new(0));
    let counter = wakes.clone();
    let mut session = Session::new(net::connect(
        params(port, 32),
        Box::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }),
    ));
    let _ = session.closed();
    // Connected, Frame, Closed.
    assert_eq!(session.events, 3);
    assert_eq!(wakes.load(Ordering::SeqCst), 3);
}

#[test]
fn dropping_the_connection_ends_the_thread() {
    let (port, recorder) = serve(FakeConfig { script: updates(1, SceneEncoding::Raw), ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.frames(1);
    drop(session.conn.take());
    recorder.wait_until(|r| r.client_closed);
}

// --- fix round 1: hanging lookups, blocked writes, resets ---------------------

/// A resolver that hangs until the returned sender is dropped, as
/// getaddrinfo does on a dead DNS server.
fn hanging_resolver() -> (net::Resolver, std::sync::mpsc::Sender<()>) {
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    let resolve: net::Resolver = Arc::new(move |_host: &str, _port: u16| {
        let _ = gate.lock().unwrap().recv();
        Err(std::io::Error::other("lookup abandoned"))
    });
    (resolve, release)
}

fn hanging_lookup(timeout: Duration) -> (Session, std::sync::mpsc::Sender<()>) {
    let (resolve, release) = hanging_resolver();
    let mut p = params(1, 32);
    p.host = "vnc.invalid".to_string();
    let hooks = net::TestHooks { timeout, resolve: Some(resolve) };
    (Session::new(net::connect_with_hooks(p, Box::new(|| {}), hooks)), release)
}

#[test]
fn a_hanging_name_lookup_does_not_hold_up_the_timeout() {
    let started = Instant::now();
    let (mut session, _release) = hanging_lookup(Duration::from_millis(300));
    let outcome = session.closed();
    assert!(started.elapsed() < Duration::from_secs(2), "took {:?}", started.elapsed());
    match outcome {
        Err(ClientError::Timeout(message)) => assert_eq!(message, MESSAGE),
        other => panic!("expected a timeout, got {other:?}"),
    }
}

#[test]
fn stop_during_a_hanging_name_lookup_returns_within_two_seconds() {
    let (session, _release) = hanging_lookup(net::CONNECT_TIMEOUT);
    std::thread::sleep(SETTLE); // let the lookup start
    let started = Instant::now();
    session.stop();
    // stop() gives up at 2 s; finishing well inside that means the thread
    // really ended rather than being left behind.
    assert!(started.elapsed() < Duration::from_millis(1900), "took {:?}", started.elapsed());
}

/// Stop while a write is blocked because the server stopped reading.
fn stop_with_a_blocked_write(config: FakeConfig, p: ConnectParams) {
    let config = FakeConfig { script: vec![update(1), ServerStep::StopReading], ..config };
    let (port, recorder) = serve(config);
    let mut session = Session::start(ConnectParams { port, ..p });
    session.frames(1);
    recorder.wait_until(|r| r.script_done);

    // Far more than loopback socket buffers hold, so the write blocks. Every
    // byte 5 also reads as a run of PointerEvents (type 5), were it parsed.
    let flood = vec![5u8; 96 << 20];
    session.send(Command::Send(flood));
    std::thread::sleep(SETTLE);
    let started = Instant::now();
    session.send(Command::Stop);
    let outcome = session.closed();
    assert!(started.elapsed() < Duration::from_secs(2), "took {:?}", started.elapsed());
    assert!(outcome.is_ok(), "{outcome:?}");
}

#[test]
fn stop_is_not_held_up_by_a_server_that_stopped_reading() {
    stop_with_a_blocked_write(FakeConfig::default(), params(0, 32));
}

#[test]
fn stop_is_not_held_up_by_a_tls_server_that_stopped_reading() {
    // A graceful TLS close would block on its close_notify too.
    let mut p = params(0, 32);
    p.tls = TlsPolicy { fingerprint: Some(certificate().fingerprint()), ..TlsPolicy::default() };
    stop_with_a_blocked_write(FakeConfig { vencrypt: Some(certificate().clone()), ..FakeConfig::default() }, p);
}

#[test]
fn a_reset_mid_session_is_a_closed_connection() {
    let script = vec![update(1), ServerStep::Gate, ServerStep::Reset];
    let (port, recorder) = serve(FakeConfig { script, ..FakeConfig::default() });
    let mut session = Session::start(params(port, 32));
    session.frames(1);
    recorder.release();
    let outcome = session.closed();
    assert!(matches!(outcome, Err(ClientError::ConnectionClosed)), "{outcome:?}");
}

// --- the interactive session: vnc_client.py run() and pump_ui() --------------
//
// SDL runs on the dummy video driver with a software renderer, and may only
// be initialised on one thread at a time, so these are `#[serial]`. Run with
// `--test-threads=1`. Synthetic input is pushed onto SDL's event queue, from
// the `on_connected` hook (after which the window opens and the main loop
// reads it) or from a helper thread once the fake server has seen enough.

mod ui {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use sdl2::event::{Event, EventSender};
    use sdl2::keyboard::{Keycode, Mod};
    use sdl2::mouse::MouseButton;
    use vnc_client::clipboard::LocalClipboard;
    use vnc_client::error::ClientError;
    use vnc_client::log::SessionLog;
    use vnc_client::net::ConnectParams;
    use vnc_client::security::tls::{CertInfo, TrustAnswer};
    use vnc_client::session::{self, Hooks, TestPlatform};
    use vnc_client::shortcuts::ShortcutBlocker;
    use vnc_client::ui::geometry::initial_size;
    use vnc_client::ui::toolbar::{Toolbar, COLOURS, DISCONNECT};

    use super::{H, W, WAIT};

    pub struct Ui {
        pub sdl: sdl2::Sdl,
        pub video: sdl2::VideoSubsystem,
    }

    pub fn ui() -> Ui {
        sdl2::hint::set("SDL_VIDEODRIVER", "dummy");
        let sdl = sdl2::init().expect("SDL init");
        let video = sdl.video().expect("video subsystem");
        Ui { sdl, video }
    }

    impl Ui {
        pub fn sender(&self) -> EventSender {
            self.sdl.event().expect("event subsystem").event_sender()
        }

        /// The size `Window::new` opens at for the fake server's desktop.
        pub fn window_size(&self) -> (i32, i32) {
            let desktop = self.video.display_bounds(0).expect("display bounds");
            let (w, h) = initial_size(W, H, desktop.width() as i32, desktop.height() as i32, Toolbar::HEIGHT);
            (w as i32, h as i32)
        }

        /// The centre of a toolbar button, from the toolbar's own layout.
        pub fn button(&self, index: usize) -> (i32, i32) {
            let toolbar = Toolbar::new(self.window_size().0);
            let (x, y, w, h) = toolbar.buttons()[index].rect;
            (x + w / 2, y + h / 2)
        }

        pub fn disconnect_button(&self) -> (i32, i32) {
            self.button(DISCONNECT)
        }

        pub fn colours_button(&self) -> (i32, i32) {
            self.button(COLOURS)
        }
    }

    pub fn key_down(key: Keycode, keymod: Mod) -> Event {
        Event::KeyDown { timestamp: 0, window_id: 0, keycode: Some(key), scancode: None, keymod, repeat: false }
    }

    pub fn key_up(key: Keycode) -> Event {
        Event::KeyUp { timestamp: 0, window_id: 0, keycode: Some(key), scancode: None, keymod: Mod::NOMOD, repeat: false }
    }

    pub fn click(pos: (i32, i32)) -> Vec<Event> {
        let (x, y) = pos;
        vec![
            Event::MouseButtonDown { timestamp: 0, window_id: 0, which: 0, mouse_btn: MouseButton::Left, clicks: 1, x, y },
            Event::MouseButtonUp { timestamp: 0, window_id: 0, which: 0, mouse_btn: MouseButton::Left, clicks: 1, x, y },
        ]
    }

    pub fn quit() -> Event {
        Event::Quit { timestamp: 0 }
    }

    pub fn push(sender: &EventSender, events: Vec<Event>) {
        for event in events {
            sender.push_event(event).expect("push event");
        }
    }

    /// Pushes `events` from another thread once `ready` holds, checking for
    /// up to `WAIT`. Join it (it returns whether it pushed) before the test
    /// ends, so nothing reaches a later test's SDL.
    pub fn push_when(
        sender: EventSender,
        ready: impl Fn() -> bool + Send + 'static,
        events: Vec<Event>,
    ) -> JoinHandle<bool> {
        std::thread::spawn(move || {
            let deadline = Instant::now() + WAIT;
            while !ready() {
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            push(&sender, events);
            true
        })
    }

    /// Ends a session that hangs: pushes Quit after `WAIT` unless dropped
    /// first.
    pub struct Watchdog {
        cancel: Option<mpsc::Sender<()>>,
        thread: Option<JoinHandle<()>>,
        pub fired: Arc<AtomicBool>,
    }

    impl Watchdog {
        pub fn start(sender: EventSender) -> Watchdog {
            let (cancel, cancelled) = mpsc::channel::<()>();
            let fired = Arc::new(AtomicBool::new(false));
            let flag = fired.clone();
            let thread = std::thread::spawn(move || {
                if let Err(mpsc::RecvTimeoutError::Timeout) = cancelled.recv_timeout(WAIT) {
                    flag.store(true, Ordering::SeqCst);
                    let _ = sender.push_event(quit());
                }
            });
            Watchdog { cancel: Some(cancel), thread: Some(thread), fired }
        }

        pub fn fired(&self) -> bool {
            self.fired.load(Ordering::SeqCst)
        }
    }

    impl Drop for Watchdog {
        fn drop(&mut self) {
            drop(self.cancel.take());
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    /// Records every D-Bus call it would have made and answers `true`.
    #[derive(Clone, Default)]
    pub struct FakeBlocker(pub Arc<Mutex<Vec<bool>>>);

    impl ShortcutBlocker for FakeBlocker {
        fn call(&mut self, blocked: bool) -> bool {
            self.0.lock().unwrap().push(blocked);
            true
        }
    }

    impl FakeBlocker {
        pub fn calls(&self) -> Vec<bool> {
            self.0.lock().unwrap().clone()
        }
    }

    #[derive(Default)]
    pub struct ClipState {
        pub text: Option<String>,
    }

    /// A desktop clipboard the test can see into from any thread.
    #[derive(Clone, Default)]
    pub struct FakeClipboard(pub Arc<Mutex<ClipState>>);

    impl FakeClipboard {
        pub fn holding(text: &str) -> FakeClipboard {
            let clip = FakeClipboard::default();
            clip.0.lock().unwrap().text = Some(text.to_string());
            clip
        }
    }

    impl LocalClipboard for FakeClipboard {
        fn read(&mut self) -> Option<String> {
            self.0.lock().unwrap().text.clone()
        }

        fn write(&mut self, text: &str) -> Result<(), ()> {
            self.0.lock().unwrap().text = Some(text.to_string());
            Ok(())
        }
    }

    /// A session log in a fresh temporary directory, removed on drop.
    pub struct Log {
        pub log: SessionLog,
        dir: PathBuf,
    }

    impl Log {
        pub fn new() -> Log {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let dir = std::env::temp_dir().join(format!("vnc-ui-session-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let log = SessionLog::new(dir.join("session.log"));
            Log { log, dir }
        }

        pub fn text(&self) -> String {
            std::fs::read_to_string(self.log.path()).unwrap_or_default()
        }
    }

    impl Drop for Log {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// What the hooks saw.
    #[derive(Default)]
    pub struct Seen {
        pub prompts: Vec<CertInfo>,
        pub connected: usize,
        pub colours: Vec<u8>,
        pub screens: Vec<String>,
    }

    /// Run a session on the test thread with fake platform pieces. `connected`
    /// runs from the `on_connected` hook; `answer` answers trust prompts.
    pub fn run(
        ui: &Ui,
        params: ConnectParams,
        log: &mut Log,
        blocker: &FakeBlocker,
        clipboard: Option<FakeClipboard>,
        answer: TrustAnswer,
        mut connected: impl FnMut(),
    ) -> (Result<(), ClientError>, Duration, Seen) {
        let mut seen = Seen::default();
        let watchdog = Watchdog::start(ui.sender());
        let started = Instant::now();
        let outcome = {
            let mut prompt = |info: &CertInfo| {
                seen.prompts.push(info.clone());
                answer
            };
            let mut on_connected = || {
                seen.connected += 1;
                connected();
            };
            let mut on_colours = |bits: u8| seen.colours.push(bits);
            let mut on_screen = |screen: &str| seen.screens.push(screen.to_string());
            let hooks = Hooks {
                prompt: &mut prompt,
                on_connected: &mut on_connected,
                on_colours: &mut on_colours,
                on_screen: &mut on_screen,
            };
            let platform = TestPlatform {
                blocker: Box::new(blocker.clone()),
                clipboard: clipboard.map(|c| Box::new(c) as Box<dyn LocalClipboard>),
            };
            session::run_for_test(&ui.sdl, &ui.video, params, "single".to_string(), &mut log.log, hooks, platform)
        };
        let elapsed = started.elapsed();
        assert!(!watchdog.fired(), "the session did not end by itself within {WAIT:?}");
        drop(watchdog);
        (outcome, elapsed, seen)
    }
}

use sdl2::keyboard::{Keycode, Mod};
use serial_test::serial;

const XK_A: u32 = 0x0061;
const XK_B: u32 = 0x0062;

#[test]
#[serial]
fn ui_session_types_keys_and_disconnects() {
    let (port, recorder) = serve(FakeConfig { script: updates(1, SceneEncoding::Raw), ..FakeConfig::default() });
    let ui = ui::ui();
    let mut log = ui::Log::new();
    let blocker = ui::FakeBlocker::default();
    let sender = ui.sender();
    let (w, h) = ui.window_size();
    let disconnect = ui.disconnect_button();
    let (outcome, elapsed, seen) =
        ui::run(&ui, params(port, 32), &mut log, &blocker, Some(ui::FakeClipboard::default()), TrustAnswer::Reject, || {
            let mut events = vec![ui::key_down(Keycode::A, Mod::NOMOD), ui::key_up(Keycode::A)];
            events.extend(ui::click((w / 2, h / 2)));
            events.extend(ui::click(disconnect));
            ui::push(&sender, events);
        });

    assert!(outcome.is_ok(), "{outcome:?}");
    assert!(elapsed < WAIT, "took {elapsed:?}");
    assert_eq!(seen.connected, 1);
    let recorded = recorder.wait_until(|r| r.key_events().len() == 2 && r.client_closed);
    assert_eq!(recorded.key_events(), vec![(XK_A, true), (XK_A, false)]);
    let pointers = recorded.pointer_events();
    assert!(pointers.iter().any(|&(mask, _, _)| mask == 1), "no press reached the server: {pointers:?}");
    assert!(pointers.iter().any(|&(mask, _, _)| mask == 0), "no release reached the server: {pointers:?}");
    assert_eq!(pointers.len(), 2, "the Disconnect click must not be forwarded: {pointers:?}");
    assert_eq!(blocker.calls().last(), Some(&false), "the keyboard was not released");

    let text = log.text();
    let line = format!("connected to 127.0.0.1:{port} — 320x240 32bpp BGRA, desktop 'smoke-desktop'");
    assert!(text.contains(&line), "{text}");
    assert!(text.contains("clipboard: local clipboard is NOT readable"), "{text}");
}

#[test]
#[serial]
fn ui_session_quit_before_connecting_stops_the_connection() {
    // Accepts (through the backlog) but never says a word.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let ui = ui::ui();
    ui::push(&ui.sender(), vec![ui::quit()]);
    let mut log = ui::Log::new();
    let blocker = ui::FakeBlocker::default();
    let (outcome, elapsed, seen) =
        ui::run(&ui, params(port, 32), &mut log, &blocker, None, TrustAnswer::Reject, || {});
    assert!(outcome.is_ok(), "{outcome:?}");
    assert!(elapsed < Duration::from_secs(2), "took {elapsed:?}");
    assert_eq!(seen.connected, 0);
    assert!(blocker.calls().is_empty(), "no window, nothing to release: {:?}", blocker.calls());
    drop(listener);
}

#[test]
#[serial]
fn ui_session_asks_the_prompt_hook_about_an_unknown_certificate() {
    let config = FakeConfig { vencrypt: Some(certificate().clone()), script: updates(1, SceneEncoding::Raw), ..FakeConfig::default() };
    let (port, recorder) = serve(config);
    let mut p = params(port, 32);
    p.tls = TlsPolicy { interactive: true, ..TlsPolicy::default() };
    let ui = ui::ui();
    let mut log = ui::Log::new();
    let blocker = ui::FakeBlocker::default();
    let sender = ui.sender();
    let disconnect = ui.disconnect_button();
    let (outcome, _, seen) = ui::run(&ui, p, &mut log, &blocker, None, TrustAnswer::Once, || {
        ui::push(&sender, ui::click(disconnect));
    });
    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(seen.prompts.len(), 1);
    assert_eq!(seen.prompts[0].fingerprint, certificate().fingerprint());
    assert_eq!(seen.connected, 1);
    assert_eq!(recorder.snapshot().auth_ok, Some(true));
}

/// Runs a TLS session whose certificate prompt is `prompt`, and reports
/// whether SDL text input was on when the session reached `on_connected`
/// (after every prompt, just before the window and its loop) and when the
/// session ended.
fn text_input_after_prompt(prompt: &mut dyn FnMut(&ui::Ui, &CertInfo) -> TrustAnswer) -> (bool, bool) {
    let config = FakeConfig { vencrypt: Some(certificate().clone()), script: updates(1, SceneEncoding::Raw), ..FakeConfig::default() };
    let (port, recorder) = serve(config);
    let mut p = params(port, 32);
    p.tls = TlsPolicy { interactive: true, ..TlsPolicy::default() };
    let ui = ui::ui();
    let mut log = ui::Log::new();
    let blocker = ui::FakeBlocker::default();
    let sender = ui.sender();
    let disconnect = ui.disconnect_button();
    let watchdog = ui::Watchdog::start(ui.sender());
    let mut at_loop = None;
    let mut prompts = 0;
    let outcome = {
        let mut ask = |info: &CertInfo| {
            prompts += 1;
            prompt(&ui, info)
        };
        let mut on_connected = || {
            at_loop = Some(ui.video.text_input().is_active());
            ui::push(&sender, ui::click(disconnect));
        };
        let hooks = vnc_client::session::Hooks {
            prompt: &mut ask,
            on_connected: &mut on_connected,
            on_colours: &mut |_| {},
            on_screen: &mut |_| {},
        };
        let platform = vnc_client::session::TestPlatform { blocker: Box::new(blocker.clone()), clipboard: None };
        vnc_client::session::run_for_test(&ui.sdl, &ui.video, p, "single".into(), &mut log.log, hooks, platform)
    };
    assert!(!watchdog.fired(), "the session did not end by itself");
    drop(watchdog);
    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(prompts, 1);
    assert_eq!(recorder.snapshot().auth_ok, Some(true));
    (at_loop.expect("the session connected"), ui.video.text_input().is_active())
}

#[test]
#[serial]
fn ui_session_text_input_is_on_after_the_real_trust_dialog() {
    let (at_loop, at_end) = text_input_after_prompt(&mut |ui, info| {
        // The real dialog, answered with Enter (trust once).
        ui::push(&ui.sender(), vec![ui::key_down(Keycode::Return, Mod::NOMOD)]);
        let mut dialog = vnc_client::ui::dialogs::TrustDialog::new(info.clone(), "fake".into());
        match vnc_client::ui::dialogs::run(&ui.sdl, &ui.video, &mut dialog, "Unrecognised certificate") {
            vnc_client::ui::dialogs::Outcome::Once => TrustAnswer::Once,
            other => panic!("the dialog answered {other:?}"),
        }
    });
    assert!(at_loop, "text input was off when the session loop started");
    assert!(at_end, "text input was off during the session");
}

#[test]
#[serial]
fn ui_session_turns_text_input_back_on_after_a_prompt_that_turned_it_off() {
    let (at_loop, _) = text_input_after_prompt(&mut |ui, _| {
        ui.video.text_input().stop();
        TrustAnswer::Once
    });
    assert!(at_loop, "text input was off when the session loop started");
}

#[test]
#[serial]
fn ui_session_a_declined_certificate_ends_the_session_with_the_error() {
    let config = FakeConfig { vencrypt: Some(certificate().clone()), ..FakeConfig::default() };
    let (port, _recorder) = serve(config);
    let mut p = params(port, 32);
    p.tls = TlsPolicy { interactive: true, ..TlsPolicy::default() };
    let ui = ui::ui();
    let mut log = ui::Log::new();
    let blocker = ui::FakeBlocker::default();
    let (outcome, _, seen) = ui::run(&ui, p, &mut log, &blocker, None, TrustAnswer::Reject, || {});
    assert!(matches!(outcome, Err(ClientError::TlsTrust(_))), "{outcome:?}");
    assert_eq!(seen.prompts.len(), 1);
    assert_eq!(seen.connected, 0);
}

#[test]
#[serial]
fn ui_session_server_cut_text_reaches_the_local_clipboard() {
    let script = vec![update(1), ServerStep::CutText("from the remote".into()), ServerStep::Close];
    let (port, _recorder) = serve(FakeConfig { script, ..FakeConfig::default() });
    let ui = ui::ui();
    let mut log = ui::Log::new();
    let blocker = ui::FakeBlocker::default();
    // No fake: the session's own SDL clipboard, which the dummy driver keeps
    // in memory.
    let (outcome, _, _) = ui::run(&ui, params(port, 32), &mut log, &blocker, None, TrustAnswer::Reject, || {});
    assert!(matches!(outcome, Err(ClientError::ConnectionClosed)), "{outcome:?}");
    assert_eq!(ui.video.clipboard().clipboard_text().unwrap(), "from the remote");
    let text = log.text();
    assert!(text.contains("clipboard: received 15 characters from the remote and applied them locally"), "{text}");
}

#[test]
#[serial]
fn ui_session_server_closing_returns_the_error_and_releases_the_keyboard() {
    let (port, _recorder) = serve(FakeConfig { script: vec![update(1), ServerStep::Close], ..FakeConfig::default() });
    let ui = ui::ui();
    let mut log = ui::Log::new();
    let blocker = ui::FakeBlocker::default();
    let (outcome, elapsed, seen) =
        ui::run(&ui, params(port, 32), &mut log, &blocker, Some(ui::FakeClipboard::default()), TrustAnswer::Reject, || {});
    assert!(matches!(outcome, Err(ClientError::ConnectionClosed)), "{outcome:?}");
    assert!(elapsed < WAIT, "took {elapsed:?}");
    assert_eq!(seen.connected, 1);
    assert_eq!(blocker.calls().last(), Some(&false), "the keyboard was not released: {:?}", blocker.calls());
}

#[test]
#[serial]
fn ui_session_ctrl_alt_v_types_the_clipboard_as_keys() {
    let (port, recorder) = serve(FakeConfig { script: updates(1, SceneEncoding::Raw), ..FakeConfig::default() });
    let ui = ui::ui();
    let mut log = ui::Log::new();
    let blocker = ui::FakeBlocker::default();
    let sender = ui.sender();
    let typed = recorder.clone();
    let finisher = ui::push_when(ui.sender(), move || typed.snapshot().key_events().len() >= 4, ui::click(ui.disconnect_button()));
    let shortcut = Mod::LCTRLMOD | Mod::LALTMOD;
    let (outcome, _, _) =
        ui::run(&ui, params(port, 32), &mut log, &blocker, Some(ui::FakeClipboard::holding("ab")), TrustAnswer::Reject, || {
            ui::push(&sender, vec![ui::key_down(Keycode::V, shortcut), ui::key_up(Keycode::V)]);
        });
    assert!(finisher.join().unwrap(), "the clipboard was never typed");
    assert!(outcome.is_ok(), "{outcome:?}");
    let recorded = recorder.wait_until(|r| r.client_closed);
    // No 'v' at all: the shortcut is local.
    assert_eq!(recorded.key_events(), vec![(XK_A, true), (XK_A, false), (XK_B, true), (XK_B, false)]);
    let text = log.text();
    assert!(text.contains("clipboard: typing 2 characters into the remote as keystrokes"), "{text}");
}

#[test]
#[serial]
fn ui_session_toolbar_requests_reach_the_hooks_and_the_server() {
    let (port, recorder) = serve(FakeConfig { script: updates(1, SceneEncoding::Raw), ..FakeConfig::default() });
    let ui = ui::ui();
    let mut log = ui::Log::new();
    let blocker = ui::FakeBlocker::default();
    let sender = ui.sender();
    let colours = ui.colours_button();
    let switched = recorder.clone();
    let finisher =
        ui::push_when(ui.sender(), move || switched.snapshot().pixel_formats().len() >= 2, ui::click(ui.disconnect_button()));
    let shortcut = Mod::LCTRLMOD | Mod::LALTMOD;
    let (outcome, _, seen) =
        ui::run(&ui, params(port, 32), &mut log, &blocker, Some(ui::FakeClipboard::default()), TrustAnswer::Reject, || {
            let mut events = vec![ui::key_down(Keycode::S, shortcut), ui::key_up(Keycode::S)];
            events.extend(ui::click(colours));
            ui::push(&sender, events);
        });
    assert!(finisher.join().unwrap(), "the colour depth never changed");
    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(seen.screens, vec!["left".to_string()]);
    assert_eq!(seen.colours, vec![16]);
    let recorded = recorder.wait_until(|r| r.client_closed);
    assert!(recorded.key_events().is_empty(), "{:?}", recorded.key_events());
    let text = log.text();
    assert!(text.contains("pointer now placed for the left screen, across a remote desktop of 640x240+0+0"), "{text}");
    assert!(text.contains("colour depth changed to 16 bits per pixel"), "{text}");
}
