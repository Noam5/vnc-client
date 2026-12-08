#!/usr/bin/env python3
"""Desktop integration: a launcher entry and its icon.

Installs a freedesktop `.desktop` entry plus a themed icon so the client can
be started from the application menu with no shell involved. Everything lands
under the user's data directory, so no root is needed.

Run it with the project's own interpreter:

    .venv/bin/python launcher.py            # install
    .venv/bin/python launcher.py --uninstall
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
from pathlib import Path

from PIL import Image, ImageDraw

ICON_NAME = "vnc-client"
# Must match the WM class the running window reports, or the taskbar shows a
# generic icon instead of this one. vnc_client.py sets it via SDL.
WM_CLASS = "vnc-client"
APP_NAME = "VNC Client"
ICON_SIZES = (16, 24, 32, 48, 64, 128, 256, 512)

DEFAULT_ROOT = Path(
    os.environ.get("XDG_DATA_HOME") or Path.home() / ".local" / "share"
)

# Artwork is drawn once at this size and downsampled, so stroke weights stay
# proportional at every icon size.
CANVAS = 1024
BEZEL = (27, 30, 38, 255)
BEZEL_EDGE = (58, 63, 76, 255)
SCREEN_TOP = (66, 138, 224)
SCREEN_BOTTOM = (30, 86, 160)
CURSOR = (240, 244, 250, 255)
CURSOR_EDGE = (18, 22, 30, 255)

_BODY = (56, 88, 968, 712)
_SCREEN = (112, 144, 912, 656)
_NECK = (448, 700, 576, 840)
_BASE = (312, 836, 712, 904)
_CURSOR_TIP = (600, 300)
_CURSOR_HEIGHT = 300
# A classic pointer, normalised so the tip is at the origin and the tail ends
# at y = 1.2.
_CURSOR_SHAPE = (
    (0.00, 0.00), (0.00, 1.00), (0.27, 0.73), (0.45, 1.20),
    (0.62, 1.13), (0.45, 0.66), (0.78, 0.66),
)
# A point comfortably inside the pointer's body, for tests to sample.
_CURSOR_PROBE = (630, 400)

# Characters the freedesktop spec reserves in an Exec value.
_RESERVED = set(" \t\n\"'\\><~|&;$*?#()`")


# --- desktop entry -----------------------------------------------------------

def _quote(argument: str) -> str:
    if not any(char in _RESERVED for char in argument):
        return argument
    escaped = argument
    for char in ("\\", '"', "`", "$"):  # backslash first
        escaped = escaped.replace(char, "\\" + char)
    return f'"{escaped}"'


def desktop_entry(command: list[str], name: str = APP_NAME) -> str:
    """A freedesktop desktop entry that launches `command`."""
    exec_line = " ".join(_quote(part) for part in command)
    return (
        "\n".join(
            [
                "[Desktop Entry]",
                "Type=Application",
                "Version=1.0",
                f"Name={name}",
                "GenericName=Remote Desktop Viewer",
                "Comment=Connect to a VNC server and control the remote desktop",
                f"Exec={exec_line}",
                f"Icon={ICON_NAME}",
                "Terminal=false",
                "Categories=Network;RemoteAccess;",
                "Keywords=VNC;RFB;remote;desktop;viewer;",
                "StartupNotify=true",
                f"StartupWMClass={WM_CLASS}",
            ]
        )
        + "\n"
    )


def default_command(root: Path | str | None = None) -> list[str]:
    """The interpreter and script to launch, as absolute paths.

    Prefers the project's virtualenv over whatever interpreter happens to be
    running, since a launcher clicked from a menu inherits none of our PATH.

    The venv path is deliberately *not* resolved: a virtualenv's bin/python is
    a symlink to the base interpreter, and following it would launch a Python
    with none of the venv's site-packages, so the app would fail to import
    pygame and the launcher would appear to do nothing.
    """
    here = Path(root) if root is not None else Path(__file__).resolve().parent
    venv = here / ".venv" / "bin" / "python"
    interpreter = str(venv) if venv.exists() else sys.executable
    return [interpreter, str(here / "vnc_client.py")]


# --- artwork -----------------------------------------------------------------

def _cursor_polygon() -> list[tuple[float, float]]:
    tip_x, tip_y = _CURSOR_TIP
    return [
        (tip_x + x * _CURSOR_HEIGHT, tip_y + y * _CURSOR_HEIGHT)
        for x, y in _CURSOR_SHAPE
    ]


def cursor_probe_point(size: int) -> tuple[int, int]:
    """A pixel inside the pointer at the given icon size."""
    scale = size / CANVAS
    return int(_CURSOR_PROBE[0] * scale), int(_CURSOR_PROBE[1] * scale)


def _rounded_mask(size: tuple[int, int], radius: int) -> Image.Image:
    mask = Image.new("L", size, 0)
    ImageDraw.Draw(mask).rounded_rectangle(
        (0, 0, size[0] - 1, size[1] - 1), radius, fill=255
    )
    return mask


def _vertical_gradient(size, top, bottom) -> Image.Image:
    image = Image.new("RGB", size)
    draw = ImageDraw.Draw(image)
    span = max(size[1] - 1, 1)
    for y in range(size[1]):
        ratio = y / span
        draw.line(
            [(0, y), (size[0], y)],
            fill=tuple(
                int(start + (end - start) * ratio) for start, end in zip(top, bottom)
            ),
        )
    return image


_master: Image.Image | None = None


def _draw_master() -> Image.Image:
    image = Image.new("RGBA", (CANVAS, CANVAS), (0, 0, 0, 0))
    draw = ImageDraw.Draw(image)
    # Stand first, so the monitor body covers where the neck meets it.
    draw.rectangle(_NECK, fill=BEZEL)
    draw.rounded_rectangle(_BASE, 30, fill=BEZEL)
    draw.rounded_rectangle(_BODY, 80, fill=BEZEL, outline=BEZEL_EDGE, width=10)

    width = _SCREEN[2] - _SCREEN[0] + 1
    height = _SCREEN[3] - _SCREEN[1] + 1
    image.paste(
        _vertical_gradient((width, height), SCREEN_TOP, SCREEN_BOTTOM),
        (_SCREEN[0], _SCREEN[1]),
        _rounded_mask((width, height), 40),
    )

    ImageDraw.Draw(image).polygon(
        _cursor_polygon(), fill=CURSOR, outline=CURSOR_EDGE, width=14
    )
    return image


def icon_image(size: int) -> Image.Image:
    """The icon rendered at `size` square, RGBA with a transparent surround."""
    global _master
    if _master is None:
        _master = _draw_master()
    return _master.resize((size, size), Image.Resampling.LANCZOS)


def _hex(colour) -> str:
    return "#%02x%02x%02x" % tuple(colour[:3])


def icon_svg() -> str:
    """The same artwork as a scalable icon."""
    points = " ".join(f"{x:.0f},{y:.0f}" for x, y in _cursor_polygon())
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {CANVAS} {CANVAS}">
  <defs>
    <linearGradient id="screen" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0" stop-color="{_hex(SCREEN_TOP)}"/>
      <stop offset="1" stop-color="{_hex(SCREEN_BOTTOM)}"/>
    </linearGradient>
  </defs>
  <rect x="{_NECK[0]}" y="{_NECK[1]}" width="{_NECK[2] - _NECK[0]}"
        height="{_NECK[3] - _NECK[1]}" fill="{_hex(BEZEL)}"/>
  <rect x="{_BASE[0]}" y="{_BASE[1]}" width="{_BASE[2] - _BASE[0]}"
        height="{_BASE[3] - _BASE[1]}" rx="30" fill="{_hex(BEZEL)}"/>
  <rect x="{_BODY[0]}" y="{_BODY[1]}" width="{_BODY[2] - _BODY[0]}"
        height="{_BODY[3] - _BODY[1]}" rx="80" fill="{_hex(BEZEL)}"
        stroke="{_hex(BEZEL_EDGE)}" stroke-width="10"/>
  <rect x="{_SCREEN[0]}" y="{_SCREEN[1]}" width="{_SCREEN[2] - _SCREEN[0]}"
        height="{_SCREEN[3] - _SCREEN[1]}" rx="40" fill="url(#screen)"/>
  <polygon points="{points}" fill="{_hex(CURSOR)}" stroke="{_hex(CURSOR_EDGE)}"
           stroke-width="14" stroke-linejoin="round"/>
</svg>
"""


