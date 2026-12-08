"""Minimal pygame input widgets.

pygame ships no widget toolkit, so the login dialog needs its own. Editing is
driven by TEXTINPUT events rather than KEYDOWN characters: TEXTINPUT is what
gives shifted symbols, dead keys and IME composition the behaviour the
platform intends. KEYDOWN.unicode is the right choice for forwarding
keystrokes to a remote desktop, as input_map does, and the wrong one for
typing into a local field.

Input handling is kept free of drawing so it can be tested without a display.
"""

from __future__ import annotations

from typing import Callable, Iterable

import pygame

import icons

MASK_CHAR = "•"

# Shared palette for anything drawn with these widgets.
TEXT = (222, 226, 234)
BORDER = (58, 63, 76)
BUTTON = (44, 48, 58)
HOVER = (58, 63, 76)
PRIMARY = (52, 104, 184)


class TextField:
    """A single-line editable string with a cursor."""

    def __init__(
        self,
        label: str,
        value: str = "",
        masked: bool = False,
        max_length: int = 255,
        numeric: bool = False,
        clipboard: Callable[[], str | None] | None = None,
    ) -> None:
        self.label = label
        self.masked = masked
        self.max_length = max_length
        self.numeric = numeric
        self._clipboard = clipboard
        self.value = ""
        self.cursor = 0
        self.insert(value)

    def display(self) -> str:
        """What to draw: the value, or bullets if this field is masked."""
        return MASK_CHAR * len(self.value) if self.masked else self.value

    def insert(self, text: str) -> None:
        text = "".join(char for char in text if char.isprintable())
        if self.numeric:
            text = "".join(char for char in text if char.isdigit())
        room = self.max_length - len(self.value)
        text = text[:room] if room > 0 else ""
        if not text:
            return
        self.value = self.value[: self.cursor] + text + self.value[self.cursor :]
        self.cursor += len(text)

    def clear(self) -> None:
        self.value = ""
        self.cursor = 0

    def handle(self, event) -> bool:
        """Apply an event; True if this field consumed it."""
        if event.type == pygame.TEXTINPUT:
            self.insert(event.text)
            return True
        if event.type != pygame.KEYDOWN:
            return False

        control = bool(event.mod & pygame.KMOD_CTRL)
        key = event.key

        if control and key == pygame.K_u:
            self.clear()
        elif control and key == pygame.K_v:
            self._paste()
        elif key == pygame.K_BACKSPACE:
            if self.cursor > 0:
                self.value = self.value[: self.cursor - 1] + self.value[self.cursor :]
                self.cursor -= 1
        elif key == pygame.K_DELETE:
            self.value = self.value[: self.cursor] + self.value[self.cursor + 1 :]
        elif key == pygame.K_LEFT:
            self.cursor = max(0, self.cursor - 1)
        elif key == pygame.K_RIGHT:
            self.cursor = min(len(self.value), self.cursor + 1)
        elif key == pygame.K_HOME:
            self.cursor = 0
        elif key == pygame.K_END:
            self.cursor = len(self.value)
        else:
            return False
        return True

    def _paste(self) -> None:
        if self._clipboard is None:
            return
        self.insert((self._clipboard() or "").strip())


class Form:
    """An ordered set of fields with one of them focused."""

    def __init__(self, fields: Iterable[TextField]) -> None:
        self.fields = list(fields)
        self.focus = 0

    @property
    def focused(self) -> TextField:
        return self.fields[self.focus]

    def set_focus(self, index: int) -> None:
        if 0 <= index < len(self.fields):
            self.focus = index

    def move_focus(self, step: int) -> None:
        self.focus = (self.focus + step) % len(self.fields)

    def handle(self, event) -> bool:
        if event.type == pygame.KEYDOWN and event.key == pygame.K_TAB:
            self.move_focus(-1 if event.mod & pygame.KMOD_SHIFT else 1)
            return True
        return self.focused.handle(event)


class Button:
    """A labelled rectangle that knows whether it was clicked.

    A button with an icon draws that instead of its label, and the label
    becomes the tooltip that says what it does.
    """

    def __init__(self, label: str, rect, icon: str | None = None) -> None:
        self.label = label
        self.rect = pygame.Rect(rect)
        self.icon = icon

    def hit(self, pos) -> bool:
        return bool(self.rect.collidepoint(pos))


def draw_button(
    surface, font, button: Button, primary: bool = False, hover: bool = False,
    icon_colour=TEXT,
) -> None:
    """Draw a button; primary ones are filled rather than outlined."""
    fill = PRIMARY if primary else HOVER if hover else BUTTON
    pygame.draw.rect(surface, fill, button.rect, border_radius=4)
    if not primary:
        pygame.draw.rect(surface, BORDER, button.rect, 1, border_radius=4)
    if button.icon is not None:
        inner = button.rect.inflate(-6, -4)
        icons.draw(surface, button.icon, inner, icon_colour)
        return
    label = font.render(button.label, True, TEXT)
    surface.blit(label, label.get_rect(center=button.rect.center))


def draw_tooltip(surface, font, text: str, anchor) -> None:
    """A small caption just below `anchor` (a rect), kept on screen."""
    anchor = pygame.Rect(anchor)
    label = font.render(text, True, TEXT)
    box = label.get_rect().inflate(12, 6)
    box.topleft = (anchor.left, anchor.bottom + 4)
    box.right = min(box.right, surface.get_width() - 2)
    box.left = max(box.left, 2)
    pygame.draw.rect(surface, BUTTON, box, border_radius=4)
    pygame.draw.rect(surface, BORDER, box, 1, border_radius=4)
    surface.blit(label, label.get_rect(center=box.center))
