"""Bidirectional clipboard synchronisation.

RFB cut text is Latin-1 with LF-only line endings (RFC 6143 7.5.6), so text is
normalised on the way out and characters outside Latin-1 cannot be carried at
all — no emoji, no CJK. Doing better needs the extended-clipboard
pseudo-encoding, which this client does not implement.

Nothing here reports local clipboard changes: neither SDL nor pygame offers an
event for it, so the contents are polled.

Note that syncing local to remote automatically means anything copied on this
machine reaches the remote as it is copied, passwords included.
"""

from __future__ import annotations

from typing import Callable

import pygame

# A copied megabyte would stall a slow link for no good reason.
MAX_BYTES = 256 * 1024

# Only this type can be written on the SDL/X11 build here; pygame.SCRAP_TEXT
# ("text/plain") is accepted for reads but refused for writes. Reads try
# several types because other applications advertise whichever they please.
_WRITE_TYPE = "text/plain;charset=utf-8"
_READ_TYPES = (_WRITE_TYPE, "UTF8_STRING", "text/plain", "STRING")


class LocalClipboard:
    """The desktop clipboard, as far as pygame will let us reach it."""

    def __init__(self) -> None:
        self._ready = False

    def _prepare(self) -> bool:
        if self._ready:
            return True
        try:
            if not pygame.scrap.get_init():
                pygame.scrap.init()
            pygame.scrap.set_mode(pygame.SCRAP_CLIPBOARD)
        except Exception:
            return False
        self._ready = True
        return True

    def read(self) -> str | None:
        if not self._prepare():
            return None
        for kind in _READ_TYPES:
            try:
                raw = pygame.scrap.get(kind)
            except Exception:
                continue
            if raw:
                return raw.decode("utf-8", "replace").replace("\x00", "")
        return None

    def write(self, text: str) -> None:
        if not self._prepare():
            return
        pygame.scrap.put(_WRITE_TYPE, text.encode("utf-8"))


class ClipboardSync:
    """Keeps the local and remote clipboards in step.

    The hazard is an echo: putting the remote's text on the local clipboard
    makes the next poll see a change and send it straight back, which bounces
    forever. Both the last text received and the last sent are remembered so
    neither direction repeats the other.
    """

    def __init__(
        self,
        local,
        send: Callable[[str], None],
        max_bytes: int = MAX_BYTES,
        log=None,
    ) -> None:
        self._local = local
        self._send = send
        self._max_bytes = max_bytes
        self._log = log
        # Whatever was already on the clipboard belongs to the user's earlier
        # work, not to this session, so it is not pushed to the remote.
        self._last_local = self._read()
        self._last_remote: str | None = None
        self._last_sent: str | None = None
        if self._log is not None:
            state = "readable" if self._last_local is not None else "NOT readable"
            self._log.write(f"clipboard: local clipboard is {state}")

    def _read(self) -> str | None:
        try:
            return self._local.read()
        except Exception:
            return None

    def for_the_wire(self, text: str) -> str | None:
        """Normalised Latin-1 text, or None if there is nothing to send."""
        text = text.replace("\r\n", "\n").replace("\r", "\n")
        if not text:
            return None
        encoded = text.encode("latin-1", "replace")
        if len(encoded) > self._max_bytes:
            return None
        return encoded.decode("latin-1")

    def _skipped(self, reason: str) -> None:
        if self._log is not None:
            self._log.clipboard_skipped(reason)

    def poll(self) -> bool:
        """Send the local clipboard if it has changed. True if anything went."""
        text = self._read()
        if text is None or text == self._last_local:
            return False
        self._last_local = text
        if text == self._last_remote:
            self._skipped("it is the text the remote just sent")
            return False
        payload = self.for_the_wire(text)
        if payload is None:
            too_large = len(text.encode("latin-1", "replace")) > self._max_bytes
            self._skipped(
                f"too large ({len(text)} characters)" if too_large else "empty"
            )
            return False
        self._last_sent = payload
        self._send(payload)
        if self._log is not None:
            self._log.clipboard_sent(payload)
        return True

    def receive(self, text: str) -> bool:
        """Put text from the remote on the local clipboard. True if applied."""
        if text == self._last_remote or text == self._last_sent:
            return False
        self._last_remote = text
        # Our own write must not look like a local change on the next poll.
        self._last_local = text
        try:
            self._local.write(text)
        except Exception:
            self._skipped("the local clipboard refused the write")
            return False
        if self._log is not None:
            self._log.clipboard_received(text)
        return True
