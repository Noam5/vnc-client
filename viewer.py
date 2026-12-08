"""The local window showing the remote framebuffer, and its toolbar.

The framebuffer is drawn as large as it fits while keeping its aspect ratio,
with the leftover space as letterbox bars. Pointer positions travel the other
way, from a window pixel back to a framebuffer pixel, so both mappings live
together here.

The toolbar behaves differently in each mode. Windowed, it is always present
and takes space above the image, so it hides no remote pixels and clicks in it
fall outside the image anyway. Fullscreen, where every pixel counts, it hides
until the pointer touches the top edge and then overlays the image — which is
why it has to be asked whether it consumes a pointer event before that event
is forwarded to the remote machine.
"""

from __future__ import annotations

import re
from dataclasses import dataclass

import numpy as np
import pygame

from framebuffer import DEPTH_SHORT, DEPTHS, next_depth
from icons import DISCONNECT_RED, colours_icon, screen_icon
from shortcuts import GlobalShortcuts
from widgets import BORDER, TEXT, Button, draw_button, draw_tooltip

Rect = tuple[int, int, int, int]

FULLSCREEN, DISCONNECT, KEYBOARD, COLOURS, PASTE, REFRESH, SCREEN = (
    "fullscreen", "disconnect", "keyboard", "colours", "paste", "refresh", "screen",
)

BAR_BG = (30, 33, 40)
LETTERBOX = (0, 0, 0)

# Smallest window worth opening, and how much of the screen to leave for
# panels and window decoration.
MIN_SIZE = (320, 240)
SCREEN_MARGIN = (80, 120)


def fit_rect(remote_w: int, remote_h: int, win_w: int, win_h: int) -> Rect:
    """The largest centred rect of the remote's aspect ratio fitting the window."""
    scale = min(win_w / remote_w, win_h / remote_h)
    w = int(remote_w * scale)
    h = int(remote_h * scale)
    return (win_w - w) // 2, (win_h - h) // 2, w, h


def initial_size(
    remote_w: int, remote_h: int, desktop_w: int, desktop_h: int, chrome: int = 0
) -> tuple[int, int]:
    """Window size that shows the remote 1:1 where the screen allows it.

    `chrome` is height taken by the toolbar, added on top of the image so that
    making room for the bar never forces the image to be resampled.
    """
    max_w = max(MIN_SIZE[0], desktop_w - SCREEN_MARGIN[0])
    max_h = max(MIN_SIZE[1], desktop_h - SCREEN_MARGIN[1])
    return min(remote_w, max_w), min(remote_h + chrome, max_h)


def viewport_rect(
    remote_w: int, remote_h: int, win_w: int, win_h: int, top_inset: int
) -> Rect:
    """fit_rect, but into the window below `top_inset` pixels of chrome."""
    available = win_h - top_inset
    if win_w <= 0 or available <= 0:
        return (0, 0, 0, 0)
    x, y, w, h = fit_rect(remote_w, remote_h, win_w, available)
    return x, y + top_inset, w, h


