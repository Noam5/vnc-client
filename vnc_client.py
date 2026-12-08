#!/usr/bin/env python3
"""A small interactive VNC client.

Connects to a VNC server, shows the remote desktop in a resizable window, and
forwards mouse and keyboard input.

The session runs as two tasks on one asyncio loop rather than as threads.
asyncvnc's read() blocks until the server sends something, so on an idle remote
desktop a single loop would freeze the UI; wrapping read() in a timeout is
worse, because a timeout part-way through a rectangle leaves unread bytes in
the stream and desynchronises it permanently. Instead one task owns the socket
and paces itself on the server's replies, and the other owns the window. Being
on the same loop, they share state without locks.
"""

from __future__ import annotations

import argparse
import asyncio
import contextlib
import os
import sys
import time
import warnings
from dataclasses import dataclass

# Must match StartupWMClass in the desktop entry (see launcher.py), or the
# taskbar shows a generic icon for the running window instead of ours. Both
# this and the banner suppression must precede any pygame import, directly or
# through our own modules.
WM_CLASS = "vnc-client"
os.environ.setdefault("PYGAME_HIDE_SUPPORT_PROMPT", "1")
os.environ.setdefault("SDL_VIDEO_X11_WMCLASS", WM_CLASS)
# pygame's FULLSCREEN is SDL's exclusive fullscreen, which SDL minimizes on
# every focus loss so the desktop video mode can be restored. Ours is the
# desktop mode already, so all that did was send the viewer to the taskbar on
# each Alt+Tab or click elsewhere.
os.environ.setdefault("SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS", "0")

# asyncvnc's VNC auth uses single-key TripleDES from cryptography's
# pre-deprecation location, which raises two warnings on every connection.
# There is nothing a user of this client can do about them; the risk they
# describe is handled by the version pin in requirements.txt and recorded
# under "Known fragility" in README.md.
warnings.filterwarnings("ignore", message="Single-key TripleDES")
warnings.filterwarnings("ignore", message="TripleDES has been moved")
from getpass import getpass
from typing import Callable, Mapping

import pygame

import clipboard as clipboard_module
import dialogs
import diagnostics
import security
import shortcuts as global_shortcuts
from input_map import KeyTracker, button_bit, key_event, keysyms_for_text, pointer_event
from session import ServerMessage
from store import DEFAULT_ROOT, Store
from viewer import (
    COLOURS, DISCONNECT, FULLSCREEN, KEYBOARD, PASTE, REFRESH, SCREEN, SINGLE,
    Window, parse_screen, screen_layout,
)

DEFAULT_PORT = 5900
UI_INTERVAL = 1 / 60
MAX_WHEEL_STEPS = 5
# How many framebuffer update requests to keep outstanding. With one, a frame
# costs a full network round trip, capping the rate at 1/RTT — roughly 8fps on
# a 120ms relayed link. A second queued request means the server always has
# work ready the instant it finishes the previous update.
PIPELINE_DEPTH = 2
# How long to wait for the very first framebuffer update. Only the first is
# bounded: a timeout part-way through a rectangle would leave unread bytes and
# desynchronise the stream permanently, whereas nothing has been decoded yet
# when the first one is outstanding, so abandoning the connection is safe.
FIRST_FRAME_TIMEOUT = 15.0
# Before a colour-depth switch, how long the server must stay silent for the
# updates already in flight to count as delivered. Only the gap before a
# message is timed, never a message itself, so this cannot desynchronise the
# stream; it needs only to cover the time an update takes to arrive.
SWITCH_QUIET = 0.5
# UI ticks between local clipboard checks: about three times a second, which
# is responsive enough to feel automatic without polling X on every frame.
CLIPBOARD_TICKS = 20
# Where a session records what happened, for when something does not work and
# there is no console to print to.
LOG_NAME = "session.log"
# Characters typed into the remote per UI frame, when pushing the clipboard
# across as keystrokes. Four at 60Hz is about 240 a second, fast enough to
# feel immediate without burying the remote's input handling.
TYPED_PER_TICK = 4
# How long after the last forwarded key or click to ask for the whole screen
# again. krfb can miss a change that input causes — Alt+Tab to another window
# is the usual one — and then shows the old screen until the pointer moves.
# Long enough for a window switch to have finished drawing, and for typing to
# count as one burst rather than a full frame per keystroke.
AUTO_REFRESH_DELAY = 0.5
# How often to ask for the whole screen regardless of input. krfb can also
# leave part of the screen half-drawn with no input involved, and then nothing
# prompts it to send the rest. A full frame of ordinary desktop is 0.02-0.17MB,
# so this costs little; a photographic wallpaper at full colour is the
# expensive case (see "Speed" in README.md).
PERIODIC_REFRESH = 5.0
# Named differently across pygame/SDL versions; absent on old ones.
_FOCUS_LOST = getattr(pygame, "WINDOWFOCUSLOST", -1)
_FOCUS_GAINED = getattr(pygame, "WINDOWFOCUSGAINED", -2)
_POINTER_LEFT = getattr(pygame, "WINDOWLEAVE", -3)

