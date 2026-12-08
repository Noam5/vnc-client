"""The connect and certificate-trust dialogs.

Each dialog is a state machine that turns events into an outcome, kept
separate from its drawing so the behaviour can be tested without a display.
Both run a blocking loop, which is fine because they only ever run when no
session tasks exist yet — or, for the trust prompt, when the only other
pending work is the handshake that is waiting on the answer.
"""

from __future__ import annotations

import contextlib

import pygame

from clipboard import LocalClipboard
from framebuffer import DEPTH_LABELS, DEPTHS
from security import CertInfo
from store import Store
from viewer import SCREEN_LABELS, SCREENS, SINGLE, parse_screen
from widgets import BORDER, BUTTON, PRIMARY, TEXT, Button, Form, TextField, draw_button

CONNECT, QUIT = "connect", "quit"
ONCE, ALWAYS, CANCEL = "once", "always", "cancel"

DEFAULT_PORT = 5900

BG = (24, 26, 32)
FIELD_BG = (16, 18, 23)
BORDER_FOCUS = (96, 148, 220)
MUTED = (138, 146, 162)
ERROR = (232, 118, 118)

PAD = 24
LABEL_W = 86
FIELD_H = 32
ROW_GAP = 10
BUTTON_W, BUTTON_H = 112, 34
SEGMENT_GAP = 6


def clipboard_text() -> str | None:
    """Clipboard contents, or None if the platform will not give them up.

    Shares LocalClipboard rather than reading pygame.scrap directly: only one
    of the several text types can actually be written on this SDL build, and
    keeping one implementation means one place to get that wrong.
    """
    return LocalClipboard().read()


class Fonts:
    def __init__(self) -> None:
        pygame.font.init()
        self.body = pygame.font.SysFont("dejavusans,liberationsans,arial", 15)
        self.bold = pygame.font.SysFont("dejavusans,liberationsans,arial", 15, bold=True)
        self.mono = pygame.font.SysFont("dejavusansmono,liberationmono,monospace", 13)
        self.small = pygame.font.SysFont("dejavusans,liberationsans,arial", 13)


def _draw_field(surface, font, field: TextField, focused: bool) -> None:
    pygame.draw.rect(surface, FIELD_BG, field.rect, border_radius=4)
    pygame.draw.rect(
        surface, BORDER_FOCUS if focused else BORDER, field.rect, 1, border_radius=4
    )
    text = field.display()
    rendered = font.render(text, True, TEXT)
    x = field.rect.x + 9
    y = field.rect.centery - rendered.get_height() // 2
    surface.blit(rendered, (x, y))
    if focused:
        caret = x + font.size(text[: field.cursor])[0]
        pygame.draw.line(
            surface, BORDER_FOCUS, (caret, field.rect.y + 7),
            (caret, field.rect.bottom - 7), 1
        )


