"""Small on-disk memory: which certificates are trusted, and where you connect.

Deliberately plain text in the style of ssh's known_hosts, so it can be read,
audited and edited by hand. Passwords are never written here, or anywhere else.

Every read and write degrades quietly: a config directory that cannot be read
or written should mean "nothing remembered", never a failure to connect.
"""

from __future__ import annotations

import os
from pathlib import Path

DEFAULT_ROOT = (
    Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config") / "vnc-client"
)
_FILE_MODE = 0o600
_PREFIX = "sha256:"


def normalise_fingerprint(fingerprint: str) -> str:
    """Lower-case hex with any colon grouping removed."""
    return fingerprint.replace(":", "").strip().lower()


class Store:
    """Trusted certificate fingerprints and recently used hosts."""

    RECENT_LIMIT = 10

    def __init__(self, root: Path | str | None = None) -> None:
        self.root = Path(root) if root is not None else DEFAULT_ROOT
        self.known_hosts_file = self.root / "known_hosts"
        self.recent_file = self.root / "recent"
        self.layouts_file = self.root / "layouts"

    # --- files ---------------------------------------------------------------

    def _read_lines(self, path: Path) -> list[str]:
        try:
            return path.read_text(encoding="utf-8").splitlines()
        except OSError:
            return []

    def _write_lines(self, path: Path, lines: list[str]) -> None:
        try:
            self.root.mkdir(parents=True, exist_ok=True)
            path.write_text("".join(f"{line}\n" for line in lines), encoding="utf-8")
            os.chmod(path, _FILE_MODE)
        except OSError:
            pass

    # --- host:port keys ------------------------------------------------------

    @staticmethod
    def _key(host: str, port: int) -> str:
        return f"{host}:{port}"

    @staticmethod
    def _split(key: str) -> tuple[str, int] | None:
        # rpartition, not partition: IPv6 literals are full of colons and the
        # port is always last.
        host, _, port = key.rpartition(":")
        if not host or not port.isdigit():
            return None
        return host, int(port)

    @staticmethod
    def _parse_known(line: str) -> tuple[str, str] | None:
        line = line.strip()
        if not line or line.startswith("#"):
            return None
        parts = line.split()
        if len(parts) != 2 or not parts[1].startswith(_PREFIX):
            return None
        return parts[0], parts[1][len(_PREFIX) :]

    # --- trusted certificates ------------------------------------------------

    def fingerprint_for(self, host: str, port: int) -> str | None:
        """The fingerprint previously trusted for this host, if any."""
        key = self._key(host, port)
        for line in self._read_lines(self.known_hosts_file):
            entry = self._parse_known(line)
            if entry is not None and entry[0] == key:
                return entry[1]
        return None

    def _without(self, key: str) -> list[str]:
        """Every line except this host's, preserving comments and hand edits."""
        kept = []
        for line in self._read_lines(self.known_hosts_file):
            entry = self._parse_known(line)
            if entry is None or entry[0] != key:
                kept.append(line)
        return kept

    def trust(self, host: str, port: int, fingerprint: str) -> None:
        key = self._key(host, port)
        lines = self._without(key)
        lines.append(f"{key} {_PREFIX}{normalise_fingerprint(fingerprint)}")
        self._write_lines(self.known_hosts_file, lines)

    def forget(self, host: str, port: int) -> None:
        self._write_lines(self.known_hosts_file, self._without(self._key(host, port)))

    # --- recent hosts --------------------------------------------------------

    def _recent_entries(self) -> list[tuple[tuple[str, int], int | None]]:
        """Parsed recent lines: ((host, port), colour depth or None)."""
        out: list[tuple[tuple[str, int], int | None]] = []
        seen = set()
        for line in self._read_lines(self.recent_file):
            parts = line.strip().split()
            if not parts:
                continue
            target = self._split(parts[0])
            if target is None or target in seen:
                continue
            depth = None
            if len(parts) > 1 and parts[1].isdigit():
                depth = int(parts[1])
            seen.add(target)
            out.append((target, depth))
        return out[: self.RECENT_LIMIT]

    def recent(self) -> list[tuple[str, int]]:
        """Hosts most recently connected to, newest first."""
        return [target for target, _ in self._recent_entries()]

    def depth_for(self, host: str, port: int) -> int | None:
        """The colour depth last used with this host, if any."""
        for target, depth in self._recent_entries():
            if target == (host, port):
                return depth
        return None

    def remember(self, host: str, port: int, colours: int | None = None) -> None:
        """Record a host as most recent, optionally with its colour depth."""
        target = (host, port)
        entries = [(target, colours)]
        entries += [
            (other, depth)
            for other, depth in self._recent_entries()
            if other != target
        ]
        lines = []
        for (entry_host, entry_port), depth in entries[: self.RECENT_LIMIT]:
            key = self._key(entry_host, entry_port)
            lines.append(f"{key} {depth}" if depth is not None else key)
        self._write_lines(self.recent_file, lines)

    # --- remote desktop layouts ----------------------------------------------

    def _layout_lines(self) -> list[tuple[str, str]]:
        out = []
        for line in self._read_lines(self.layouts_file):
            parts = line.split()
            if len(parts) == 2:
                out.append((parts[0], parts[1]))
        return out

    def layout_for(self, host: str, port: int) -> str | None:
        """The remote desktop layout given for this host, as text, if any."""
        key = self._key(host, port)
        return next((spec for k, spec in self._layout_lines() if k == key), None)

    def remember_layout(self, host: str, port: int, spec: str | None) -> None:
        """Record this host's desktop layout, or forget it when spec is None."""
        key = self._key(host, port)
        lines = [f"{k} {s}" for k, s in self._layout_lines() if k != key]
        if spec is not None:
            lines.append(f"{key} {spec}")
        self._write_lines(self.layouts_file, lines)