# Combinations this client acts on itself instead of forwarding. Ctrl+Alt
# rather than bare function keys, so nothing useful is stolen from the remote:
# F11 in particular stays available to a browser running over there.
_SHORTCUTS = {
    pygame.K_f: FULLSCREEN, pygame.K_k: KEYBOARD, pygame.K_v: PASTE,
    pygame.K_r: REFRESH, pygame.K_s: SCREEN,
}


def _local_shortcut(event) -> str | None:
    if not (event.mod & pygame.KMOD_CTRL and event.mod & pygame.KMOD_ALT):
        return None
    return _SHORTCUTS.get(event.key)


def _parse_port(spec: str, original: str) -> int:
    if not spec.isdigit():
        raise ValueError(f"invalid port in {original!r}")
    port = int(spec)
    if not 1 <= port <= 65535:
        raise ValueError(f"port out of range in {original!r}")
    return port


def split_target(host: str, port: int | None) -> tuple[str, int]:
    """Resolve a target into (host, port).

    Accepts a bare host, ``host:port``, the ``host::display`` shorthand where
    display is an offset from 5900, and a bracketed IPv6 literal. Brackets are
    required for IPv6, since a bare ``fd7a::1`` is indistinguishable from the
    display shorthand.
    """
    target, parsed = host, None
    if target.startswith("["):
        end = target.find("]")
        if end == -1:
            raise ValueError(f"unterminated IPv6 literal: {host!r}")
        target, rest = target[1:end], target[end + 1 :]
        if rest.startswith(":"):
            parsed = _parse_port(rest[1:], host)
        elif rest:
            raise ValueError(f"trailing junk after IPv6 literal: {host!r}")
    elif "::" in target:
        target, _, display = target.partition("::")
        parsed = DEFAULT_PORT + _parse_port(display, host)
    elif ":" in target:
        target, _, spec = target.rpartition(":")
        parsed = _parse_port(spec, host)
    if port is not None:
        return target, port
    return target, parsed if parsed is not None else DEFAULT_PORT


def resolve_password(
    explicit: str | None,
    env: Mapping[str, str] | None = None,
    prompt: Callable[[], str] | None = None,
) -> str | None:
    """Password from the flag, then the environment, then the prompt.

    A blank entry means "no password" rather than an empty one, so servers
    offering auth type None still work.
    """
    if explicit is not None:
        return explicit
    env = os.environ if env is None else env
    from_env = env.get("VNC_PASSWORD")
    if from_env:
        return from_env
    if prompt is None:
        return None
    try:
        return prompt() or None
    except (EOFError, KeyboardInterrupt):
        return None