class ConnectDialog:
    """Asks for a host, port and password, and reports why a connect failed."""

    SIZE = (480, 372)

    def __init__(
        self,
        store: Store,
        host: str = "",
        port: int = DEFAULT_PORT,
        password: str = "",
        clipboard=None,
        screen: str | None = None,
    ) -> None:
        self.store = store
        self.error: str | None = None
        self._recent = store.recent()
        self._recent_index = 0
        if not host and self._recent:
            host, port = self._recent[0]
        # A host we have seen before comes back at the depth it was last used
        # with, which is the whole point of remembering it.
        self.colours = store.depth_for(host, port) or DEPTHS[0]
        # Likewise which of the remote's screens krfb streams, for a desktop
        # where it spreads the pointer across all of them.
        self.screen = screen or self._remembered_screen(host, port)

        self.host_field = TextField("Host", value=host, clipboard=clipboard)
        self.port_field = TextField(
            "Port", value=str(port), numeric=True, max_length=5, clipboard=clipboard
        )
        self.password_field = TextField(
            "Password", value=password, masked=True, clipboard=clipboard
        )
        self.form = Form([self.host_field, self.port_field, self.password_field])
        # A remembered host only needs its password.
        self.form.set_focus(2 if host else 0)

        width = self.SIZE[0]
        field_w = width - 2 * PAD - LABEL_W
        top = 62
        for index, field in enumerate(self.form.fields):
            field.rect = pygame.Rect(
                PAD + LABEL_W, top + index * (FIELD_H + ROW_GAP), field_w, FIELD_H
            )
        segment_top = self.form.fields[-1].rect.bottom + ROW_GAP
        segment_w = (field_w - SEGMENT_GAP * (len(DEPTHS) - 1)) // len(DEPTHS)
        self._segments = {}
        for index, bits in enumerate(DEPTHS):
            self._segments[bits] = Button(
                DEPTH_LABELS[bits],
                (
                    PAD + LABEL_W + index * (segment_w + SEGMENT_GAP),
                    segment_top,
                    segment_w,
                    FIELD_H,
                ),
            )
        self.segment_top = segment_top
        self.screen_top = segment_top + FIELD_H + ROW_GAP
        screen_w = (field_w - SEGMENT_GAP * (len(SCREENS) - 1)) // len(SCREENS)
        self._screen_segments = {}
        for index, choice in enumerate(SCREENS):
            self._screen_segments[choice] = Button(
                SCREEN_LABELS[choice],
                (
                    PAD + LABEL_W + index * (screen_w + SEGMENT_GAP),
                    self.screen_top,
                    screen_w,
                    FIELD_H,
                ),
            )
        self.error_y = self.screen_top + FIELD_H + 12
        button_y = self.SIZE[1] - PAD - BUTTON_H
        self.quit_button = Button(
            "Quit", (width - PAD - BUTTON_W, button_y, BUTTON_W, BUTTON_H)
        )
        self.connect_button = Button(
            "Connect",
            (width - PAD - 2 * BUTTON_W - 10, button_y, BUTTON_W, BUTTON_H),
        )

    # --- state ---------------------------------------------------------------

    def _port(self) -> int | None:
        text = self.port_field.value.strip()
        if not text:
            return DEFAULT_PORT
        port = int(text)
        return port if 1 <= port <= 65535 else None

    def credentials(self) -> tuple[str, int, str | None]:
        """Host, port, and password — blank meaning no password at all."""
        return (
            self.host_field.value.strip(),
            self._port() or DEFAULT_PORT,
            self.password_field.value or None,
        )

    def _remembered_screen(self, host: str, port: int) -> str:
        try:
            return parse_screen(self.store.layout_for(host, port) or SINGLE)
        except ValueError:
            return SINGLE

    def set_error(self, message: str) -> None:
        self.error = message

    def segment_for(self, bits: int):
        """The clickable segment for a colour depth."""
        return self._segments.get(bits)

    def screen_segment_for(self, choice: str):
        """The clickable segment for a screen choice."""
        return self._screen_segments.get(choice)

    def _submit(self) -> str | None:
        if not self.host_field.value.strip():
            self.error = "Enter a host to connect to"
            return None
        if self._port() is None:
            self.error = "Port must be between 1 and 65535"
            return None
        self.error = None
        return CONNECT

    def _cycle_recent(self, step: int) -> None:
        if not self._recent:
            return
        self._recent_index = (self._recent_index + step) % len(self._recent)
        host, port = self._recent[self._recent_index]
        self.host_field.clear()
        self.host_field.insert(host)
        self.port_field.clear()
        self.port_field.insert(str(port))
        self.colours = self.store.depth_for(host, port) or DEPTHS[0]
        self.screen = self._remembered_screen(host, port)

    def handle(self, event) -> str | None:
        if event.type == pygame.QUIT:
            return QUIT

        if event.type == pygame.MOUSEBUTTONDOWN and event.button == 1:
            if self.connect_button.hit(event.pos):
                return self._submit()
            if self.quit_button.hit(event.pos):
                return QUIT
            for bits, segment in self._segments.items():
                if segment.hit(event.pos):
                    self.colours = bits
                    return None
            for choice, segment in self._screen_segments.items():
                if segment.hit(event.pos):
                    self.screen = choice
                    return None
            for index, field in enumerate(self.form.fields):
                if field.rect.collidepoint(event.pos):
                    self.form.set_focus(index)
            return None

        if event.type == pygame.KEYDOWN:
            if event.key == pygame.K_ESCAPE:
                return QUIT
            if event.key in (pygame.K_RETURN, pygame.K_KP_ENTER):
                return self._submit()
            if event.key in (pygame.K_DOWN, pygame.K_UP) and self.form.focus == 0:
                self._cycle_recent(1 if event.key == pygame.K_DOWN else -1)
                return None

        if self.form.handle(event):
            self.error = None
        return None

    # --- drawing -------------------------------------------------------------

    def draw(self, surface, fonts: Fonts) -> None:
        surface.fill(BG)
        title = fonts.bold.render("Connect to a VNC server", True, TEXT)
        surface.blit(title, (PAD, PAD))

        for index, field in enumerate(self.form.fields):
            label = fonts.body.render(field.label, True, MUTED)
            surface.blit(
                label, (PAD, field.rect.centery - label.get_height() // 2)
            )
            _draw_field(surface, fonts.body, field, self.form.focus == index)

        label = fonts.body.render("Colour", True, MUTED)
        surface.blit(label, (PAD, self.segment_top + (FIELD_H - label.get_height()) // 2))
        for bits, segment in self._segments.items():
            draw_button(surface, fonts.small, segment, primary=bits == self.colours)

        # Only for a remote with more than one screen; an exact geometry given
        # on the command line lights none of them.
        label = fonts.body.render("Screen", True, MUTED)
        surface.blit(label, (PAD, self.screen_top + (FIELD_H - label.get_height()) // 2))
        for choice, segment in self._screen_segments.items():
            draw_button(surface, fonts.small, segment, primary=choice == self.screen)

        if self.error:
            message = fonts.small.render(self.error, True, ERROR)
            surface.blit(message, (PAD, self.error_y))
        elif self._recent:
            hint = fonts.small.render(
                f"Up/Down cycles {len(self._recent)} recent host"
                f"{'s' if len(self._recent) > 1 else ''}",
                True,
                MUTED,
            )
            surface.blit(hint, (PAD, self.error_y))

        draw_button(surface, fonts.body, self.connect_button, primary=True)
        draw_button(surface, fonts.body, self.quit_button)


class TrustDialog:
    """Shows an unrecognised certificate and asks what to do about it."""

    SIZE = (560, 300)

    def __init__(self, info: CertInfo, host: str) -> None:
        self.info = info
        self.host = host
        width, height = self.SIZE
        button_y = height - PAD - BUTTON_H
        self.cancel_button = Button(
            "Cancel", (width - PAD - BUTTON_W, button_y, BUTTON_W, BUTTON_H)
        )
        self.always_button = Button(
            "Trust always",
            (width - PAD - 2 * BUTTON_W - 10, button_y, BUTTON_W, BUTTON_H),
        )
        self.once_button = Button(
            "Trust once",
            (width - PAD - 3 * BUTTON_W - 20, button_y, BUTTON_W, BUTTON_H),
        )

    def rows(self) -> list[tuple[str, str]]:
        """(label, value) pairs; an empty label means a full-width line.

        Kept as pairs rather than padded strings so the values can be drawn in
        a real column — space-padding does not align in a proportional font.
        """
        info = self.info
        grouped = info.grouped_fingerprint
        return [
            ("", f"{self.host} presented a certificate this client"),
            ("", "has not seen before."),
            ("", ""),
            ("Subject", info.subject),
            (
                "Issuer",
                info.issuer + ("   (self-signed)" if info.self_signed else ""),
            ),
            (
                "Valid",
                f"{info.not_before:%Y-%m-%d} to {info.not_after:%Y-%m-%d}"
                + ("   EXPIRED" if info.expired else ""),
            ),
            ("", ""),
            ("", "SHA-256 fingerprint"),
            ("", grouped[:47]),
            ("", grouped[48:]),
        ]

    def lines(self) -> list[str]:
        """The same content as flat text."""
        return [
            f"{label}   {value}".strip() if label else value
            for label, value in self.rows()
        ]

    def handle(self, event) -> str | None:
        if event.type == pygame.QUIT:
            return CANCEL
        if event.type == pygame.MOUSEBUTTONDOWN and event.button == 1:
            if self.once_button.hit(event.pos):
                return ONCE
            if self.always_button.hit(event.pos):
                return ALWAYS
            if self.cancel_button.hit(event.pos):
                return CANCEL
            return None
        if event.type == pygame.KEYDOWN:
            if event.key == pygame.K_ESCAPE:
                return CANCEL
            # Enter deliberately trusts only for this session: persisting a
            # certificate should take a real decision, not a reflex.
            if event.key in (pygame.K_RETURN, pygame.K_KP_ENTER):
                return ONCE
        return None

    def draw(self, surface, fonts: Fonts) -> None:
        surface.fill(BG)
        title = fonts.bold.render("Unrecognised certificate", True, TEXT)
        surface.blit(title, (PAD, PAD))
        y = PAD + 34
        value_x = PAD + 76
        for label, value in self.rows():
            if not label and not value:
                y += 8
                continue
            fingerprint_line = value.count(":") > 4
            font = fonts.mono if fingerprint_line else fonts.small
            if label:
                surface.blit(fonts.small.render(label, True, MUTED), (PAD, y))
            surface.blit(
                font.render(value, True, TEXT if fingerprint_line else MUTED),
                (value_x if label else PAD, y),
            )
            y += font.get_height() + 3
        draw_button(surface, fonts.body, self.once_button, primary=True)
        draw_button(surface, fonts.body, self.always_button)
        draw_button(surface, fonts.body, self.cancel_button)


def run(dialog, title: str) -> str:
    """Show a dialog and block until it produces an outcome."""
    pygame.display.set_caption(title)
    surface = pygame.display.set_mode(dialog.SIZE)
    fonts = Fonts()
    with contextlib.suppress(Exception):
        pygame.key.start_text_input()
    clock = pygame.time.Clock()
    try:
        while True:
            for event in pygame.event.get():
                outcome = dialog.handle(event)
                if outcome:
                    return outcome
            dialog.draw(surface, fonts)
            pygame.display.flip()
            clock.tick(60)
    finally:
        with contextlib.suppress(Exception):
            pygame.key.stop_text_input()
