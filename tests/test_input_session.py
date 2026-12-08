"""Turning a batch of local events into RFB messages, and the video pump's pacing."""
import pygame
import pytest
from session import ServerMessage as UpdateType

from input_map import key_event, pointer_event
from viewer import Toolbar
from vnc_client import InputTranslator, pump_video

XK_a, XK_A, XK_Control_L = 0x0061, 0x0041, 0xFFE3
XK_f, XK_F11 = 0x0066, 0xFFC8
LEFT, MIDDLE, RIGHT = 1, 2, 3

# Framebuffer coordinates must sit below the toolbar, which owns the top of
# the window and forwards nothing that lands on it.
BAR = Toolbar.HEIGHT
Y = BAR + 30


class FakeWindow:
    """Maps window to remote 1:1; negative coordinates are the letterbox."""

    def __init__(self, fullscreen=False):
        self.resized = None
        self.toggles = 0
        self.keyboard_toggles = 0
        self.colour_cycles = 0
        self.pastes = 0
        self.refreshes = 0
        self.screen_cycles = 0
        self.focus_changes = []
        self.toolbar = Toolbar(800)
        self.toolbar.set_fullscreen(fullscreen)

    def to_remote(self, pos):
        x, y = pos
        return None if x < 0 or y < 0 else (x, y)

    def resize(self, w, h):
        self.resized = (w, h)

    def toggle_fullscreen(self):
        self.toggles += 1
        self.toolbar.set_fullscreen(not self.toolbar.fullscreen)

    def pointer_moved(self, pos):
        self.toolbar.pointer_moved(pos)

    def toggle_keyboard(self):
        self.keyboard_toggles += 1

    def cycle_colours(self):
        self.colour_cycles += 1

    def type_clipboard(self):
        self.pastes += 1

    def refresh_screen(self):
        self.refreshes += 1

    def cycle_screen(self):
        self.screen_cycles += 1

    def set_focused(self, value):
        self.focus_changes.append(value)


def ev(kind, **attrs):
    return pygame.event.Event(kind, attrs)


def translator(fullscreen=False):
    window = FakeWindow(fullscreen=fullscreen)
    return InputTranslator(window), window


def test_key_press_sends_a_down_event():
    t, _ = translator()
    assert t.translate([ev(pygame.KEYDOWN, key=pygame.K_a, unicode="a", mod=0)]).payload == key_event(XK_a, True)


def test_key_release_sends_up_for_the_keysym_that_went_down():
    t, _ = translator()
    t.translate([ev(pygame.KEYDOWN, key=pygame.K_a, unicode="A", mod=0)])
    batch = t.translate([ev(pygame.KEYUP, key=pygame.K_a, unicode="")])
    assert batch.payload == key_event(XK_A, False)


def test_unmappable_key_sends_nothing():
    t, _ = translator()
    assert t.translate([ev(pygame.KEYDOWN, key=pygame.K_MODE, unicode="", mod=0)]).payload == b""


def test_quit_event_is_reported():
    t, _ = translator()
    assert t.translate([ev(pygame.QUIT)]).quit is True


def test_resize_resizes_the_window_and_asks_for_a_redraw():
    t, window = translator()
    batch = t.translate([ev(pygame.VIDEORESIZE, w=800, h=600)])
    assert window.resized == (800, 600)
    assert batch.redraw is True


def test_motion_is_coalesced_to_the_final_position():
    # Every intermediate position would waste uplink for no visible gain.
    t, _ = translator()
    batch = t.translate([
        ev(pygame.MOUSEMOTION, pos=(1, Y + 1)),
        ev(pygame.MOUSEMOTION, pos=(2, Y + 2)),
        ev(pygame.MOUSEMOTION, pos=(3, Y + 3)),
    ])
    assert batch.payload == pointer_event(0, 3, Y + 3)


def test_a_click_within_one_batch_still_sends_press_and_release():
    # If button events were coalesced like motion, a fast click would collapse
    # into a single mask and the remote would never see the button go down.
    t, _ = translator()
    batch = t.translate([
        ev(pygame.MOUSEBUTTONDOWN, button=LEFT, pos=(10, Y)),
        ev(pygame.MOUSEBUTTONUP, button=LEFT, pos=(10, Y)),
    ])
    assert batch.payload == pointer_event(0b1, 10, Y) + pointer_event(0, 10, Y)


def test_drag_carries_the_held_button_through_the_motion():
    t, _ = translator()
    batch = t.translate([
        ev(pygame.MOUSEBUTTONDOWN, button=LEFT, pos=(5, Y)),
        ev(pygame.MOUSEMOTION, pos=(9, Y + 9)),
    ])
    assert batch.payload == pointer_event(0b1, 5, Y) + pointer_event(0b1, 9, Y + 9)


def test_button_state_survives_across_batches():
    t, _ = translator()
    t.translate([ev(pygame.MOUSEBUTTONDOWN, button=RIGHT, pos=(0, Y))])
    batch = t.translate([ev(pygame.MOUSEMOTION, pos=(4, Y + 4))])
    assert batch.payload == pointer_event(0b100, 4, Y + 4)