def describe_error(exc: BaseException, host: str, port: int) -> str:
    """A one-line explanation for the failures a user can actually cause."""
    target = f"{host}:{port}"
    text = str(exc)
    if isinstance(exc, PermissionError):
        return f"Authentication rejected by {target}: check the password."
    if isinstance(exc, ConnectionRefusedError):
        return f"Connection refused by {target}: is a VNC server listening?"
    if isinstance(exc, TimeoutError):
        # A bounded wait raises with an explanation; keep it rather than
        # replacing it with something vaguer.
        detail = str(exc)
        return f"{target}: {detail}" if detail else f"Connection to {target} timed out."
    if isinstance(exc, security.TlsTrustError):
        return f"TLS to {target} not established: {text}"
    if isinstance(exc, security.UnsupportedSecurity):
        return f"Cannot authenticate to {target}: {text}"
    if isinstance(exc, ValueError):
        if "not a VNC server" in text:
            return (
                f"{target} answered, but not with the RFB protocol "
                f"(VNC is usually on 5900)."
            )
        if "requires password" in text:
            return f"{target} requires a password, and none was given."
        if text.isdigit():
            return (
                f"{target} sent framebuffer encoding {text}, which this "
                f"client cannot decode (it handles Raw, ZLib and CopyRect)."
            )
    return f"Could not connect to {target}: {exc}"


class PendingText:
    """Keysyms waiting to be typed into the remote.

    Drained a few per frame rather than written all at once: a remote handed a
    thousand key events in one packet tends to drop some of them.
    """

    def __init__(self) -> None:
        self._queue: list[int] = []

    def __bool__(self) -> bool:
        return bool(self._queue)

    def request(self, keysyms) -> None:
        self._queue.extend(keysyms)

    def take(self, count: int) -> list[int]:
        taken, self._queue = self._queue[:count], self._queue[count:]
        return taken


class PendingFormat:
    """A colour-depth change waiting for the socket owner to apply it.

    The click arrives in the UI task but only the video task may touch the
    socket, and a switch has to be sequenced against updates already in
    flight, so the request is parked here rather than acted on directly.
    """

    def __init__(self) -> None:
        self._wanted: int | None = None

    def request(self, bits: int) -> None:
        self._wanted = bits

    def take(self) -> int | None:
        """The requested depth, once. None if nothing is waiting."""
        wanted, self._wanted = self._wanted, None
        return wanted


class AutoRefresh:
    """Decides when a full refresh is owed: once input has settled, and, given
    an `interval`, whenever that long has passed since the last one.

    Only keys and clicks that reached the remote count. Pointer motion is
    left out, since it already makes krfb notice changes and would otherwise
    cost a whole screen per wiggle.
    """

    def __init__(
        self,
        delay: float = AUTO_REFRESH_DELAY,
        interval: float | None = None,
        clock=time.monotonic,
    ) -> None:
        self._delay = delay
        self._interval = interval
        self._clock = clock
        self._last: float | None = None
        self._refreshed = clock()

    def note_input(self) -> None:
        self._last = self._clock()

    def due(self) -> bool:
        """True once per burst of input, when it has been quiet for long enough,
        or once the interval has passed since the last refresh of either kind."""
        now = self._clock()
        settled = self._last is not None and now - self._last >= self._delay
        stale = self._interval is not None and now - self._refreshed >= self._interval
        if not (settled or stale):
            return False
        self._last = None
        self._refreshed = now
        return True


@dataclass
class InputBatch:
    """What a frame's worth of local events amounts to."""

    payload: bytes = b""
    quit: bool = False
    redraw: bool = False
    # Keys or clicks were forwarded, so the remote may be about to change.
    input: bool = False


