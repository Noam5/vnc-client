"""A small per-session log, so that "it does not work" can become evidence.

A GUI launched from an application menu has nowhere to print, so anything
worth knowing after the fact has to be written down.

It records what happened and never what was copied. A log that holds clipboard
contents will sooner or later hold a password, so only lengths and outcomes go
in.
"""

from __future__ import annotations

import time
from pathlib import Path

MAX_LINES = 2000


class SessionLog:
    """Append-only notes about one session, truncated at the start of each."""

    def __init__(self, path: Path | str, max_lines: int = MAX_LINES) -> None:
        self.path = Path(path)
        self._max_lines = max_lines
        self._lines = 0
        self._full = False
        self._start()

    def _start(self) -> None:
        try:
            self.path.parent.mkdir(parents=True, exist_ok=True)
            self.path.write_text("")
        except OSError:
            pass

    def describe(self) -> str:
        return f"session log: {self.path}"

    def write(self, message: str) -> None:
        if self._full:
            return
        if self._lines >= self._max_lines:
            self._full = True
            message = "log truncated; further events are not recorded"
        stamp = time.strftime("%H:%M:%S")
        try:
            with self.path.open("a", encoding="utf-8") as handle:
                handle.write(f"[{stamp}] {message}\n")
        except OSError:
            return
        self._lines += 1

    # --- clipboard, recorded by size only -----------------------------------

    def clipboard_sent(self, text: str) -> None:
        self.write(f"clipboard: sent {len(text)} characters to the remote")

    def clipboard_received(self, text: str) -> None:
        self.write(
            f"clipboard: received {len(text)} characters from the remote "
            f"and applied them locally"
        )

    def clipboard_unchanged(self) -> None:
        self.write("clipboard: local contents unchanged")

    def clipboard_skipped(self, reason: str) -> None:
        self.write(f"clipboard: not sent ({reason})")