def test_wheel_sends_a_press_and_release_at_the_last_known_position():
    t, _ = translator()
    t.translate([ev(pygame.MOUSEMOTION, pos=(7, Y + 8))])
    batch = t.translate([ev(pygame.MOUSEWHEEL, y=1)])
    assert batch.payload == pointer_event(0b1000, 7, Y + 8) + pointer_event(0, 7, Y + 8)


def test_wheel_down_uses_the_other_button():
    t, _ = translator()
    t.translate([ev(pygame.MOUSEMOTION, pos=(0, Y))])
    batch = t.translate([ev(pygame.MOUSEWHEEL, y=-1)])
    assert batch.payload == pointer_event(0b10000, 0, Y) + pointer_event(0, 0, Y)


def test_wheel_repeats_are_capped():
    t, _ = translator()
    t.translate([ev(pygame.MOUSEMOTION, pos=(0, Y))])
    batch = t.translate([ev(pygame.MOUSEWHEEL, y=99)])
    assert len(batch.payload) == 2 * 6 * 5   # 5 press/release pairs, 6 bytes each


def test_pointer_outside_the_image_sends_nothing():
    t, _ = translator()
    assert t.translate([ev(pygame.MOUSEMOTION, pos=(-5, Y))]).payload == b""


def test_losing_focus_releases_every_held_key():
    # A modifier still held when focus leaves would stick down on the remote
    # and silently modify every later keystroke.
    t, _ = translator()
    t.translate([
        ev(pygame.KEYDOWN, key=pygame.K_LCTRL, unicode="", mod=0),
        ev(pygame.KEYDOWN, key=pygame.K_a, unicode="a", mod=0),
    ])
    batch = t.translate([ev(pygame.WINDOWFOCUSLOST)])
    assert key_event(XK_Control_L, False) in batch.payload
    assert key_event(XK_a, False) in batch.payload


def test_losing_focus_also_releases_held_buttons():
    t, _ = translator()
    t.translate([ev(pygame.MOUSEBUTTONDOWN, button=LEFT, pos=(3, Y))])
    batch = t.translate([ev(pygame.WINDOWFOCUSLOST)])
    assert batch.payload.endswith(pointer_event(0, 3, Y))


# --- the toolbar owns the top of the window ---------------------------------

def test_clicking_fullscreen_toggles_and_forwards_nothing():
    t, window = translator()
    target = window.toolbar.fullscreen_button.rect.center
    batch = t.translate([
        ev(pygame.MOUSEBUTTONDOWN, button=LEFT, pos=target),
        ev(pygame.MOUSEBUTTONUP, button=LEFT, pos=target),
    ])
    assert window.toggles == 1
    assert batch.payload == b"", "a toolbar click must not reach the remote"
    assert batch.redraw is True


def test_clicking_disconnect_ends_the_session():
    t, window = translator()
    batch = t.translate([
        ev(pygame.MOUSEBUTTONDOWN, button=LEFT,
           pos=window.toolbar.disconnect_button.rect.center)
    ])
    assert batch.quit is True
    assert batch.payload == b""


def test_clicking_empty_toolbar_space_does_nothing_at_all():
    t, window = translator()
    batch = t.translate([ev(pygame.MOUSEBUTTONDOWN, button=LEFT, pos=(400, 5))])
    assert window.toggles == 0
    assert batch.payload == b""


def test_motion_across_the_toolbar_is_not_forwarded():
    # Otherwise reaching for a button would drag the remote cursor with it.
    t, _ = translator()
    assert t.translate([ev(pygame.MOUSEMOTION, pos=(400, 5))]).payload == b""


def test_moving_onto_a_button_redraws_for_its_tooltip():
    t, window = translator()
    on = window.toolbar.paste_button.rect.center
    assert t.translate([ev(pygame.MOUSEMOTION, pos=on)]).redraw is True
    # Still on the same button: the tooltip is already up.
    assert t.translate([ev(pygame.MOUSEMOTION, pos=(on[0] + 1, on[1]))]).redraw is False
    assert t.translate([ev(pygame.MOUSEMOTION, pos=(400, BAR + 1))]).redraw is True


def test_the_pointer_leaving_the_window_takes_the_tooltip_down():
    t, window = translator()
    t.translate([ev(pygame.MOUSEMOTION, pos=window.toolbar.paste_button.rect.center)])
    assert t.translate([ev(pygame.WINDOWLEAVE)]).redraw is True
    assert window.toolbar.hovered is None


def test_motion_below_the_toolbar_is_forwarded():
    t, _ = translator()
    batch = t.translate([ev(pygame.MOUSEMOTION, pos=(400, BAR + 1))])
    assert batch.payload == pointer_event(0, 400, BAR + 1)


def test_a_hidden_toolbar_forwards_the_whole_window():
    t, _ = translator(fullscreen=True)
    batch = t.translate([ev(pygame.MOUSEMOTION, pos=(400, 5))])
    assert batch.payload == pointer_event(0, 400, 5)


def test_reaching_the_top_edge_in_fullscreen_reveals_the_bar_and_redraws():
    t, window = translator(fullscreen=True)
    batch = t.translate([ev(pygame.MOUSEMOTION, pos=(400, 0))])
    assert window.toolbar.visible is True
    assert batch.redraw is True