class InputTranslator:
    """Turns local input events into RFB messages.

    Pointer motion is coalesced to one message per frame, since every
    intermediate position costs uplink for no visible gain. Button transitions
    are emitted individually though: if they were coalesced the same way, a
    click that goes down and up inside one frame would collapse into a single
    mask and the remote would never see the button pressed at all.

    The last pointer position is tracked here rather than read back from
    pygame, because wheel events carry no position of their own.
    """

    def __init__(self, window) -> None:
        self._window = window
        self._keys = KeyTracker()
        self._buttons = 0
        self._pos = (0, 0)
        # Buttons whose press the toolbar took. Clicking a toolbar button can
        # hide the bar, so the matching release may land outside it; the remote
        # never saw the press and must not see the release.
        self._swallowed: set[int] = set()

    def translate(self, events) -> InputBatch:
        out = bytearray()
        quit_requested = False
        redraw = False
        forwarded = False
        motion = None
        toolbar = self._window.toolbar

        for event in events:
            kind = event.type

            if kind == pygame.QUIT:
                quit_requested = True
                break

            if kind == pygame.VIDEORESIZE:
                self._window.resize(event.w, event.h)
                redraw = True
            elif kind == pygame.KEYDOWN:
                shortcut = _local_shortcut(event)
                if shortcut is not None:
                    self._act(shortcut)
                    redraw = True
                    continue
                keysym = self._keys.press(event.key, event.unicode)
                if keysym is not None:
                    out += key_event(keysym, True)
                    forwarded = True
            elif kind == pygame.KEYUP:
                keysym = self._keys.release(event.key)
                if keysym is not None:
                    out += key_event(keysym, False)
                    forwarded = True
            elif kind == pygame.MOUSEMOTION:
                self._pos = event.pos
                was_visible, was_hovered = toolbar.visible, toolbar.hovered
                self._window.pointer_moved(event.pos)
                # A changed hover changes which tooltip is showing.
                if toolbar.visible != was_visible or toolbar.hovered is not was_hovered:
                    redraw = True
                # Fullscreen puts the bar on top of live remote pixels, so
                # motion across it must not drag the remote cursor along.
                motion = None if toolbar.consumes(event.pos) else event.pos
            elif kind in (pygame.MOUSEBUTTONDOWN, pygame.MOUSEBUTTONUP):
                self._pos = event.pos
                if toolbar.consumes(event.pos):
                    motion = None
                    if kind == pygame.MOUSEBUTTONDOWN:
                        self._swallowed.add(event.button)
                        action = toolbar.action_at(event.pos)
                        if action == DISCONNECT:
                            quit_requested = True
                            break
                        if action is not None:
                            self._act(action)
                            redraw = True
                    else:
                        self._swallowed.discard(event.button)
                    continue
                if kind == pygame.MOUSEBUTTONUP and event.button in self._swallowed:
                    self._swallowed.discard(event.button)
                    continue
                bit = button_bit(event.button)
                if bit is not None:
                    if kind == pygame.MOUSEBUTTONDOWN:
                        self._buttons |= 1 << bit
                    else:
                        self._buttons &= ~(1 << bit)
                    out += self._pointer(event.pos)
                    motion = None
                    forwarded = True
            elif kind == pygame.MOUSEWHEEL:
                if toolbar.consumes(self._pos):
                    continue
                bit = button_bit(4 if event.y > 0 else 5)
                for _ in range(min(abs(event.y), MAX_WHEEL_STEPS)):
                    out += self._pointer(self._pos, self._buttons | (1 << bit))
                    out += self._pointer(self._pos)
            elif kind == _POINTER_LEFT:
                if toolbar.hovered is not None:
                    redraw = True
                toolbar.pointer_left()
            elif kind == _FOCUS_LOST:
                # A modifier still held as focus leaves would stick down on the
                # remote and silently modify every later keystroke. The grab
                # must go too, or it steals keys from whatever took focus.
                self._window.set_focused(False)
                for keysym in self._keys.release_all():
                    out += key_event(keysym, False)
                if self._buttons:
                    self._buttons = 0
                    out += self._pointer(self._pos)
            elif kind == _FOCUS_GAINED:
                # SDL only establishes a keyboard grab while the window holds
                # focus, so it has to be re-applied rather than set once.
                self._window.set_focused(True)
                redraw = True

        if motion is not None:
            out += self._pointer(motion)
        return InputBatch(bytes(out), quit_requested, redraw, forwarded)

    def _act(self, action: str) -> None:
        if action == FULLSCREEN:
            self._window.toggle_fullscreen()
        elif action == KEYBOARD:
            self._window.toggle_keyboard()
        elif action == COLOURS:
            self._window.cycle_colours()
        elif action == PASTE:
            self._window.type_clipboard()
        elif action == REFRESH:
            self._window.refresh_screen()
        elif action == SCREEN:
            self._window.cycle_screen()

    def _pointer(self, pos, buttons: int | None = None) -> bytes:
        remote = self._window.to_remote(pos)
        if remote is None:
            return b""
        mask = self._buttons if buttons is None else buttons
        return pointer_event(mask, *remote)