# --- install and remove ------------------------------------------------------

def _entry_path(root: Path) -> Path:
    return root / "applications" / f"{ICON_NAME}.desktop"


def _icon_paths(root: Path) -> list[Path]:
    theme = root / "icons" / "hicolor"
    paths = [
        theme / f"{size}x{size}" / "apps" / f"{ICON_NAME}.png" for size in ICON_SIZES
    ]
    paths.append(theme / "scalable" / "apps" / f"{ICON_NAME}.svg")
    return paths


def _resolve_root(root) -> Path:
    return Path(root) if root is not None else DEFAULT_ROOT


def install(root=None, command: list[str] | None = None) -> list[Path]:
    """Write the entry and every icon size. Returns the paths written."""
    root = _resolve_root(root)
    argv = list(command) if command is not None else default_command()

    entry = _entry_path(root)
    entry.parent.mkdir(parents=True, exist_ok=True)
    entry.write_text(desktop_entry(argv), encoding="utf-8")
    os.chmod(entry, 0o644)

    written = [entry]
    for path in _icon_paths(root):
        path.parent.mkdir(parents=True, exist_ok=True)
        if path.suffix == ".svg":
            path.write_text(icon_svg(), encoding="utf-8")
        else:
            size = int(path.parent.parent.name.split("x")[0])
            icon_image(size).save(path)
        written.append(path)
    return written