def test_revealing_the_bar_swallows_the_motion_that_revealed_it():
    t, _ = translator(fullscreen=True)
    assert t.translate([ev(pygame.MOUSEMOTION, pos=(400, 0))]).payload == b""


def test_a_wheel_over_the_toolbar_is_not_forwarded():
    t, _ = translator()
    t.translate([ev(pygame.MOUSEMOTION, pos=(400, 5))])
    assert t.translate([ev(pygame.MOUSEWHEEL, y=1)]).payload == b""


def test_clicking_the_colour_button_cycles_the_depth():
    t, window = translator()
    batch = t.translate([
        ev(pygame.MOUSEBUTTONDOWN, button=LEFT,
           pos=window.toolbar.colours_button.rect.center)
    ])
    assert window.colour_cycles == 1
    assert batch.payload == b"", "a toolbar click must not reach the remote"
    assert batch.redraw is True


def test_clicking_the_screen_button_cycles_the_screen():
    t, window = translator()
    batch = t.translate([
        ev(pygame.MOUSEBUTTONDOWN, button=LEFT,
           pos=window.toolbar.screen_button.rect.center)
    ])
    assert window.screen_cycles == 1
    assert batch.payload == b"", "a toolbar click must not reach the remote"
    assert batch.redraw is True


def test_ctrl_alt_s_cycles_the_screen_without_sending_an_s():
    t, window = translator()
    batch = t.translate([
        ev(pygame.KEYDOWN, key=pygame.K_s, unicode="\x13",
           mod=pygame.KMOD_CTRL | pygame.KMOD_ALT)
    ])
    assert window.screen_cycles == 1
    assert batch.payload == b""


# --- the local shortcut ------------------------------------------------------

def test_ctrl_alt_f_toggles_fullscreen_without_reaching_the_remote():
    t, window = translator()
    batch = t.translate([
        ev(pygame.KEYDOWN, key=pygame.K_f, unicode="\x06",
           mod=pygame.KMOD_CTRL | pygame.KMOD_ALT)
    ])
    assert window.toggles == 1
    assert batch.payload == b""
    assert batch.redraw is True


def test_releasing_the_shortcut_key_sends_nothing_either():
    t, _ = translator()
    t.translate([
        ev(pygame.KEYDOWN, key=pygame.K_f, unicode="",
           mod=pygame.KMOD_CTRL | pygame.KMOD_ALT)
    ])
    batch = t.translate([ev(pygame.KEYUP, key=pygame.K_f, unicode="")])
    assert batch.payload == b""


def test_plain_f_still_reaches_the_remote():
    t, window = translator()
    batch = t.translate([ev(pygame.KEYDOWN, key=pygame.K_f, unicode="f", mod=0)])
    assert window.toggles == 0
    assert batch.payload == key_event(XK_f, True)


def test_ctrl_f_alone_is_not_the_shortcut():
    t, window = translator()
    batch = t.translate([
        ev(pygame.KEYDOWN, key=pygame.K_f, unicode="\x06", mod=pygame.KMOD_CTRL)
    ])
    assert window.toggles == 0
    assert batch.payload == key_event(XK_f, True)


def test_a_release_whose_press_the_toolbar_took_is_also_swallowed():
    # Clicking Fullscreen hides the bar, so the mouse-up lands over the remote
    # image; forwarding it would release a button the remote never saw pressed.
    t, window = translator()
    target = window.toolbar.fullscreen_button.rect.center
    t.translate([ev(pygame.MOUSEBUTTONDOWN, button=LEFT, pos=target)])
    assert window.toolbar.visible is False, "entering fullscreen hides the bar"
    batch = t.translate([ev(pygame.MOUSEBUTTONUP, button=LEFT, pos=(400, Y))])
    assert batch.payload == b""


def test_ctrl_alt_v_types_the_clipboard_without_sending_a_v():
    t, window = translator()
    batch = t.translate([
        ev(pygame.KEYDOWN, key=pygame.K_v, unicode="\x16",
           mod=pygame.KMOD_CTRL | pygame.KMOD_ALT)
    ])
    assert window.pastes == 1
    assert batch.payload == b""


def test_plain_v_still_reaches_the_remote():
    t, window = translator()
    batch = t.translate([ev(pygame.KEYDOWN, key=pygame.K_v, unicode="v", mod=0)])
    assert window.pastes == 0
    assert batch.payload == key_event(0x0076, True)


def test_clicking_paste_types_the_clipboard():
    t, window = translator()
    batch = t.translate([
        ev(pygame.MOUSEBUTTONDOWN, button=LEFT,
           pos=window.toolbar.paste_button.rect.center)
    ])
    assert window.pastes == 1
    assert batch.payload == b""


def test_ctrl_alt_r_refreshes_the_screen_without_sending_an_r():
    t, window = translator()
    batch = t.translate([
        ev(pygame.KEYDOWN, key=pygame.K_r, unicode="\x12",
           mod=pygame.KMOD_CTRL | pygame.KMOD_ALT)
    ])
    assert window.refreshes == 1
    assert batch.payload == b""


def test_clicking_refresh_refreshes_the_screen():
    t, window = translator()
    batch = t.translate([
        ev(pygame.MOUSEBUTTONDOWN, button=LEFT,
           pos=window.toolbar.refresh_button.rect.center)
    ])
    assert window.refreshes == 1
    assert batch.payload == b""