async def pump_video(
    client,
    dirty: asyncio.Event,
    stop: asyncio.Event,
    depth: int = PIPELINE_DEPTH,
    pending: "PendingFormat | None" = None,
    first_frame_timeout: float = FIRST_FRAME_TIMEOUT,
    clipboard=None,
    switch_quiet: float = SWITCH_QUIET,
    refresh: asyncio.Event | None = None,
) -> None:
    """Own the socket: keep update requests in flight and apply what arrives.

    The opening request stands alone deliberately: until the first frame has
    arrived every request is non-incremental, so pipelining at that point
    would fetch whole extra screenfuls for nothing. Once pixels exist, the
    queue is topped back up to `depth` after each update, which is what keeps
    the link busy instead of idling for a round trip per frame.

    Only video updates replenish the queue, so clipboard and bell messages
    cannot cause requests to pile up.

    Setting `refresh` asks for the whole screen again, for a server that
    missed a change and so will not send it until something else changes.
    """
    outstanding = 0

    def request() -> None:
        nonlocal outstanding
        client.video.refresh()
        outstanding += 1

    def wanted_in_flight() -> int:
        # With no frame yet — at the start, and again right after a format
        # change — every request is non-incremental, so more than one would
        # fetch whole extra screenfuls.
        return depth if client.video.data is not None else 1

    request()
    await client.drain()
    seen_a_frame = False
    while not stop.is_set():
        if not seen_a_frame:
            try:
                message = await asyncio.wait_for(
                    client.read(), first_frame_timeout
                )
            except (asyncio.TimeoutError, TimeoutError):
                raise TimeoutError(
                    f"no framebuffer update within "
                    f"{first_frame_timeout:.0f}s — the server may not support "
                    f"the requested colour depth"
                ) from None
        elif refresh is None:
            message = await client.read()
        else:
            message = await client.read_unless(refresh)

        if message is None:
            refresh.clear()
            client.video.refresh(full=True)
            # Counted, but never past the pipeline depth. A server that merges
            # requests answers this one together with those already queued, so
            # one count too many would leave the pump waiting on an answer that
            # has already come, with nothing requested, and the screen frozen.
            outstanding = min(outstanding + 1, depth)
            await client.drain()
            continue

        if message is ServerMessage.CUT_TEXT and clipboard is not None:
            clipboard.receive(client.clipboard)

        if message is ServerMessage.FRAMEBUFFER_UPDATE:
            seen_a_frame = True
            outstanding -= 1
            dirty.set()

            switch_to = pending.take() if pending is not None else None
            if switch_to is not None:
                # Updates already requested were encoded in the old format and
                # carry no marker saying so, so let them all arrive before
                # renegotiating; decoding them afterwards would paint garbage.
                # The count is only an upper bound: libvncserver, and so krfb,
                # merges requests that arrive before an update goes out, so
                # two can be answered by one. Waiting for the second hung the
                # switch forever, so stop at silence instead.
                while outstanding > 0:
                    message = await client.poll(switch_quiet)
                    if message is None:
                        break
                    if message is ServerMessage.CUT_TEXT and clipboard is not None:
                        clipboard.receive(client.clipboard)
                    if message is ServerMessage.FRAMEBUFFER_UPDATE:
                        outstanding -= 1
                # Anything still counted was merged away, or is parked at the
                # server and will now be answered in the new format. Keeping
                # it counted would block the full-frame request below too.
                outstanding = 0
                client.video.set_format(switch_to)
                dirty.set()

            while outstanding < wanted_in_flight():
                request()
            await client.drain()