def uninstall(root=None) -> list[Path]:
    """Remove only the files install() writes. Returns what was removed."""
    root = _resolve_root(root)
    removed = []
    for path in [_entry_path(root), *_icon_paths(root)]:
        if path.exists():
            path.unlink()
            removed.append(path)
    return removed


# --- command line ------------------------------------------------------------

def _run(tool: str, *arguments: str) -> str | None:
    found = shutil.which(tool)
    if found is None:
        return None
    result = subprocess.run(
        [found, *arguments], capture_output=True, text=True, check=False
    )
    return (result.stdout + result.stderr).strip() or "ok"


def _refresh(root: Path) -> None:
    for label, output in (
        ("desktop database", _run("update-desktop-database", str(root / "applications"))),
        ("icon cache", _run("gtk-update-icon-cache", "-f", "-t",
                            str(root / "icons" / "hicolor"))),
    ):
        print(f"  {label:17}: {output or 'tool not installed, skipped'}")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Install a desktop launcher and icon for this VNC client."
    )
    parser.add_argument(
        "--uninstall", action="store_true", help="remove the launcher and icons"
    )
    parser.add_argument(
        "--prefix",
        metavar="DIR",
        help="data directory (default: $XDG_DATA_HOME, else ~/.local/share)",
    )
    args = parser.parse_args(argv)
    root = _resolve_root(args.prefix)

    if args.uninstall:
        removed = uninstall(root)
        print(f"Removed {len(removed)} file(s) from {root}")
        _refresh(root)
        return 0

    written = install(root)
    entry = written[0]
    print(f"Installed {APP_NAME} launcher")
    print(f"  entry            : {entry}")
    print(f"  icons            : {len(written) - 1} under {root / 'icons' / 'hicolor'}")
    print(f"  command          : {' '.join(default_command())}")
    validation = _run("desktop-file-validate", str(entry))
    print(f"  validation       : {validation or 'validator not installed, skipped'}")
    _refresh(root)
    return 0


if __name__ == "__main__":
    sys.exit(main())