def test_f11_is_forwarded_to_the_remote():
    # The shortcut is Ctrl+Alt+F precisely so F11 stays usable remotely.
    t, window = translator()
    batch = t.translate([ev(pygame.KEYDOWN, key=pygame.K_F11, unicode="", mod=0)])
    assert window.toggles == 0
    assert batch.payload == key_event(XK_F11, True)


# --- handing the keyboard to the remote -------------------------------------

def test_ctrl_alt_k_toggles_the_keyboard_grab_without_reaching_the_remote():
    t, window = translator()
    batch = t.translate([
        ev(pygame.KEYDOWN, key=pygame.K_k, unicode="\x0b",
           mod=pygame.KMOD_CTRL | pygame.KMOD_ALT)
    ])
    assert window.keyboard_toggles == 1
    assert batch.payload == b""
    assert batch.redraw is True


def test_plain_k_still_reaches_the_remote():
    t, window = translator()
    batch = t.translate([ev(pygame.KEYDOWN, key=pygame.K_k, unicode="k", mod=0)])
    assert window.keyboard_toggles == 0
    assert batch.payload == key_event(0x006B, True)


def test_clicking_the_keys_button_toggles_the_grab():
    t, window = translator()
    batch = t.translate([
        ev(pygame.MOUSEBUTTONDOWN, button=LEFT,
           pos=window.toolbar.keys_button.rect.center)
    ])
    assert window.keyboard_toggles == 1
    assert batch.payload == b""


def test_losing_focus_tells_the_window_as_well_as_releasing_keys():
    # The grab must be dropped on focus loss or it steals keys from whatever
    # the user switched to.
    t, window = translator()
    t.translate([ev(pygame.KEYDOWN, key=pygame.K_LCTRL, unicode="", mod=0)])
    batch = t.translate([ev(pygame.WINDOWFOCUSLOST)])
    assert window.focus_changes == [False]
    assert key_event(XK_Control_L, False) in batch.payload


def test_regaining_focus_tells_the_window():
    # SDL only establishes a grab while focused, so it has to be re-applied.
    t, window = translator()
    t.translate([ev(pygame.WINDOWFOCUSLOST)])
    t.translate([ev(pygame.WINDOWFOCUSGAINED)])
    assert window.focus_changes == [False, True]


def test_alt_tab_is_forwarded_verbatim_when_it_reaches_us():
    # With the keyboard grabbed the window manager no longer swallows this,
    # so it must arrive at the remote as Alt_L plus Tab.
    t, _ = translator()
    batch = t.translate([
        ev(pygame.KEYDOWN, key=pygame.K_LALT, unicode="", mod=0),
        ev(pygame.KEYDOWN, key=pygame.K_TAB, unicode="\t", mod=pygame.KMOD_LALT),
    ])
    assert batch.payload == key_event(0xFFE9, True) + key_event(0xFF09, True)


# --- video pump pacing -------------------------------------------------------

class _Exhausted(Exception):
    pass


class FakeVideo:
    def __init__(self, client):
        self.refreshes = 0
        self.data = None
        self.formats = []
        self._client = client

    def refresh(self):
        self.refreshes += 1

    def set_format(self, bits):
        self.formats.append(bits)
        self.data = None
        self._client.events.append(
            ("format", bits, self.refreshes, self._client.reads)
        )


class FakeClient:
    def __init__(self, updates, on_read=None):
        self._updates = iter(updates)
        self.video = FakeVideo(self)
        self.reads = 0
        self.events = []
        self._on_read = on_read

    async def read(self):
        try:
            kind = next(self._updates)
        except StopIteration:
            raise _Exhausted
        self.reads += 1
        if kind is UpdateType.FRAMEBUFFER_UPDATE:
            # A real decode fills the buffer, which is what tells the pump a
            # frame exists and pipelining may begin.
            self.video.data = object()
        self.events.append(("read", self.reads, self.video.refreshes))
        if self._on_read is not None:
            self._on_read(self.reads)
        return kind

    async def poll(self, timeout):
        # Scripted updates are always ready, so the wait never runs out.
        return await self.read()

    async def drain(self):
        pass


async def test_video_pump_requests_once_then_after_each_video_update():
    import asyncio

    client = FakeClient([UpdateType.FRAMEBUFFER_UPDATE, UpdateType.CUT_TEXT, UpdateType.FRAMEBUFFER_UPDATE])
    dirty, stop = asyncio.Event(), asyncio.Event()
    with pytest.raises(_Exhausted):
        await pump_video(client, dirty, stop, depth=1)
    # One opening request, one after each of the two video updates, and none
    # for the clipboard update in between.
    assert client.video.refreshes == 3
    assert dirty.is_set()


async def test_the_pump_keeps_requests_in_flight_to_hide_the_round_trip():
    """With one request outstanding a frame costs a full round trip, which
    caps the frame rate at 1/RTT — about 8fps on a 120ms relayed link. Keeping
    a second request queued means the server has work ready the moment it
    finishes the previous update."""
    import asyncio

    client = FakeClient([UpdateType.FRAMEBUFFER_UPDATE, UpdateType.CUT_TEXT, UpdateType.FRAMEBUFFER_UPDATE])
    dirty, stop = asyncio.Event(), asyncio.Event()
    with pytest.raises(_Exhausted):
        await pump_video(client, dirty, stop, depth=2)
    # Opening request, then two to reach a depth of two, then one to replenish
    # after the second video update.
    assert client.video.refreshes == 4