async def pump_ui(
    client,
    window: Window,
    dirty: asyncio.Event,
    stop: asyncio.Event,
    clipboard=None,
    clipboard_ticks: int = CLIPBOARD_TICKS,
    typing: "PendingText | None" = None,
    auto_refresh: AutoRefresh | None = None,
) -> None:
    """Own the window: forward input, redraw when there is something new.

    Also polls the local clipboard, since neither SDL nor pygame reports a
    change to it, and asks for a full refresh once input settles, since krfb
    does not always notice what that input changed.
    """
    translator = InputTranslator(window)
    tick = 0
    while not stop.is_set():
        tick += 1
        if clipboard is not None and tick % clipboard_ticks == 0:
            clipboard.poll()

        if typing:
            for keysym in typing.take(TYPED_PER_TICK):
                client.writer.write(key_event(keysym, True))
                client.writer.write(key_event(keysym, False))
        batch = translator.translate(pygame.event.get())
        if batch.payload:
            client.writer.write(batch.payload)
        if batch.quit:
            stop.set()
            break
        if batch.redraw:
            dirty.set()
        if auto_refresh is not None:
            if batch.input:
                auto_refresh.note_input()
            if auto_refresh.due():
                window.refresh_screen()
        if dirty.is_set():
            dirty.clear()
            window.draw(client.video.as_rgba())
        await client.drain()
        await asyncio.sleep(UI_INTERVAL)


@contextlib.asynccontextmanager
async def open_session(
    host: str,
    port: int,
    password: str | None,
    tls: security.TlsPolicy,
    colours: int = 32,
):
    """A connected client, with the socket closed on the way out either way."""
    client = await security.open_client(host, port, password, tls, colours=colours)
    try:
        yield client
    finally:
        await security.close_stream(client.writer)


async def run(
    host: str,
    port: int,
    password: str | None,
    tls: security.TlsPolicy,
    on_connected=None,
    colours: int = 32,
    on_colours=None,
    local_clipboard=None,
    log=None,
    screen: str = SINGLE,
    on_screen=None,
) -> None:
    async with open_session(host, port, password, tls, colours=colours) as client:
        if on_connected is not None:
            on_connected()
        video = client.video
        title = f"{video.name} — {host}:{port}" if video.name else f"{host}:{port}"
        if log is None:
            log = diagnostics.SessionLog(DEFAULT_ROOT / LOG_NAME)
        log.write(
            f"connected to {host}:{port} — {video.width}x{video.height} "
            f"{video.mode}, desktop {video.name!r}"
        )
        layout = screen_layout(screen, video.width, video.height)
        if layout is not None:
            log.write(
                f"pointer placed for the {screen} screen, across a remote "
                f"desktop of {layout}"
            )
        pending = PendingFormat()

        def change_colours(bits: int) -> None:
            # Parked for the video task, which owns the socket and must drain
            # updates already in flight before renegotiating.
            pending.request(bits)
            log.write(f"colour depth changed to {bits} bits per pixel")
            if on_colours is not None:
                on_colours(bits)

        def change_screen(choice: str) -> None:
            layout = screen_layout(choice, video.width, video.height)
            log.write(
                f"pointer now placed for the {choice} screen"
                + (f", across a remote desktop of {layout}" if layout else "")
            )
            if on_screen is not None:
                on_screen(choice)

        # The clipboard object is built before the window so the paste hook can
        # close over it; it does not touch pygame until first used.
        if local_clipboard is None:
            local_clipboard = clipboard_module.LocalClipboard()
        typing = PendingText()

        def type_clipboard() -> None:
            text = local_clipboard.read() or ""
            keysyms = keysyms_for_text(text)
            typing.request(keysyms)
            log.write(
                f"clipboard: typing {len(keysyms)} characters into the remote "
                f"as keystrokes"
            )

        # Set by the window, taken by the video task, which alone may send
        # requests: it has to count them to pace the pipeline.
        refresh = asyncio.Event()

        window = Window(
            video.width, video.height, title,
            colours=colours, on_colours=change_colours,
            on_paste=type_clipboard, on_refresh=refresh.set,
            screen=screen, on_screen=change_screen,
        )
        print(f"Connected to {host}:{port} — {video.width}x{video.height} ({video.mode})")
        print(f"  {log.describe()}")

        # Built after the window, since reaching the desktop clipboard needs
        # pygame's video system initialised.
        board = clipboard_module.ClipboardSync(
            local_clipboard, client.send_cut_text, log=log
        )

        dirty, stop = asyncio.Event(), asyncio.Event()
        tasks = {
            asyncio.create_task(
                pump_video(
                    client, dirty, stop, pending=pending, clipboard=board,
                    refresh=refresh,
                )
            ),
            asyncio.create_task(
                pump_ui(
                    client, window, dirty, stop, clipboard=board, typing=typing,
                    auto_refresh=AutoRefresh(interval=PERIODIC_REFRESH),
                )
            ),
        }
        done, pending = await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
        stop.set()
        for task in pending:
            task.cancel()
            with contextlib.suppress(asyncio.CancelledError):
                await task
        for task in done:
            task.result()  # re-raise whatever ended the session