def to_remote(
    pos: tuple[int, int], rect: Rect, remote_w: int, remote_h: int
) -> tuple[int, int] | None:
    """Map a window position to a framebuffer pixel, or None if outside the image."""
    px, py = pos
    x, y, w, h = rect
    if w <= 0 or h <= 0:
        return None
    if not (x <= px < x + w and y <= py < y + h):
        return None
    return (
        min(remote_w - 1, (px - x) * remote_w // w),
        min(remote_h - 1, (py - y) * remote_h // h),
    )


_LAYOUT = re.compile(r"(\d+)x(\d+)(?:\+(\d+)\+(\d+))?")


@dataclass(frozen=True)
class DesktopLayout:
    """The remote's whole desktop, when the framebuffer shows only one screen.

    krfb on a multi-monitor Wayland desktop streams a single screen but scales
    pointer coordinates across the bounding box of every screen, so with two
    1920-wide monitors side by side the remote cursor travels twice as far as
    the local one. RFB has no way to report that layout, so it is given by
    hand: the desktop's size, and where the streamed screen sits within it.
    """

    width: int
    height: int
    x: int = 0
    y: int = 0

    @classmethod
    def parse(cls, spec: str) -> DesktopLayout:
        """Read an X geometry, WxH or WxH+X+Y."""
        match = _LAYOUT.fullmatch(spec.strip())
        if match is None:
            raise ValueError(f"expected WIDTHxHEIGHT+X+Y, got {spec!r}")
        width, height, x, y = (int(g) if g else 0 for g in match.groups())
        if width <= 0 or height <= 0:
            raise ValueError(f"desktop size must be positive, got {spec!r}")
        return cls(width, height, x, y)

    def __str__(self) -> str:
        return f"{self.width}x{self.height}+{self.x}+{self.y}"

    def place(
        self, pos: tuple[int, int], remote_w: int, remote_h: int
    ) -> tuple[int, int]:
        """The coordinate to send so the server lands on this screen pixel."""
        px, py = pos
        return (
            min(remote_w - 1, (self.x + px) * remote_w // self.width),
            min(remote_h - 1, (self.y + py) * remote_h // self.height),
        )


# Which screen of the remote desktop the server streams, as offered in the
# connect dialog. The other screen is assumed to match the streamed one, which
# RFB gives no way to check; an exact WxH+X+Y geometry covers the rest.
SINGLE, LEFT, RIGHT = "single", "left", "right"
SCREENS = (SINGLE, LEFT, RIGHT)
SCREEN_LABELS = {SINGLE: "Single", LEFT: "Left of 2", RIGHT: "Right of 2"}


def parse_screen(spec: str) -> str:
    """A normalised screen choice: single, left, right, or a WxH+X+Y geometry."""
    choice = spec.strip().lower()
    if choice in SCREENS:
        return choice
    return str(DesktopLayout.parse(choice))


def next_screen(screen: str) -> str:
    """The choice after this one, for a button that cycles through them."""
    if screen not in SCREENS:
        return SINGLE
    return SCREENS[(SCREENS.index(screen) + 1) % len(SCREENS)]


def screen_label(screen: str) -> str:
    return SCREEN_LABELS.get(screen, screen).lower()


def screen_layout(screen: str, remote_w: int, remote_h: int) -> DesktopLayout | None:
    """The desktop a screen choice implies for this framebuffer, if not single."""
    if screen == LEFT:
        return DesktopLayout(2 * remote_w, remote_h, 0, 0)
    if screen == RIGHT:
        return DesktopLayout(2 * remote_w, remote_h, remote_w, 0)
    if screen == SINGLE:
        return None
    return DesktopLayout.parse(screen)


def _desktop_size() -> tuple[int, int]:
    if hasattr(pygame.display, "get_desktop_sizes"):
        sizes = pygame.display.get_desktop_sizes()
        if sizes:
            return sizes[0]
    info = pygame.display.Info()
    return info.current_w, info.current_h


def _set_keyboard_grab(wanted: bool) -> bool:
    """Ask SDL for the keyboard, and report what actually happened."""
    pygame.event.set_keyboard_grab(bool(wanted))
    return bool(pygame.event.get_keyboard_grab())


class KeyboardHandover:
    """Gives the keyboard to the remote session by the best available means.

    Blocking the desktop's own global shortcuts is strongly preferred. A core
    X keyboard grab is only a fallback for desktops that offer no such
    facility: on KDE it is measurably worse than nothing, because KWin's
    shortcuts run through XInput2 and fire anyway, so Alt+Tab switches the
    local window *as well* as reaching the remote. The two are never combined.
    """

    def __init__(self, shortcuts=None, grab=None) -> None:
        self._shortcuts = shortcuts if shortcuts is not None else GlobalShortcuts()
        self._grab = grab if grab is not None else _set_keyboard_grab

    def __call__(self, wanted: bool) -> bool:
        if self._shortcuts.set_blocked(wanted) == wanted:
            return wanted
        return bool(self._grab(wanted))

    def release(self) -> None:
        """Hand everything back, unconditionally."""
        self._shortcuts.release()
        self._grab(False)


class KeyboardGrab:
    """Whether the local keyboard is handed over to the remote session.

    Without a grab the window manager swallows its own shortcuts — Alt+Tab
    above all — and they never reach this client to be forwarded. The grab is
    wanted only in fullscreen, where the session already owns the screen, so
    windowed mode keeps local window switching working.

    Two things learned from SDL's behaviour: the grab only takes while the
    window holds keyboard focus, so it must be re-applied when focus returns
    rather than set once at startup; and it must be dropped on focus loss, or
    it would steal keys from whatever the user switched to.
    """

    def __init__(self, apply=None) -> None:
        self._apply = apply if apply is not None else _set_keyboard_grab
        self._fullscreen = False
        self._focused = True
        self._override: bool | None = None
        self._active = False
        self._applied: bool | None = None

    @property
    def _policy(self) -> bool:
        return self._fullscreen if self._override is None else self._override

    @property
    def wanted(self) -> bool:
        return self._focused and self._policy

    @property
    def active(self) -> bool:
        """What the grab actually is, which a refused grab makes differ."""
        return self._active

    def set_fullscreen(self, value: bool) -> None:
        if value != self._fullscreen:
            self._fullscreen = value
            # A mode change re-establishes that mode's default, so an override
            # cannot silently persist into a mode where it makes no sense.
            self._override = None
            self._sync()

    def set_focused(self, value: bool) -> None:
        if value != self._focused:
            self._focused = value
            self._sync()

    def toggle(self) -> None:
        self._override = not self._policy
        self._sync()

    def _sync(self) -> None:
        wanted = self.wanted
        if wanted == self._applied:
            return
        self._applied = wanted
        self._active = bool(self._apply(wanted))


class Toolbar:
    """A strip of icon buttons above the framebuffer.

    Each button's label is its tooltip, shown while the pointer rests on it.
    """

    HEIGHT = 30
    REVEAL_BAND = 3
    _PAD = 6
    _GAP = 6
    _BUTTON_H = HEIGHT - 10
    # Icon buttons are narrow enough that all seven fit the smallest window we
    # ever open, so they never need shrinking.
    _BUTTON_W = 30

    def __init__(self, width: int = 0) -> None:
        self.fullscreen = False
        self.keys_remote = False
        self._revealed = False
        self._pointer: tuple[int, int] | None = None
        self.fullscreen_button = Button("Fullscreen", (0, 0, 1, 1), "fullscreen")
        self.keys_button = Button("Keys: local", (0, 0, 1, 1), "keyboard")
        self.colours_button = Button(
            "Colour: full", (0, 0, 1, 1), colours_icon(DEPTHS[0])
        )
        self.screen_button = Button(
            "Screen: single", (0, 0, 1, 1), screen_icon(SINGLE)
        )
        self.refresh_button = Button("Refresh screen", (0, 0, 1, 1), "refresh")
        self.paste_button = Button("Paste", (0, 0, 1, 1), "paste")
        self.disconnect_button = Button("Disconnect", (0, 0, 1, 1), "disconnect")
        self.layout(width)

    @property
    def buttons(self) -> list[Button]:
        return [
            self.fullscreen_button,
            self.keys_button,
            self.colours_button,
            self.screen_button,
            self.refresh_button,
            self.paste_button,
            self.disconnect_button,
        ]

    def layout(self, width: int) -> None:
        self.rect = pygame.Rect(0, 0, width, self.HEIGHT)
        y = (self.HEIGHT - self._BUTTON_H) // 2
        x = self._PAD
        for button in self.buttons:
            button.rect = pygame.Rect(x, y, self._BUTTON_W, self._BUTTON_H)
            x += self._BUTTON_W + self._GAP

    def set_fullscreen(self, value: bool) -> None:
        self.fullscreen = value
        self._revealed = False
        self.fullscreen_button.label = "Windowed" if value else "Fullscreen"
        self.fullscreen_button.icon = "windowed" if value else "fullscreen"

    def set_keyboard(self, grabbed: bool) -> None:
        """Show whether keystrokes are going to the remote or staying local."""
        self.keys_remote = grabbed
        self.keys_button.label = "Keys: remote" if grabbed else "Keys: local"

    def set_colours(self, bits: int) -> None:
        """Show the colour depth currently negotiated."""
        self.colours_button.label = f"Colour: {DEPTH_SHORT.get(bits, bits)}"
        self.colours_button.icon = colours_icon(bits)

    def set_screen(self, screen: str) -> None:
        """Show which of the remote's screens the pointer is placed for."""
        self.screen_button.label = f"Screen: {screen_label(screen)}"
        self.screen_button.icon = screen_icon(screen)

    @property
    def visible(self) -> bool:
        return self._revealed if self.fullscreen else True

    @property
    def hovered(self) -> Button | None:
        """The button under the pointer, whose tooltip is showing."""
        if not self.visible or self._pointer is None:
            return None
        return next((b for b in self.buttons if b.hit(self._pointer)), None)

    def pointer_moved(self, pos: tuple[int, int]) -> None:
        self._pointer = pos
        if not self.fullscreen:
            return
        y = pos[1]
        # Once up, the bar stays up anywhere over itself, so the pointer can
        # actually travel to a button without it vanishing on the way.
        self._revealed = y < self.HEIGHT if self._revealed else y <= self.REVEAL_BAND

    def pointer_left(self) -> None:
        """The pointer has left the window, taking any tooltip with it."""
        self._pointer = None

    def consumes(self, pos: tuple[int, int]) -> bool:
        """True if this pointer event belongs to the bar, not the remote."""
        return self.visible and bool(self.rect.collidepoint(pos))

    def action_at(self, pos: tuple[int, int]) -> str | None:
        if not self.visible:
            return None
        if self.fullscreen_button.hit(pos):
            return FULLSCREEN
        if self.keys_button.hit(pos):
            return KEYBOARD
        if self.colours_button.hit(pos):
            return COLOURS
        if self.screen_button.hit(pos):
            return SCREEN
        if self.refresh_button.hit(pos):
            return REFRESH
        if self.paste_button.hit(pos):
            return PASTE
        if self.disconnect_button.hit(pos):
            return DISCONNECT
        return None

    def draw(self, surface, font) -> None:
        pygame.draw.rect(surface, BAR_BG, self.rect)
        pygame.draw.line(
            surface, BORDER,
            (0, self.rect.bottom - 1), (self.rect.right, self.rect.bottom - 1),
        )
        hovered = self.hovered
        for button in self.buttons:
            draw_button(
                surface, font, button,
                # Lit while keystrokes go to the remote, as a toggle that is on.
                primary=button is self.keys_button and self.keys_remote,
                hover=button is hovered,
                icon_colour=DISCONNECT_RED if button is self.disconnect_button else TEXT,
            )
        if hovered is not None:
            draw_tooltip(surface, font, hovered.label, hovered.rect)


class Window:
    """A resizable window that blits RGBA frames, letterboxed, under a toolbar."""

    def __init__(
        self,
        remote_w: int,
        remote_h: int,
        title: str,
        colours: int = DEPTHS[0],
        on_colours=None,
        on_paste=None,
        on_refresh=None,
        screen: str = SINGLE,
        on_screen=None,
    ) -> None:
        pygame.init()
        pygame.font.init()
        pygame.display.set_caption(title)
        # Open at 1:1 where it fits, so the common case costs no scaling.
        # get_desktop_sizes, not Info(): once set_mode has been called — as the
        # connect dialog does — Info() reports the current window rather than
        # the screen, which silently shrank this window to the dialog's height.
        win_w, win_h = initial_size(
            remote_w, remote_h, *_desktop_size(), Toolbar.HEIGHT
        )
        self.surface = pygame.display.set_mode((win_w, win_h), pygame.RESIZABLE)
        self.remote_size = (remote_w, remote_h)
        self.fullscreen = False
        self.toolbar = Toolbar(win_w)
        self._handover = KeyboardHandover()
        self.grab = KeyboardGrab(apply=self._handover)
        self.colours = colours
        self._on_colours = on_colours
        self._on_paste = on_paste
        self._on_refresh = on_refresh
        self.screen = screen
        self._on_screen = on_screen
        self.toolbar.set_colours(colours)
        self.toolbar.set_screen(screen)
        self.toolbar.set_keyboard(self.grab.active)
        self._windowed_size = (win_w, win_h)
        self._font = pygame.font.SysFont("dejavusans,liberationsans,arial", 13)
        self._layout()

    @property
    def _top_inset(self) -> int:
        return 0 if self.fullscreen else Toolbar.HEIGHT

    def _layout(self) -> None:
        win_w, win_h = self.surface.get_size()
        self.toolbar.layout(win_w)
        self._rect = viewport_rect(*self.remote_size, win_w, win_h, self._top_inset)
        self.layout = screen_layout(self.screen, *self.remote_size)

    def resize(self, win_w: int, win_h: int) -> None:
        self.surface = pygame.display.set_mode((win_w, win_h), pygame.RESIZABLE)
        if not self.fullscreen:
            self._windowed_size = (win_w, win_h)
        self._layout()

    def toggle_fullscreen(self) -> None:
        self.fullscreen = not self.fullscreen
        self.toolbar.set_fullscreen(self.fullscreen)
        if self.fullscreen:
            # (0, 0) means "the current desktop mode", which is friendlier with
            # compositors than changing the video mode outright.
            self.surface = pygame.display.set_mode((0, 0), pygame.FULLSCREEN)
        else:
            self.surface = pygame.display.set_mode(
                self._windowed_size, pygame.RESIZABLE
            )
        # pygame posts no VIDEORESIZE for a mode change we made ourselves, so
        # the layout has to be redone here rather than waiting for an event.
        self._layout()
        # Fullscreen is where Alt+Tab should reach the remote, so the grab
        # follows the mode.
        self.grab.set_fullscreen(self.fullscreen)
        self.toolbar.set_keyboard(self.grab.active)

    def set_focused(self, focused: bool) -> None:
        self.grab.set_focused(focused)
        self.toolbar.set_keyboard(self.grab.active)

    def toggle_keyboard(self) -> None:
        """Hand the keyboard to the remote, or take it back."""
        self.grab.toggle()
        self.toolbar.set_keyboard(self.grab.active)

    def cycle_colours(self) -> None:
        """Move to the next colour depth and tell the session to renegotiate.

        The label changes at once rather than waiting for the server to
        confirm: the switch is applied within a frame or two, and a control
        that does not respond to a click reads as broken.
        """
        self.colours = next_depth(self.colours)
        self.toolbar.set_colours(self.colours)
        if self._on_colours is not None:
            self._on_colours(self.colours)

    def cycle_screen(self) -> None:
        """Place the pointer for the next screen choice, and tell the session.

        Takes effect with the next pointer event: there is nothing to
        renegotiate, only a different coordinate to send.
        """
        self.screen = next_screen(self.screen)
        self.layout = screen_layout(self.screen, *self.remote_size)
        self.toolbar.set_screen(self.screen)
        if self._on_screen is not None:
            self._on_screen(self.screen)

    def type_clipboard(self) -> None:
        """Push the local clipboard into the remote as keystrokes.

        For remotes that cannot accept RFB cut text — a Wayland desktop whose
        VNC server has no clipboard bridge — where key forwarding still works.
        """
        if self._on_paste is not None:
            self._on_paste()

    def refresh_screen(self) -> None:
        """Ask the session for every pixel again, for a server that missed a change."""
        if self._on_refresh is not None:
            self._on_refresh()

    def release_keyboard(self) -> None:
        """Give the desktop its shortcuts back. Safe to call more than once."""
        self._handover.release()

    def pointer_moved(self, pos: tuple[int, int]) -> None:
        self.toolbar.pointer_moved(pos)

    def to_remote(self, pos: tuple[int, int]) -> tuple[int, int] | None:
        """Map a window position to a pointer coordinate, or None if off-image."""
        remote = to_remote(pos, self._rect, *self.remote_size)
        if remote is None or self.layout is None:
            return remote
        return self.layout.place(remote, *self.remote_size)

    def draw(self, rgba: np.ndarray) -> None:
        """Present one RGBA frame."""
        height, width = rgba.shape[:2]
        if (width, height) != self.remote_size:
            # The remote desktop was resized under us.
            self.remote_size = (width, height)
            self._layout()

        # frombuffer needs contiguous memory; asyncvnc's channel swizzle for
        # some pixel formats returns a view, so make sure of it.
        frame = pygame.image.frombuffer(
            np.ascontiguousarray(rgba), (width, height), "RGBA"
        )
        x, y, w, h = self._rect
        if (w, h) != (width, height):
            frame = pygame.transform.smoothscale(frame, (w, h))
        self.surface.fill(LETTERBOX)
        self.surface.blit(frame, (x, y))
        if self.toolbar.visible:
            self.toolbar.draw(self.surface, self._font)
        pygame.display.flip()