async def test_the_opening_request_is_not_pipelined():
    """The first request must stand alone: until a frame has arrived every
    request is non-incremental, so a second one would fetch a whole extra
    screenful for nothing."""
    import asyncio

    client = FakeClient([UpdateType.FRAMEBUFFER_UPDATE])
    dirty, stop = asyncio.Event(), asyncio.Event()
    seen = []
    original = client.video.refresh

    async def watch():
        pass

    def record():
        seen.append(client.video.refreshes)
        original()

    client.video.refresh = record
    with pytest.raises(_Exhausted):
        await pump_video(client, dirty, stop, depth=3)
    assert seen[0] == 0, "only one request before the first update arrives"
    assert client.video.refreshes == 4


async def test_a_pending_depth_change_waits_for_updates_already_in_flight():
    """Rectangles carry no marker saying which pixel format encoded them, so
    an update requested under the old format and decoded under the new one
    paints garbage. The switch must wait until nothing is outstanding."""
    import asyncio

    from vnc_client import PendingFormat

    pending = PendingFormat()
    client = FakeClient([UpdateType.FRAMEBUFFER_UPDATE] * 5,
                        on_read=lambda n: pending.request(8) if n == 2 else None)
    dirty, stop = asyncio.Event(), asyncio.Event()
    with pytest.raises(_Exhausted):
        await pump_video(client, dirty, stop, depth=2, pending=pending)

    assert client.video.formats == [8], "the change must be applied exactly once"
    switch = next(e for e in client.events if e[0] == "format")
    _, _, refreshes_at_switch, reads_at_switch = switch
    # Every request issued has been answered, so nothing was in flight.
    assert refreshes_at_switch == reads_at_switch


class CoalescingClient:
    """Answers the way libvncserver (and so krfb) does.

    Requests are OR-ed into one requested region and the region is emptied
    whenever an update goes out, so requests arriving before an update is
    sent all get that one update; with nothing requested the server says
    nothing at all.
    """

    def __init__(self, on_read=None, frames_after_switch=2):
        import asyncio

        self.video = FakeVideo(self)
        self.video.refresh = self._refresh
        self.reads = 0
        self.events = []
        self._requested = asyncio.Event()
        self._on_read = on_read
        self._left_after_switch = frames_after_switch

    def _refresh(self):
        self.video.refreshes += 1
        self._requested.set()

    async def poll(self, timeout):
        import asyncio

        try:
            await asyncio.wait_for(self._requested.wait(), timeout)
        except (asyncio.TimeoutError, TimeoutError):
            return None
        return await self.read()

    async def read(self):
        import asyncio

        await self._requested.wait()
        # Let every request already written land in the same region first.
        await asyncio.sleep(0)
        self._requested.clear()
        if self.video.formats:
            if self._left_after_switch == 0:
                raise _Exhausted
            self._left_after_switch -= 1
        self.reads += 1
        self.video.data = object()
        self.events.append(("read", self.reads, self.video.refreshes))
        if self._on_read is not None:
            self._on_read(self.reads)
        return UpdateType.FRAMEBUFFER_UPDATE

    async def drain(self):
        pass


async def test_a_depth_change_goes_through_on_a_server_that_merges_requests():
    """krfb merges pipelined requests into one update. Waiting for an answer
    to each of them hung the switch forever: nothing more ever came, the new
    format was never sent and the screen froze on the old frame."""
    import asyncio

    from vnc_client import PendingFormat

    pending = PendingFormat()
    client = CoalescingClient(
        on_read=lambda n: pending.request(16) if n == 2 else None
    )
    dirty, stop = asyncio.Event(), asyncio.Event()
    with pytest.raises(_Exhausted):
        await asyncio.wait_for(
            pump_video(client, dirty, stop, depth=2, pending=pending,
                       switch_quiet=0.05),
            2,
        )
    assert client.video.formats == [16]
    # The new format is followed by a request, or nothing would ever arrive.
    switch = next(e for e in client.events if e[0] == "format")
    assert client.video.refreshes > switch[2]


async def test_a_switch_asks_for_one_full_frame_not_a_pipeline_of_them():
    """After a switch the buffer is empty, so every request would be
    non-incremental; issuing the usual two would fetch two whole screens."""
    import asyncio

    from vnc_client import PendingFormat

    pending = PendingFormat()
    pending.request(16)
    client = FakeClient([UpdateType.FRAMEBUFFER_UPDATE] * 3)
    dirty, stop = asyncio.Event(), asyncio.Event()
    with pytest.raises(_Exhausted):
        await pump_video(client, dirty, stop, depth=3, pending=pending)

    switch = next(e for e in client.events if e[0] == "format")
    at_switch = switch[2]
    after = next(e[2] for e in client.events
                 if e[0] == "read" and e[1] > switch[3])
    assert after - at_switch == 1, "exactly one request after the switch"


