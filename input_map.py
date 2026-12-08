"""Translate local input events into RFB client-to-server messages.

asyncvnc's Keyboard/Mouse helpers are built for scripted automation: their
press()/hold() are context managers that release the key or button as soon as
the block exits, so they cannot express "shift is currently held" or a
click-drag. Interactive use needs independent down and up events, so we encode
those two messages ourselves (RFC 6143 7.5.4 and 7.5.5) and reuse asyncvnc's
public key_codes table for the name-to-keysym lookup.
"""

import struct

import pygame
from asyncvnc import key_codes

_KEY_EVENT = struct.Struct(">BB2xI")
_POINTER_EVENT = struct.Struct(">BBHH")

# Keys with no printable character, mapped from pygame's constant to the X11
# keysym name. Built by name so it survives pygame renaming constants between
# SDL versions, and filtered so an unknown name on either side just drops out.
_SPECIAL_NAMES = {
    "K_RETURN": "Return", "K_KP_ENTER": "KP_Enter", "K_BACKSPACE": "BackSpace",
    "K_TAB": "Tab", "K_ESCAPE": "Escape", "K_DELETE": "Delete",
    "K_INSERT": "Insert", "K_HOME": "Home", "K_END": "End",
    "K_PAGEUP": "Prior", "K_PAGEDOWN": "Next",
    "K_LEFT": "Left", "K_RIGHT": "Right", "K_UP": "Up", "K_DOWN": "Down",
    "K_LSHIFT": "Shift_L", "K_RSHIFT": "Shift_R",
    "K_LCTRL": "Control_L", "K_RCTRL": "Control_R",
    "K_LALT": "Alt_L", "K_RALT": "Alt_R",
    "K_LSUPER": "Super_L", "K_RSUPER": "Super_R",
    "K_LMETA": "Super_L", "K_RMETA": "Super_R",
    "K_CAPSLOCK": "Caps_Lock",
    "K_NUMLOCK": "Num_Lock", "K_NUMLOCKCLEAR": "Num_Lock",
    "K_SCROLLOCK": "Scroll_Lock", "K_SCROLLLOCK": "Scroll_Lock",
    "K_PRINT": "Print", "K_PRINTSCREEN": "Print",
    "K_PAUSE": "Pause", "K_MENU": "Menu",
    "K_KP0": "KP_0", "K_KP1": "KP_1", "K_KP2": "KP_2", "K_KP3": "KP_3",
    "K_KP4": "KP_4", "K_KP5": "KP_5", "K_KP6": "KP_6", "K_KP7": "KP_7",
    "K_KP8": "KP_8", "K_KP9": "KP_9",
    "K_KP_DIVIDE": "KP_Divide", "K_KP_MULTIPLY": "KP_Multiply",
    "K_KP_MINUS": "KP_Subtract", "K_KP_PLUS": "KP_Add",
    "K_KP_PERIOD": "KP_Decimal",
    **{f"K_F{n}": f"F{n}" for n in range(1, 13)},
}
_SPECIAL = {
    getattr(pygame, attr): key_codes[name]
    for attr, name in _SPECIAL_NAMES.items()
    if hasattr(pygame, attr) and name in key_codes
}

# pygame button number -> bit position in the RFB pointer button mask.
_BUTTON_BITS = {1: 0, 2: 1, 3: 2, 4: 3, 5: 4}


def key_event(keysym: int, down: bool) -> bytes:
    """Encode a KeyEvent message for a single key transition."""
    return _KEY_EVENT.pack(4, 1 if down else 0, keysym)


def pointer_event(mask: int, x: int, y: int) -> bytes:
    """Encode a PointerEvent message; mask is a bitmask of held buttons."""
    if not (0 <= x <= 0xFFFF and 0 <= y <= 0xFFFF):
        raise ValueError(f"pointer position out of range: ({x}, {y})")
    return _POINTER_EVENT.pack(5, mask, x, y)


def button_bit(button: int) -> int | None:
    """Bit position for a pygame mouse button, or None if we don't forward it."""
    return _BUTTON_BITS.get(button)


# Characters that are not printable but do have a keysym worth typing.
_TEXT_SPECIALS = {"\n": key_codes["Return"], "\t": key_codes["Tab"]}


def keysyms_for_text(text: str) -> list[int]:
    """Keysyms for typing `text` a character at a time.

    Used to push the local clipboard into a remote that cannot accept RFB cut
    text — a Wayland desktop whose VNC server has no clipboard bridge, for
    instance. The keysym carries the character, so no separate Shift is sent;
    the server maps it back to whatever key produces it.

    Characters with no keysym at all, such as emoji, are skipped rather than
    aborting the whole paste.
    """
    out = []
    for char in text.replace("\r\n", "\n").replace("\r", "\n"):
        keysym = _TEXT_SPECIALS.get(char)
        if keysym is None:
            keysym = key_codes.get(char)
        if keysym is not None:
            out.append(keysym)
    return out


def _keysym(key: int, char: str) -> int | None:
    """Resolve a pygame key plus its character to an X11 keysym."""
    char = char[:1]
    # A printable character carries the shift state for us: Shift+2 arrives as
    # '@', which is the keysym the remote actually needs.
    if char and 0x20 <= ord(char) < 0x7F:
        return key_codes.get(char)
    # Otherwise the character is absent (a key release) or a control code
    # (Ctrl+C arrives as '\x03'), so fall back to the key itself.
    if 0x20 <= key < 0x7F:
        return key_codes.get(chr(key))
    return _SPECIAL.get(key)


class KeyTracker:
    """Remembers which keysym each held key was pressed with.

    pygame reports no character on KEYUP, so re-deriving the keysym at release
    time would release XK_a after having pressed XK_A, leaving the remote
    convinced the shifted key is still down. Recording the press avoids that,
    and lets us free everything at once when the window loses focus.
    """

    def __init__(self) -> None:
        self._held: dict[int, int] = {}

    def press(self, key: int, char: str) -> int | None:
        """Keysym to send down, or None if the key has no mapping."""
        keysym = _keysym(key, char)
        if keysym is not None:
            self._held[key] = keysym
        return keysym

    def release(self, key: int) -> int | None:
        """Keysym to send up, or None if we never sent it down."""
        return self._held.pop(key, None)

    def release_all(self) -> list[int]:
        """Every held keysym, clearing the record."""
        held = list(self._held.values())
        self._held.clear()
        return held
