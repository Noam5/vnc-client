"""The whole client against a real socket and a real RFB server.

This catches what unit tests structurally cannot: a wrong pixel channel order,
a handshake that desynchronises, input translated correctly but never actually
written, a client that requests full frames forever, or a TLS upgrade that
leaves the stream unusable. Runs headless via SDL's dummy video driver.
"""
import asyncio
import contextlib
import struct

import pygame
import pytest

import rfb_test_server as srv
import security
import viewer
import vnc_client
from viewer import Toolbar

PASSWORD = "testpw"
XK_h = 0x0068
# The toolbar takes the top of the window, so the centre of the remote screen
# sits that far down in window coordinates.
CLICK_REMOTE = (srv.WIDTH // 2, srv.HEIGHT // 2)
CLICK_WINDOW = (CLICK_REMOTE[0], CLICK_REMOTE[1] + Toolbar.HEIGHT)
OPEN = security.TlsPolicy(insecure=True)


@pytest.fixture(scope="module")
def certificate():
    """One throwaway self-signed cert for the whole module; RSA is slow."""
    cert = srv.Certificate()
    yield cert
    cert.cleanup()


@pytest.fixture
def recording_window(monkeypatch):
    frames = []

    class RecordingWindow(viewer.Window):
        def draw(self, rgba):
            frames.append(rgba.copy())
            super().draw(rgba)

    monkeypatch.setattr(vnc_client, "Window", RecordingWindow)
    yield frames
    pygame.quit()


async def _serve(certificate=None, send_failure_reason=True, copy_rect_after=None,
                 encoding="raw", bell_after=None, cut_text_after=None):
    recorder = srv.Recorder()
    ready, box = asyncio.Event(), []
    task = asyncio.create_task(
        srv.serve(
            PASSWORD, recorder, ready, box,
            certificate=certificate,
            send_failure_reason=send_failure_reason,
            copy_rect_after=copy_rect_after,
            encoding=encoding,
            bell_after=bell_after,
            cut_text_after=cut_text_after,
        )
    )
    await ready.wait()
    return recorder, box[0], task


async def _cancel(task):
    if not task.done():
        task.cancel()
    with contextlib.suppress(asyncio.CancelledError):
        await task


async def _shutdown(task):
    # Let the connection handler observe EOF and close its socket before the
    # listener goes away, or it is garbage collected unclosed.
    await asyncio.sleep(0.05)
    task.cancel()
    with contextlib.suppress(asyncio.CancelledError):
        await task


async def _inject(frames, deadline=20.0):
    # Wait for a window to exist AND a frame to have been drawn. Posting before
    # pygame is initialised silently discards the events, including QUIT, which
    # leaves the session running forever.
    waited, step = 0.0, 0.01
    while not (pygame.display.get_init() and frames):
        await asyncio.sleep(step)
        waited += step
        if waited > deadline:
            raise AssertionError(
                f"no frame drawn within {deadline}s "
                f"(display={pygame.display.get_init()}, frames={len(frames)})"
            )
    event = pygame.event.Event
    pygame.event.post(event(pygame.KEYDOWN, {"key": pygame.K_h, "unicode": "h", "mod": 0}))
    pygame.event.post(event(pygame.KEYUP, {"key": pygame.K_h, "unicode": ""}))
    pygame.event.post(event(pygame.MOUSEMOTION, {"pos": CLICK_WINDOW}))
    pygame.event.post(event(pygame.MOUSEBUTTONDOWN, {"button": 1, "pos": CLICK_WINDOW}))
    pygame.event.post(event(pygame.MOUSEBUTTONUP, {"button": 1, "pos": CLICK_WINDOW}))
    await asyncio.sleep(0.3)
    pygame.event.post(event(pygame.QUIT, {}))


async def _session(frames, tls=OPEN, certificate=None, colours=32,
                   copy_rect_after=None, encoding="raw"):
    recorder, port, server = await _serve(
        certificate, copy_rect_after=copy_rect_after, encoding=encoding
    )
    session = asyncio.create_task(
        vnc_client.run("127.0.0.1", port, PASSWORD, tls, colours=colours)
    )
    injector = asyncio.create_task(_inject(frames))
    try:
        done, _ = await asyncio.wait(
            {session, injector}, timeout=60, return_when=asyncio.FIRST_EXCEPTION
        )
        # An injector failure means QUIT was never posted, so the session would
        # otherwise hang and report a timeout instead of the real reason.
        if injector in done and injector.exception() is not None:
            await _cancel(session)
            raise injector.exception()
        if session not in done:
            await _cancel(session)
            raise AssertionError("session did not end after QUIT was posted")
        await session
    finally:
        await _cancel(injector)
        await _shutdown(server)
    assert recorder.error is None, recorder.error
    return recorder


# --- plain VNC authentication ------------------------------------------------

async def test_session_authenticates_streams_and_forwards_input(recording_window):
    frames = recording_window
    recorder = await _session(frames)

    # The server recomputed the DES challenge response itself and it matched.
    assert recorder.client_version == "RFB 003.008"
    assert recorder.auth_ok is True

    requests = recorder.of_kind("FramebufferUpdateRequest")
    assert len(requests) >= 2
    assert requests[0][0] == 0, "first request must ask for the whole screen"
    assert all(r[0] == 1 for r in requests[1:]), "later requests must be incremental"

    keys = [(struct.unpack(">I", b[3:7])[0], b[0]) for b in recorder.of_kind("KeyEvent")]
    assert keys == [(XK_h, 1), (XK_h, 0)]

    # Arriving at the centre of the remote screen proves the toolbar inset is
    # applied to the window-to-framebuffer mapping.
    pointers = [struct.unpack(">BHH", b[0:5]) for b in recorder.of_kind("PointerEvent")]
    assert (1, *CLICK_REMOTE) in pointers, "button press never reached the server"
    assert (0, *CLICK_REMOTE) in pointers, "button release never reached the server"

    assert len(frames) >= 2


async def test_framebuffer_decodes_with_the_right_channel_order(recording_window):
    frames = recording_window
    await _session(frames)

    # The server paints red on the left and blue on the right, as BGRA on the
    # wire. Swapped channels would silently invert them.
    last = frames[-1]
    assert tuple(last[0, 10][:3]) == (255, 0, 0)
    assert tuple(last[0, 310][:3]) == (0, 0, 255)
    green_rows = [y for y in range(srv.HEIGHT) if tuple(last[y, 160][:3]) == (0, 255, 0)]
    assert len(green_rows) == 40


async def test_wrong_password_is_rejected_by_the_server():
    recorder, port, server = await _serve()
    try:
        with pytest.raises(PermissionError):
            await asyncio.wait_for(
                security.open_client("127.0.0.1", port, "wrong-password", OPEN),
                timeout=30,
            )
    finally:
        await _shutdown(server)
    assert recorder.auth_ok is False


async def test_failed_handshake_still_closes_the_socket(monkeypatch):
    recorder, port, server = await _serve()
    opened = []
    real_open = asyncio.open_connection

    async def recording_open(host, port, **kwargs):
        reader, writer = await real_open(host, port, **kwargs)
        opened.append(writer)
        return reader, writer

    monkeypatch.setattr(asyncio, "open_connection", recording_open)
    try:
        with pytest.raises(PermissionError):
            await security.open_client("127.0.0.1", port, "wrong-password", OPEN)
    finally:
        await _shutdown(server)

    assert len(opened) == 1
    assert opened[0].is_closing(), "socket left open after a failed handshake"


# --- VeNCrypt X509Vnc over real TLS -----------------------------------------

async def test_vencrypt_session_works_end_to_end(recording_window, certificate):
    frames = recording_window
    tls = security.TlsPolicy(fingerprint=certificate.fingerprint)
    recorder = await _session(frames, tls=tls, certificate=certificate)

    assert recorder.tls_established is True
    assert recorder.chosen_subtype == srv.X509_VNC
    assert recorder.auth_ok is True, "VNC auth must run inside the tunnel"

    # Everything after the upgrade has to keep working through TLS.
    assert len(recorder.of_kind("FramebufferUpdateRequest")) >= 2
    assert len(frames) >= 2
    assert tuple(frames[-1][0, 10][:3]) == (255, 0, 0)


async def test_pinned_fingerprint_with_colons_and_capitals_is_accepted(certificate):
    noisy = ":".join(
        certificate.fingerprint[i : i + 2] for i in range(0, 64, 2)
    ).upper()
    recorder, port, server = await _serve(certificate)
    try:
        client = await security.open_client(
            "127.0.0.1", port, PASSWORD, security.TlsPolicy(fingerprint=noisy)
        )
        assert client.video.width == srv.WIDTH
        await security.close_stream(client.writer)
    finally:
        await _shutdown(server)


async def test_mismatched_fingerprint_aborts_the_connection(certificate):
    recorder, port, server = await _serve(certificate)
    try:
        with pytest.raises(security.TlsTrustError, match="mismatch"):
            await security.open_client(
                "127.0.0.1", port, PASSWORD, security.TlsPolicy(fingerprint="11" * 32)
            )
    finally:
        await _shutdown(server)
    # It must fail on the certificate, before ever sending the password.
    assert recorder.tls_established is True
    assert recorder.auth_ok is None


async def test_no_trust_policy_reports_the_actual_fingerprint(certificate):
    recorder, port, server = await _serve(certificate)
    try:
        with pytest.raises(security.TlsTrustError) as exc:
            await security.open_client(
                "127.0.0.1", port, PASSWORD, security.TlsPolicy()
            )
    finally:
        await _shutdown(server)
    assert certificate.fingerprint in str(exc.value)
    assert "--tls-fingerprint" in str(exc.value)


async def test_rejected_password_is_reported_even_with_no_reason_string():
    """RFB 3.8 says a reason string follows a failed SecurityResult, but real
    TigerVNC sends none and holds the connection open. Reading the reason
    unconditionally hangs the client instead of reporting the bad password."""
    recorder, port, server = await _serve(send_failure_reason=False)
    try:
        with pytest.raises(PermissionError):
            await asyncio.wait_for(
                security.open_client("127.0.0.1", port, "wrong-password", OPEN),
                timeout=10,
            )
    finally:
        await _shutdown(server)
    assert recorder.auth_ok is False


# --- interactive trust decisions over real TLS -------------------------------

class FakeArgs:
    """Stands in for parsed CLI arguments."""

    def __init__(self, **kwargs):
        self.tls_fingerprint = kwargs.get("tls_fingerprint")
        self.tls_ca = kwargs.get("tls_ca")
        self.tls_insecure = kwargs.get("tls_insecure", False)


async def test_an_accepted_trust_prompt_lets_the_session_connect(certificate):
    asked = []

    def prompt(info):
        asked.append(info)
        return True

    recorder, port, server = await _serve(certificate)
    try:
        client = await security.open_client(
            "127.0.0.1", port, PASSWORD, security.TlsPolicy(prompt=prompt)
        )
        assert client.video.width == srv.WIDTH
        await security.close_stream(client.writer)
    finally:
        await _shutdown(server)

    assert len(asked) == 1, "the prompt must be asked exactly once"
    assert asked[0].fingerprint == certificate.fingerprint
    assert asked[0].self_signed is True
    assert recorder.auth_ok is True


async def test_a_declined_trust_prompt_stops_before_the_password_is_sent(certificate):
    recorder, port, server = await _serve(certificate)
    try:
        with pytest.raises(security.TlsTrustError, match="declined"):
            await security.open_client(
                "127.0.0.1", port, PASSWORD,
                security.TlsPolicy(prompt=lambda info: False),
            )
    finally:
        await _shutdown(server)
    assert recorder.tls_established is True
    assert recorder.auth_ok is None, "password must not be sent to an untrusted cert"


async def test_trusting_always_means_the_prompt_is_skipped_next_time(
    certificate, tmp_path
):
    """The whole point of remembering: connect once with a decision, then not
    be asked again."""
    from store import Store

    store = Store(root=tmp_path)
    args = FakeArgs()

    # First connection: unknown host, so a prompt is offered. Accept and persist.
    first = vnc_client._tls_policy("127.0.0.1", 5900, args, store, interactive=True)
    assert first.prompt is not None
    assert first.fingerprint is None

    store.trust("127.0.0.1", 5900, certificate.fingerprint)

    # Second connection: pinned, and no prompt in sight.
    second = vnc_client._tls_policy("127.0.0.1", 5900, args, store, interactive=True)
    assert second.prompt is None
    assert second.fingerprint == certificate.fingerprint

    # And it really works against the server.
    recorder, port, server = await _serve(certificate)
    try:
        pinned = security.TlsPolicy(fingerprint=store.fingerprint_for("127.0.0.1", 5900))
        client = await security.open_client("127.0.0.1", port, PASSWORD, pinned)
        assert client.video.width == srv.WIDTH
        await security.close_stream(client.writer)
    finally:
        await _shutdown(server)


def test_explicit_tls_flags_override_a_remembered_fingerprint(tmp_path):
    from store import Store

    store = Store(root=tmp_path)
    store.trust("10.0.0.5", 5900, "aa" * 32)
    policy = vnc_client._tls_policy(
        "10.0.0.5", 5900, FakeArgs(tls_insecure=True), store, interactive=True
    )
    assert policy.insecure is True
    assert policy.fingerprint is None


def test_a_scripted_run_never_opens_a_trust_prompt(tmp_path):
    from store import Store

    policy = vnc_client._tls_policy(
        "10.0.0.5", 5900, FakeArgs(), Store(root=tmp_path), interactive=False
    )
    assert policy.prompt is None
    assert policy.fingerprint is None


# --- colour depth and CopyRect over a real socket ---------------------------

@pytest.mark.parametrize("bits", [32, 16, 8])
async def test_a_session_at_each_colour_depth_decodes_correctly(recording_window, bits):
    """The server encodes into whatever format we dictate, and we decode it.
    Pure primaries survive every depth exactly, so they make a clean check
    that the shifts and masks agree at both ends."""
    frames = recording_window
    recorder = await _session(frames, colours=bits)

    assert recorder.pixel_format is not None, "the server never saw SetPixelFormat"
    assert recorder.pixel_format["bits"] == bits

    last = frames[-1]
    assert tuple(last[0, 10][:3]) == (255, 0, 0), "left half should be red"
    assert tuple(last[0, 310][:3]) == (0, 0, 255), "right half should be blue"


async def test_a_lower_depth_really_sends_fewer_bytes():
    """Raw rectangles are sized by the format, so a lower depth is fewer bytes
    on the wire for the same screen."""
    sizes = {}
    for bits in (32, 8):
        recorder, port, server = await _serve()
        try:
            client = await security.open_client(
                "127.0.0.1", port, PASSWORD, OPEN, colours=bits
            )
            client.video.refresh()
            await client.drain()
            await client.read()
            sizes[bits] = client.video.format.size_for(srv.WIDTH, srv.HEIGHT)
            await security.close_stream(client.writer)
        finally:
            await _shutdown(server)
    assert sizes[8] * 4 == sizes[32], f"expected a quarter the bytes, got {sizes}"


async def test_a_copyrect_update_is_applied_to_the_framebuffer(recording_window):
    """CopyRect is what makes dragging a window cheap: the server names a
    rectangle already on screen instead of resending its pixels."""
    frames = recording_window
    await _session(frames, copy_rect_after=3)

    last = frames[-1]
    width, height = srv.COPY_SIZE
    dest_x, dest_y = srv.COPY_DEST
    source_x, source_y = srv.COPY_SOURCE
    destination = last[dest_y : dest_y + height, dest_x : dest_x + width]
    # The source is the blue right half, so the copy must have turned this
    # corner of the red left half blue.
    assert tuple(destination[height // 2, width // 2][:3]) == (0, 0, 255)
    assert (destination[:, :, 2] == 255).all()


async def test_a_session_does_not_hang_waiting_for_a_tls_shutdown(monkeypatch):
    """Closing a TLS stream waits for the peer to finish the SSL shutdown, and
    asyncio's default patience for that is 30 seconds. A peer that never
    answers must not freeze the client on the way out."""
    import time

    class HangingWriter:
        def __init__(self):
            self.closed = False

        def close(self):
            self.closed = True

        async def wait_closed(self):
            await asyncio.sleep(3600)

    writer = HangingWriter()

    class FakeClient:
        def __init__(self):
            self.writer = writer

    async def fake_open_client(*args, **kwargs):
        return FakeClient()

    monkeypatch.setattr(security, "open_client", fake_open_client)

    started = time.perf_counter()
    async with vnc_client.open_session("10.0.0.1", 5900, None, OPEN):
        pass
    elapsed = time.perf_counter() - started

    assert writer.closed, "the socket must still be closed"
    assert elapsed < 10, f"waited {elapsed:.1f}s for a shutdown that never came"


def test_the_depth_chosen_in_the_dialog_beats_any_command_line_default(monkeypatch, tmp_path):
    """The dialog is the source of truth now, so an explicit selection must
    override whatever the command line defaulted to."""
    from store import Store

    seen = {}

    async def fake_run(host, port, password, tls, on_connected=None,
                       colours=32, on_colours=None, log=None, **kwargs):
        seen["colours"] = colours

    monkeypatch.setattr(vnc_client, "run", fake_run)
    vnc_client._attempt(
        "h", 5900, "pw", FakeArgs(), Store(root=tmp_path),
        interactive=False, colours=8,
    )
    assert seen["colours"] == 8


def test_a_mid_session_depth_change_is_remembered_for_next_time(monkeypatch, tmp_path):
    from store import Store

    store = Store(root=tmp_path)

    async def fake_run(host, port, password, tls, on_connected=None,
                       colours=32, on_colours=None, log=None, **kwargs):
        on_connected()          # connected at the chosen depth
        on_colours(16)          # then the user cycles it down

    monkeypatch.setattr(vnc_client, "run", fake_run)
    vnc_client._attempt(
        "slowhost", 5900, "pw", FakeArgs(), store, interactive=False, colours=32,
    )
    assert store.depth_for("slowhost", 5900) == 16


async def test_switching_depth_mid_session_renegotiates_and_still_decodes(
    recording_window, monkeypatch
):
    """The dangerous path: updates requested under the old format are still in
    flight when the switch happens, and carry no marker saying so. If the
    sequencing is wrong the screen fills with garbage, so this checks the
    picture is still right afterwards."""
    frames = recording_window
    windows = []
    patched = vnc_client.Window

    class Capturing(patched):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, **kwargs)
            windows.append(self)

    monkeypatch.setattr(vnc_client, "Window", Capturing)

    recorder, port, server = await _serve()
    session = asyncio.create_task(
        vnc_client.run("127.0.0.1", port, PASSWORD, OPEN, colours=32)
    )

    async def drive():
        for _ in range(500):
            if frames and windows:
                break
            await asyncio.sleep(0.01)
        before = len(frames)
        windows[-1].cycle_colours()          # 32 -> 16
        for _ in range(500):
            if len(frames) > before + 3:
                break
            await asyncio.sleep(0.01)
        await asyncio.sleep(0.2)
        pygame.event.post(pygame.event.Event(pygame.QUIT, {}))

    driver = asyncio.create_task(drive())
    try:
        await asyncio.wait({session, driver}, timeout=60,
                           return_when=asyncio.FIRST_EXCEPTION)
        await session
    finally:
        await _cancel(driver)
        await _shutdown(server)

    assert recorder.error is None, recorder.error
    formats = recorder.of_kind("SetPixelFormat")
    assert len(formats) == 2, f"expected an opening format and a switch, got {len(formats)}"
    assert recorder.pixel_format["bits"] == 16

    # The picture must survive the change, not turn to noise.
    last = frames[-1]
    assert tuple(last[0, 10][:3]) == (255, 0, 0), "left half still red"
    assert tuple(last[0, 310][:3]) == (0, 0, 255), "right half still blue"


# --- encodings a real server actually chooses -------------------------------

@pytest.mark.parametrize("bits", [32, 16, 8])
@pytest.mark.parametrize("encoding", ["zlib", "tiled"])
async def test_a_session_survives_the_encodings_a_real_server_picks(
    recording_window, bits, encoding
):
    """The test server sent only full-screen Raw rectangles, but this client
    advertises ZLib first and real servers send partial rectangles for
    incremental updates. Those combinations were never exercised."""
    frames = recording_window
    recorder = await _session(frames, colours=bits, encoding=encoding)

    assert recorder.error is None, recorder.error
    assert recorder.pixel_format["bits"] == bits
    last = frames[-1]
    assert tuple(last[0, 10][:3]) == (255, 0, 0), "left half red"
    assert tuple(last[0, 310][:3]) == (0, 0, 255), "right half blue"


# --- messages other than framebuffer updates --------------------------------

@pytest.mark.parametrize("message", ["bell", "cut_text"])
async def test_a_session_survives_a_bell_or_a_clipboard_message(message):
    """RFC 6143 7.6: type 2 is Bell with no payload, type 3 is ServerCutText
    with a length and text. Getting them the wrong way round consumes bytes
    belonging to the next message, and the stream never recovers."""
    kwargs = {"bell_after": 2} if message == "bell" else {"cut_text_after": 2}
    recorder, port, server = await _serve(**kwargs)
    try:
        client = await security.open_client("127.0.0.1", port, PASSWORD, OPEN)
        # Pump several updates; the interleaved message must not desync us.
        for _ in range(6):
            client.video.refresh()
            await client.drain()
            await asyncio.wait_for(client.read(), timeout=5)
        assert client.video.is_complete()
        await security.close_stream(client.writer)
    finally:
        await _shutdown(server)
    assert recorder.error is None, recorder.error


# --- clipboard, both directions ---------------------------------------------

class SpyClipboard:
    """A local clipboard we can watch and change from the test."""

    def __init__(self, text=None):
        self.text = text
        self.writes = []

    def read(self):
        return self.text

    def write(self, text):
        self.text = text
        self.writes.append(text)


async def test_the_clipboard_travels_in_both_directions(recording_window, monkeypatch):
    frames = recording_window
    local = SpyClipboard("before connecting")
    recorder, port, server = await _serve(cut_text_after=2)
    session = asyncio.create_task(
        vnc_client.run("127.0.0.1", port, PASSWORD, OPEN, local_clipboard=local)
    )

    async def drive():
        for _ in range(600):
            if local.writes:                 # the remote's text arrived
                break
            await asyncio.sleep(0.01)
        local.text = "copied locally"        # now change it from this side
        for _ in range(600):
            if recorder.of_kind("ClientCutText"):
                break
            await asyncio.sleep(0.01)
        await asyncio.sleep(0.1)
        pygame.event.post(pygame.event.Event(pygame.QUIT, {}))

    driver = asyncio.create_task(drive())
    try:
        await asyncio.wait({session, driver}, timeout=60,
                           return_when=asyncio.FIRST_EXCEPTION)
        await session
    finally:
        await _cancel(driver)
        await _shutdown(server)

    assert recorder.error is None, recorder.error
    # Remote to local.
    assert local.writes == ["remote clipboard"], local.writes
    # Local to remote.
    pushed = recorder.of_kind("ClientCutText")
    assert pushed, "the local clipboard never reached the server"
    assert pushed[-1].decode("latin-1") == "copied locally"


async def test_the_clipboard_does_not_echo_back_and_forth(recording_window):
    """The failure mode worth guarding: text from the remote written locally
    looks like a local change and bounces back forever."""
    frames = recording_window
    local = SpyClipboard("start")
    recorder, port, server = await _serve(cut_text_after=2)
    session = asyncio.create_task(
        vnc_client.run("127.0.0.1", port, PASSWORD, OPEN, local_clipboard=local)
    )

    async def drive():
        for _ in range(600):
            if local.writes:
                break
            await asyncio.sleep(0.01)
        await asyncio.sleep(0.8)             # long enough for many polls
        pygame.event.post(pygame.event.Event(pygame.QUIT, {}))

    driver = asyncio.create_task(drive())
    try:
        await asyncio.wait({session, driver}, timeout=60,
                           return_when=asyncio.FIRST_EXCEPTION)
        await session
    finally:
        await _cancel(driver)
        await _shutdown(server)

    assert recorder.of_kind("ClientCutText") == [], "the remote's own text came back"


async def test_the_clipboard_can_be_typed_into_the_remote(recording_window, monkeypatch):
    """For a remote that cannot accept RFB cut text — a Wayland desktop whose
    server has no clipboard bridge — the clipboard is pushed across as
    keystrokes instead, which works wherever key forwarding does."""
    import struct as _struct

    frames = recording_window
    local = SpyClipboard("Hi\tthere\n")
    windows = []
    patched = vnc_client.Window

    class Capturing(patched):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, **kwargs)
            windows.append(self)

    monkeypatch.setattr(vnc_client, "Window", Capturing)
    recorder, port, server = await _serve()
    session = asyncio.create_task(
        vnc_client.run("127.0.0.1", port, PASSWORD, OPEN, local_clipboard=local)
    )

    async def drive():
        for _ in range(600):
            if frames and windows:
                break
            await asyncio.sleep(0.01)
        windows[-1].type_clipboard()
        for _ in range(600):
            if len(recorder.of_kind("KeyEvent")) >= 18:
                break
            await asyncio.sleep(0.01)
        await asyncio.sleep(0.1)
        pygame.event.post(pygame.event.Event(pygame.QUIT, {}))

    driver = asyncio.create_task(drive())
    try:
        await asyncio.wait({session, driver}, timeout=60,
                           return_when=asyncio.FIRST_EXCEPTION)
        await session
    finally:
        await _cancel(driver)
        await _shutdown(server)

    assert recorder.error is None, recorder.error
    events = [
        (_struct.unpack(">I", body[3:7])[0], bool(body[0]))
        for body in recorder.of_kind("KeyEvent")
    ]
    # "Hi\tthere\n" -> H i Tab t h e r e Return, each pressed then released.
    expected_keysyms = [0x0048, 0x0069, 0xFF09, 0x0074, 0x0068,
                        0x0065, 0x0072, 0x0065, 0xFF0D]
    pressed = [keysym for keysym, down in events if down]
    assert pressed == expected_keysyms, pressed
    assert all(
        events[index * 2 + 1] == (keysym, False)
        for index, keysym in enumerate(expected_keysyms)
    ), "every press must be followed by its release"