async def test_a_depth_change_is_consumed_once():
    import asyncio

    from vnc_client import PendingFormat

    pending = PendingFormat()
    pending.request(8)
    client = FakeClient([UpdateType.FRAMEBUFFER_UPDATE] * 4)
    dirty, stop = asyncio.Event(), asyncio.Event()
    with pytest.raises(_Exhausted):
        await pump_video(client, dirty, stop, depth=2, pending=pending)
    assert client.video.formats == [8]
    assert pending.take() is None


async def test_no_pending_change_means_no_format_calls():
    import asyncio

    from vnc_client import PendingFormat

    client = FakeClient([UpdateType.FRAMEBUFFER_UPDATE] * 3)
    dirty, stop = asyncio.Event(), asyncio.Event()
    with pytest.raises(_Exhausted):
        await pump_video(client, dirty, stop, depth=2, pending=PendingFormat())
    assert client.video.formats == []


async def test_a_server_that_never_sends_a_frame_is_reported_not_waited_on():
    """A silent server left the client hanging with nothing on screen and no
    message. Only the wait for the *first* update is bounded: timing out
    mid-rectangle would leave unread bytes and desync the stream for good."""
    import asyncio

    class SilentClient:
        def __init__(self):
            self.video = FakeVideo(self)
            self.reads = 0
            self.events = []

        async def read(self):
            await asyncio.sleep(3600)

        async def drain(self):
            pass

    client = SilentClient()
    dirty, stop = asyncio.Event(), asyncio.Event()
    with pytest.raises(TimeoutError, match="colour depth"):
        await pump_video(client, dirty, stop, first_frame_timeout=0.3)


async def test_once_frames_flow_reads_are_not_timed_out():
    """A slow but working link must not be torn down: after the first frame
    the reads are unbounded again."""
    import asyncio

    class SlowClient:
        def __init__(self, delays):
            self.video = FakeVideo(self)
            self.reads = 0
            self.events = []
            self._delays = iter(delays)

        async def read(self):
            try:
                delay = next(self._delays)
            except StopIteration:
                raise _Exhausted
            await asyncio.sleep(delay)
            self.reads += 1
            self.video.data = object()
            return UpdateType.FRAMEBUFFER_UPDATE

        async def drain(self):
            pass

    client = SlowClient([0.05, 0.5])
    dirty, stop = asyncio.Event(), asyncio.Event()
    with pytest.raises(_Exhausted):
        await pump_video(client, dirty, stop, first_frame_timeout=0.3)
    assert client.reads == 2, "the slow second read must not have been aborted"


# --- clipboard synchronisation ----------------------------------------------

class FakeClipboard:
    def __init__(self):
        self.received = []
        self.polls = 0

    def receive(self, text):
        self.received.append(text)
        return True

    def poll(self):
        self.polls += 1
        return False


async def test_clipboard_text_from_the_server_is_handed_to_the_sync():
    import asyncio

    class TalkativeClient(FakeClient):
        clipboard = "from the remote"

    client = TalkativeClient([UpdateType.FRAMEBUFFER_UPDATE, UpdateType.CUT_TEXT])
    board = FakeClipboard()
    dirty, stop = asyncio.Event(), asyncio.Event()
    with pytest.raises(_Exhausted):
        await pump_video(client, dirty, stop, depth=1, clipboard=board)
    assert board.received == ["from the remote"]


async def test_a_clipboard_message_does_not_count_as_a_frame():
    """Only framebuffer updates replenish the request queue; a clipboard
    message must not make the pump think a frame arrived."""
    import asyncio

    class TalkativeClient(FakeClient):
        clipboard = "x"

    client = TalkativeClient([UpdateType.FRAMEBUFFER_UPDATE, UpdateType.CUT_TEXT])
    board = FakeClipboard()
    dirty, stop = asyncio.Event(), asyncio.Event()
    with pytest.raises(_Exhausted):
        await pump_video(client, dirty, stop, depth=1, clipboard=board)
    assert client.video.refreshes == 2, "one opening request, one after the frame"


async def test_the_local_clipboard_is_polled_while_the_session_runs():
    import asyncio

    from vnc_client import pump_ui

    class Minimal:
        def __init__(self):
            self.writer = type("W", (), {"write": lambda self, data: None})()

        async def drain(self):
            pass

    board = FakeClipboard()
    window = FakeWindow()
    dirty, stop = asyncio.Event(), asyncio.Event()
    # pump_ui drains the pygame event queue, which needs the video system up.
    pygame.display.init()
    pygame.display.set_mode((32, 32))
    task = asyncio.create_task(
        pump_ui(Minimal(), window, dirty, stop, clipboard=board, clipboard_ticks=1)
    )
    try:
        for _ in range(400):
            if board.polls >= 3:
                break
            await asyncio.sleep(0.01)
    finally:
        stop.set()
        await asyncio.wait_for(task, timeout=5)
        pygame.quit()
    assert board.polls >= 3, f"only polled {board.polls} times"


# --- typing the clipboard into the remote -----------------------------------

def test_queued_keysyms_come_back_in_order():
    from vnc_client import PendingText

    queue = PendingText()
    queue.request([1, 2, 3])
    assert queue.take(2) == [1, 2]
    assert queue.take(2) == [3]
    assert queue.take(2) == []


