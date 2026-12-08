"""Persuading the desktop to let its own keyboard shortcuts through.

A core X keyboard grab is not enough for this, and on KDE it is actively
harmful. KWin registers its global shortcuts through XInput2, which a core
XGrabKeyboard does not suppress, so Alt+Tab reaches KWin regardless and it
switches windows locally *as well* as delivering the keys to us. Measured in
fullscreen: grabbing the keyboard causes the local switch, while asking
kglobalaccel to block its shortcuts prevents it.

The block is desktop-wide and not reference-counted, so a process that dies
while it holds one leaves the user with no shortcuts at all. Everything here
is arranged around making that hard: the block is only ever taken while our
window has focus, release() is unconditional, and the client releases at
startup as well as shutdown to clear anything a previous crash left behind.
"""

from __future__ import annotations

import subprocess
from typing import Callable, Sequence

_DBUS_COMMAND: tuple[str, ...] = (
    "gdbus",
    "call",
    "--session",
    "--dest",
    "org.kde.kglobalaccel",
    "--object-path",
    "/kglobalaccel",
    "--method",
    "org.kde.KGlobalAccel.blockGlobalShortcuts",
)
_TIMEOUT = 5.0


def _run_command(command: Sequence[str]) -> bool:
    """Run a D-Bus call, reporting only whether it worked."""
    try:
        result = subprocess.run(
            list(command), capture_output=True, timeout=_TIMEOUT, check=False
        )
    except (OSError, subprocess.SubprocessError):
        return False
    return result.returncode == 0


class GlobalShortcuts:
    """The desktop's own shortcuts, which can be handed to the remote."""

    def __init__(self, run: Callable[[Sequence[str]], bool] | None = None) -> None:
        self._run = run if run is not None else _run_command
        self._blocked = False

    @property
    def blocked(self) -> bool:
        return self._blocked

    def set_blocked(self, blocked: bool) -> bool:
        """Block or unblock; returns whether they are blocked now."""
        if blocked == self._blocked:
            return self._blocked
        if self._run((*_DBUS_COMMAND, "true" if blocked else "false")):
            self._blocked = blocked
        return self._blocked

    def release(self) -> None:
        """Hand shortcuts back, whatever we believe the current state to be.

        Unconditional on purpose: skipping this because the state looks clean
        is how a desktop ends up with no working shortcuts.
        """
        self._run((*_DBUS_COMMAND, "false"))
        self._blocked = False