def _reset_global_shortcuts() -> None:
    """Give the desktop its keyboard shortcuts back.

    The block a session takes is desktop-wide and not reference-counted, so a
    process that dies holding one leaves the user with no shortcuts. This runs
    on the way in as well as out: on the way in to clear anything a previous
    crash left behind.
    """
    global_shortcuts.GlobalShortcuts().release()


def _tls_policy(
    host: str, port: int, args, store: Store, interactive: bool
) -> security.TlsPolicy:
    """How to judge the server's certificate, if it offers VeNCrypt.

    Explicit flags win. Otherwise a previously trusted fingerprint is pinned,
    and only an interactive run may ask the user about an unknown one — a
    scripted invocation should fail with a message rather than open a window.
    """
    if args.tls_fingerprint or args.tls_ca or args.tls_insecure:
        return security.TlsPolicy(
            fingerprint=args.tls_fingerprint,
            ca_file=args.tls_ca,
            insecure=args.tls_insecure,
        )
    known = store.fingerprint_for(host, port)
    if known:
        return security.TlsPolicy(fingerprint=known)
    if not interactive:
        return security.TlsPolicy()

    def prompt(info: security.CertInfo) -> bool:
        outcome = dialogs.run(
            dialogs.TrustDialog(info, f"{host}:{port}"), "Unrecognised certificate"
        )
        if outcome == dialogs.ALWAYS:
            store.trust(host, port, info.fingerprint)
            return True
        return outcome == dialogs.ONCE

    return security.TlsPolicy(prompt=prompt)


def _screen(host: str, port: int, given: str | None, store: Store) -> str:
    """Which remote screen is streamed, remembering a choice made explicitly.

    `given` is a choice from the dialog or the command line, or None to use
    whatever was remembered for this host. A single screen is the default and
    is remembered as nothing at all.
    """
    if given is not None:
        store.remember_layout(host, port, None if given == SINGLE else given)
        return given
    try:
        return parse_screen(store.layout_for(host, port) or SINGLE)
    except ValueError:
        # A hand edit gone wrong should cost the correction, not the session.
        return SINGLE


def _attempt(
    host: str,
    port: int,
    password: str | None,
    args,
    store: Store,
    interactive: bool,
    colours: int | None = None,
    screen: str | None = None,
) -> str | None:
    """Run one session. None on success, otherwise a message to show."""
    tls = _tls_policy(host, port, args, store, interactive)
    if colours is None:
        colours = getattr(args, "colours", 32)
    if screen is None:
        screen = getattr(args, "remote_screen", None)
    screen = _screen(host, port, screen, store)
    log = diagnostics.SessionLog(store.root / LOG_NAME)
    log.write(f"connecting to {host}:{port} at {colours} bits per pixel")
    try:
        asyncio.run(
            run(
                host, port, password, tls,
                on_connected=lambda: store.remember(host, port, colours),
                colours=colours,
                on_colours=lambda bits: store.remember(host, port, bits),
                log=log,
                screen=screen,
                on_screen=lambda choice: _screen(host, port, choice, store),
            )
        )
    except KeyboardInterrupt:
        return None
    except Exception as exc:  # noqa: BLE001 - turned into a message for the user
        message = describe_error(exc, host, port)
        log.write(f"failed: {message}")
        return message
    log.write("session ended")
    return None