def test_an_empty_queue_is_falsey():
    from vnc_client import PendingText

    queue = PendingText()
    assert not queue
    queue.request([1])
    assert queue


def test_requests_accumulate_rather_than_replacing():
    from vnc_client import PendingText

    queue = PendingText()
    queue.request([1])
    queue.request([2])
    assert queue.take(9) == [1, 2]


async def test_the_pump_types_queued_text_as_key_press_and_release_pairs():
    """A remote that cannot accept RFB cut text can still be typed into, since
    key forwarding works. Sent a few per frame rather than all at once."""
    import asyncio

    from vnc_client import PendingText, pump_ui

    class Recording:
        def __init__(self):
            self.sent = bytearray()
            parent = self

            class W:
                def write(self, data):
                    parent.sent.extend(data)

            self.writer = W()

        async def drain(self):
            pass

    queue = PendingText()
    queue.request([0x0061, 0x0062])
    client = Recording()
    dirty, stop = asyncio.Event(), asyncio.Event()
    pygame.display.init()
    pygame.display.set_mode((32, 32))
    task = asyncio.create_task(
        pump_ui(client, FakeWindow(), dirty, stop, typing=queue)
    )
    try:
        for _ in range(400):
            if not queue:
                break
            await asyncio.sleep(0.01)
        await asyncio.sleep(0.05)
    finally:
        stop.set()
        await asyncio.wait_for(task, timeout=5)
        pygame.quit()

    expected = (
        key_event(0x0061, True) + key_event(0x0061, False)
        + key_event(0x0062, True) + key_event(0x0062, False)
    )
    assert bytes(client.sent) == expected


class IdleServer:
    """libvncserver's behaviour on a desktop where nothing is changing.

    Requests merge into one pending region, and an update goes out only when
    something is both requested and changed. A non-incremental request counts
    as a change to the whole screen, which is what makes a refresh work
    against a server that missed the real change.
    """

    def __init__(self):
        import asyncio

        self.video = FakeVideo(self)
        self.video.refresh = self._refresh
        self.reads = 0
        self.full_requests = 0
        self.events = []
        self._requested = False
        self._changed = True  # the opening full frame
        self._ready = asyncio.Event()

    def _refresh(self, full=False):
        self.video.refreshes += 1
        self._requested = True
        if full or self.video.data is None:
            self.full_requests += 1
            self._changed = True
        self._update_ready()

    def change(self):
        self._changed = True
        self._update_ready()

    def _update_ready(self):
        if self._requested and self._changed:
            self._ready.set()

    async def _deliver(self):
        self._ready.clear()
        self._requested = self._changed = False
        self.reads += 1
        self.video.data = object()
        return UpdateType.FRAMEBUFFER_UPDATE

    async def read(self):
        await self._ready.wait()
        return await self._deliver()

    async def read_unless(self, wake):
        import asyncio

        ready = asyncio.ensure_future(self._ready.wait())
        woken = asyncio.ensure_future(wake.wait())
        await asyncio.wait({ready, woken}, return_when=asyncio.FIRST_COMPLETED)
        ready.cancel()
        woken.cancel()
        if self._ready.is_set():
            return await self._deliver()
        return None

    async def drain(self):
        pass


async def _settle():
    import asyncio

    for _ in range(20):
        await asyncio.sleep(0)


async def test_a_refresh_gets_a_full_frame_from_a_server_that_went_quiet():
    """krfb can miss a change entirely, and then says nothing until something
    else changes. A refresh must reach it even though the pump is blocked
    waiting on that silence, and must ask for every pixel, not just changes."""
    import asyncio

    server = IdleServer()
    dirty, stop, refresh = asyncio.Event(), asyncio.Event(), asyncio.Event()
    pump = asyncio.create_task(
        pump_video(server, dirty, stop, depth=2, refresh=refresh)
    )
    try:
        await _settle()
        assert server.reads == 1, "the opening frame, then silence"
        dirty.clear()

        refresh.set()
        await _settle()
        assert server.full_requests == 2, "the refresh asked for the whole screen"
        assert server.reads == 2
        assert dirty.is_set(), "the refreshed frame is drawn"
        assert not refresh.is_set(), "one refresh, not one per wakeup"
    finally:
        pump.cancel()


async def test_changes_still_arrive_after_a_refresh_on_a_merging_server():
    """Counting the refresh as one more request in flight would, on a server
    that merges requests, leave the pump believing a request was outstanding
    when none was — and the screen would freeze for good."""
    import asyncio

    server = IdleServer()
    dirty, stop, refresh = asyncio.Event(), asyncio.Event(), asyncio.Event()
    pump = asyncio.create_task(
        pump_video(server, dirty, stop, depth=2, refresh=refresh)
    )
    try:
        await _settle()
        refresh.set()
        await _settle()
        for expected in (3, 4, 5):
            server.change()
            await _settle()
            assert server.reads == expected, "a change went unrequested"
    finally:
        pump.cancel()


# --- refreshing automatically once input settles -----------------------------

def test_a_forwarded_key_counts_as_input():
    t, _ = translator()
    assert t.translate([ev(pygame.KEYDOWN, key=pygame.K_a, unicode="a", mod=0)]).input


def test_a_click_on_the_remote_counts_as_input():
    t, _ = translator()
    assert t.translate([ev(pygame.MOUSEBUTTONDOWN, button=LEFT, pos=(400, Y))]).input


def test_pointer_motion_alone_is_not_input():
    """Motion already makes krfb notice changes, and a refresh after every
    wiggle would cost a whole screen each time."""
    t, _ = translator()
    assert not t.translate([ev(pygame.MOUSEMOTION, pos=(400, Y))]).input


def test_a_local_shortcut_is_not_input():
    t, _ = translator()
    batch = t.translate([
        ev(pygame.KEYDOWN, key=pygame.K_f, unicode="\x06",
           mod=pygame.KMOD_CTRL | pygame.KMOD_ALT)
    ])
    assert not batch.input


def test_a_toolbar_click_is_not_input():
    t, window = translator()
    batch = t.translate([
        ev(pygame.MOUSEBUTTONDOWN, button=LEFT,
           pos=window.toolbar.paste_button.rect.center)
    ])
    assert not batch.input


class Clock:
    def __init__(self):
        self.now = 0.0

    def __call__(self):
        return self.now


def test_the_refresh_comes_once_input_has_settled():
    from vnc_client import AutoRefresh

    clock = Clock()
    auto = AutoRefresh(0.5, clock=clock)
    auto.note_input()
    clock.now = 0.4
    assert not auto.due()
    clock.now = 0.5
    assert auto.due()


def test_one_burst_of_input_earns_one_refresh():
    from vnc_client import AutoRefresh

    clock = Clock()
    auto = AutoRefresh(0.5, clock=clock)
    auto.note_input()
    clock.now = 1.0
    assert auto.due()
    clock.now = 5.0
    assert not auto.due()


def test_more_input_puts_the_refresh_off():
    """Typing is a stream of input; refreshing mid-stream would fetch a whole
    screen per keystroke."""
    from vnc_client import AutoRefresh

    clock = Clock()
    auto = AutoRefresh(0.5, clock=clock)
    auto.note_input()
    clock.now = 0.4
    auto.note_input()
    clock.now = 0.8
    assert not auto.due()
    clock.now = 0.9
    assert auto.due()


def test_no_input_means_no_refresh():
    from vnc_client import AutoRefresh

    clock = Clock()
    auto = AutoRefresh(0.5, clock=clock)
    clock.now = 100.0
    assert not auto.due()


def test_a_periodic_refresh_comes_with_no_input_at_all():
    """krfb can leave part of the screen half-drawn with nothing to prompt it
    to send the rest, so the whole screen is fetched again now and then."""
    from vnc_client import AutoRefresh

    clock = Clock()
    auto = AutoRefresh(0.5, interval=5.0, clock=clock)
    clock.now = 4.9
    assert not auto.due()
    clock.now = 5.0
    assert auto.due()


def test_the_periodic_refresh_comes_once_per_interval():
    from vnc_client import AutoRefresh

    clock = Clock()
    auto = AutoRefresh(0.5, interval=5.0, clock=clock)
    clock.now = 5.0
    assert auto.due()
    clock.now = 9.9
    assert not auto.due()
    clock.now = 10.0
    assert auto.due()


def test_a_refresh_after_input_puts_the_periodic_one_off():
    """Two whole screens a moment apart would be one wasted."""
    from vnc_client import AutoRefresh

    clock = Clock()
    auto = AutoRefresh(0.5, interval=5.0, clock=clock)
    clock.now = 4.0
    auto.note_input()
    clock.now = 4.5
    assert auto.due()
    clock.now = 5.0
    assert not auto.due()
    clock.now = 9.5
    assert auto.due()


def test_the_session_refreshes_periodically_by_default():
    from vnc_client import PERIODIC_REFRESH, AutoRefresh

    clock = Clock()
    auto = AutoRefresh(clock=clock, interval=PERIODIC_REFRESH)
    clock.now = PERIODIC_REFRESH
    assert auto.due()


async def test_the_ui_pump_refreshes_the_screen_after_input_settles():
    """krfb can miss the change a keystroke causes — Alt+Tab switching
    windows — and then shows the old screen until the pointer moves."""
    import asyncio

    from vnc_client import AutoRefresh, pump_ui

    class Minimal:
        def __init__(self):
            self.writer = type("W", (), {"write": lambda self, data: None})()

        async def drain(self):
            pass

    window = FakeWindow()
    dirty, stop = asyncio.Event(), asyncio.Event()
    pygame.display.init()
    pygame.display.set_mode((32, 32))
    task = asyncio.create_task(
        pump_ui(Minimal(), window, dirty, stop, auto_refresh=AutoRefresh(0.05))
    )
    try:
        await asyncio.sleep(0.15)
        assert window.refreshes == 0, "no input, no refresh"
        pygame.event.post(ev(pygame.KEYDOWN, key=pygame.K_a, unicode="a", mod=0))
        for _ in range(100):
            if window.refreshes:
                break
            await asyncio.sleep(0.01)
    finally:
        stop.set()
        await asyncio.wait_for(task, timeout=5)
        pygame.quit()
    assert window.refreshes == 1