def _dialog_loop(host: str, port: int, password: str, args, store: Store) -> int:
    """Ask for connection details, and keep asking if connecting fails."""
    pygame.init()
    dialog = dialogs.ConnectDialog(
        store,
        host=host,
        port=port,
        password=password,
        clipboard=dialogs.clipboard_text,
        screen=getattr(args, "remote_screen", None),
    )
    while True:
        if dialogs.run(dialog, "Connect to VNC") == dialogs.QUIT:
            return 0
        host, port, password = dialog.credentials()
        problem = _attempt(
            host, port, password, args, store,
            interactive=True, colours=dialog.colours, screen=dialog.screen,
        )
        if problem is None:
            return 0
        dialog.set_error(problem)
        # A depth changed mid-session should be what the dialog shows next.
        dialog.colours = store.depth_for(host, port) or dialog.colours
        dialog.screen = _screen(host, port, None, store)


def build_parser() -> argparse.ArgumentParser:
    """The command line, separated out so it can be exercised directly."""
    parser = argparse.ArgumentParser(
        description="Connect to a VNC server and show the remote desktop.",
        epilog=(
            "With no host, or with no password available, a connection dialog "
            "opens. Passing both a host and a password (flag or $VNC_PASSWORD) "
            "connects directly, for scripting."
        ),
    )
    parser.add_argument(
        "host",
        nargs="?",
        help="server address; host, host:port, or host::display",
    )
    parser.add_argument("-p", "--port", type=int, help=f"port (default {DEFAULT_PORT})")
    parser.add_argument(
        "--password",
        help="visible to other users via ps; prefer $VNC_PASSWORD or the dialog",
    )
    tls_group = parser.add_argument_group(
        "TLS (used when the server offers VeNCrypt)"
    )
    tls_group.add_argument(
        "--tls-fingerprint",
        metavar="SHA256",
        help="trust only this certificate, as a SHA-256 hex digest",
    )
    tls_group.add_argument(
        "--tls-ca", metavar="FILE", help="validate the certificate against this CA"
    )
    tls_group.add_argument(
        "--tls-insecure",
        action="store_true",
        help="encrypt but do not verify the certificate at all",
    )
    parser.add_argument(
        "--colours",
        "--colors",
        type=int,
        choices=(32, 16, 8),
        default=32,
        metavar="BITS",
        help=(
            "bits per pixel: 32 (default), 16 or 8. Lower depths cut bandwidth "
            "sharply at the cost of banding"
        ),
    )
    parser.add_argument(
        "--remote-screen",
        type=_screen_arg,
        metavar="SCREEN",
        help=(
            "which screen a multi-monitor remote streams, for a krfb that moves "
            "the pointer too far: single (default), left or right of two "
            "matching screens, or the whole desktop as WxH+X+Y with the "
            "streamed screen's position. Remembered per host"
        ),
    )
    return parser


def _screen_arg(spec: str) -> str:
    try:
        return parse_screen(spec)
    except ValueError as exc:
        raise argparse.ArgumentTypeError(str(exc)) from None


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)

    host, port = "", DEFAULT_PORT
    if args.host:
        try:
            host, port = split_target(args.host, args.port)
        except ValueError as exc:
            parser.error(str(exc))
    elif args.port:
        port = args.port

    password = resolve_password(args.password)
    store = Store()

    _reset_global_shortcuts()
    try:
        if host and password is not None:
            problem = _attempt(host, port, password, args, store, interactive=False)
            if problem:
                print(problem, file=sys.stderr)
                return 1
            return 0
        return _dialog_loop(host, port, password or "", args, store)
    finally:
        _reset_global_shortcuts()
        pygame.quit()


if __name__ == "__main__":
    sys.exit(main())
