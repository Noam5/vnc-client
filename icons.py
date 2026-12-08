"""Toolbar icons, drawn from primitives.

pygame has no icon set and a system icon font cannot be counted on, so each
icon is a few rectangles and circles in a unit box. They are drawn at several
times their final size and smoothscaled down, which is the only antialiasing
available: pygame's thick lines and arcs are not antialiased at all, and a
thick arc is drawn with holes in it.
"""

from __future__ import annotations

import colorsys
import math

import pygame

SUPERSAMPLE = 4
DISCONNECT_RED = (226, 110, 100)

_cache: dict[tuple, pygame.Surface] = {}


def colours_icon(bits: int) -> str:
    """Name of the colour icon for a depth: a finer grid means more colours."""
    return f"colours-{bits}"


def screen_icon(screen: str) -> str:
    """Name of the screen icon for a choice: the streamed monitor is filled."""
    known = screen in ("single", "left", "right")
    return f"screens-{screen if known else 'custom'}"


def render(name: str, size: int, colour) -> pygame.Surface:
    """A transparent `size`-square surface with the named icon on it."""
    key = (name, size, tuple(colour))
    if key not in _cache:
        big = pygame.Surface((size * SUPERSAMPLE,) * 2, pygame.SRCALPHA)
        _PAINTERS[name.split("-")[0]](_Pen(big, colour), name)
        _cache[key] = pygame.transform.smoothscale(big, (size, size))
    return _cache[key]


def draw(surface, name: str, rect, colour) -> None:
    """Draw the named icon centred in `rect`, as large as its shorter side."""
    rect = pygame.Rect(rect)
    icon = render(name, min(rect.width, rect.height), colour)
    surface.blit(icon, icon.get_rect(center=rect.center))


class _Pen:
    """Draws in unit coordinates, (0, 0) top left to (1, 1) bottom right."""

    STROKE = 0.1

    def __init__(self, surface, colour) -> None:
        self.surface = surface
        self.colour = colour
        self.s = surface.get_width()

    def _px(self, v: float) -> int:
        return round(v * self.s)

    def box(self, x0, y0, x1, y1, colour=None, radius=0.0) -> None:
        pygame.draw.rect(
            self.surface, colour or self.colour,
            pygame.Rect(self._px(x0), self._px(y0),
                        self._px(x1) - self._px(x0), self._px(y1) - self._px(y0)),
            border_radius=self._px(radius),
        )

    def outline(self, x0, y0, x1, y1, radius=0.0) -> None:
        pygame.draw.rect(
            self.surface, self.colour,
            pygame.Rect(self._px(x0), self._px(y0),
                        self._px(x1) - self._px(x0), self._px(y1) - self._px(y0)),
            self._px(self.STROKE), border_radius=self._px(radius),
        )

    def dot(self, x, y, r) -> None:
        pygame.draw.circle(self.surface, self.colour, (self._px(x), self._px(y)), self._px(r))

    def line(self, x0, y0, x1, y1) -> None:
        """A round-capped stroke, as a run of overlapping dots."""
        steps = max(1, int(math.hypot(x1 - x0, y1 - y0) * self.s))
        for i in range(steps + 1):
            t = i / steps
            self.dot(x0 + (x1 - x0) * t, y0 + (y1 - y0) * t, self.STROKE / 2)

    def polygon(self, points) -> None:
        pygame.draw.polygon(
            self.surface, self.colour, [(self._px(x), self._px(y)) for x, y in points]
        )

    def arc(self, cx, cy, r, start_deg, end_deg) -> None:
        """A round-capped arc, counter-clockwise from start to end, 0° = east."""
        steps = max(1, int(abs(end_deg - start_deg) / 360 * 2 * math.pi * r * self.s))
        for i in range(steps + 1):
            a = math.radians(start_deg + (end_deg - start_deg) * i / steps)
            self.dot(cx + r * math.cos(a), cy - r * math.sin(a), self.STROKE / 2)


def _corners(pen: _Pen, inward: bool) -> None:
    """Four L-shaped brackets, at the corners or pulled in towards the centre."""
    lo, hi, arm, w = 0.1, 0.9, 0.3, _Pen.STROKE
    for sx in (0, 1):
        for sy in (0, 1):
            # The bracket's elbow, then which way its arms run from there.
            if inward:
                # Elbows kept well apart, or the four brackets read as a plus.
                ex, ey = (0.36 if sx == 0 else 0.64), (0.36 if sy == 0 else 0.64)
                dx, dy = (-1 if sx == 0 else 1), (-1 if sy == 0 else 1)
            else:
                ex, ey = (lo if sx == 0 else hi), (lo if sy == 0 else hi)
                dx, dy = (1 if sx == 0 else -1), (1 if sy == 0 else -1)
            # Arms as rectangles, which keeps them crisp and square-ended.
            reach = 0.24 if inward else arm
            x_end = ex + dx * reach
            y_end = ey + dy * reach
            pen.box(min(ex, x_end) - w / 2, ey - w / 2, max(ex, x_end) + w / 2, ey + w / 2)
            pen.box(ex - w / 2, min(ey, y_end) - w / 2, ex + w / 2, max(ey, y_end) + w / 2)


def _fullscreen(pen: _Pen, name: str) -> None:
    _corners(pen, inward=False)


def _windowed(pen: _Pen, name: str) -> None:
    _corners(pen, inward=True)


def _keyboard(pen: _Pen, name: str) -> None:
    pen.outline(0.02, 0.16, 0.98, 0.84, radius=0.1)
    # Few, large keys: at toolbar size any more blur into a grey smear.
    key = 0.13
    for y in (0.29, 0.47):
        for x in (0.17, 0.36, 0.55, 0.74):
            pen.box(x, y, x + 0.1, y + key)
    pen.box(0.28, 0.65, 0.72, 0.65 + 0.1)


def _colours(pen: _Pen, name: str) -> None:
    bits = int(name.split("-")[1])
    cells = {32: 4, 16: 3}.get(bits, 2)
    lo, hi = 0.08, 0.92
    step = (hi - lo) / cells
    for row in range(cells):
        for col in range(cells):
            hue = (row * cells + col) / (cells * cells)
            r, g, b = colorsys.hsv_to_rgb(hue, 0.6, 0.92)
            x = lo + col * step
            y = lo + row * step
            pen.box(x, y, x + step, y + step, colour=(int(r * 255), int(g * 255), int(b * 255)))
    pen.outline(lo, lo, hi, hi)


def _monitor(pen: _Pen, x0: float, x1: float, streamed: bool) -> None:
    pen.outline(x0, 0.12, x1, 0.68, radius=0.05)
    if streamed:
        pen.box(x0, 0.12, x1, 0.68, radius=0.05)
    mid = (x0 + x1) / 2
    pen.box(mid - 0.05, 0.68, mid + 0.05, 0.82)
    pen.box(mid - 0.16, 0.8, mid + 0.16, 0.9)


def _screens(pen: _Pen, name: str) -> None:
    # One monitor, or two side by side with the streamed one filled in; an
    # exact geometry fills neither, since it need not be either of them.
    choice = name.split("-", 1)[1]
    if choice == "single":
        _monitor(pen, 0.06, 0.94, streamed=False)
        return
    _monitor(pen, 0.0, 0.46, streamed=choice == "left")
    _monitor(pen, 0.54, 1.0, streamed=choice == "right")


def _paste(pen: _Pen, name: str) -> None:
    pen.outline(0.16, 0.12, 0.84, 0.96, radius=0.08)
    pen.box(0.34, 0.02, 0.66, 0.24, radius=0.05)
    for y in (0.46, 0.62, 0.78):
        pen.box(0.32, y - 0.04, 0.68 if y < 0.7 else 0.56, y + 0.04)


def _refresh(pen: _Pen, name: str) -> None:
    # A ring with a gap at the top right, and an arrowhead at one end of it
    # pointing into the gap.
    cx, cy, r, end = 0.5, 0.5, 0.36, 330
    pen.arc(cx, cy, r, 60, end)
    a = math.radians(end)
    x, y = cx + r * math.cos(a), cy - r * math.sin(a)
    # Counter-clockwise tangent at the end, in screen coordinates.
    dx, dy = -math.sin(a), -math.cos(a)
    head = 0.17
    pen.polygon([
        (x + dx * head, y + dy * head),
        (x - dy * head, y + dx * head),
        (x + dy * head, y - dx * head),
    ])


def _disconnect(pen: _Pen, name: str) -> None:
    # The power symbol: a ring broken at the top, with a bar through the gap.
    pen.arc(0.5, 0.55, 0.37, 120, 420)
    pen.line(0.5, 0.06, 0.5, 0.48)


_PAINTERS = {
    "fullscreen": _fullscreen,
    "windowed": _windowed,
    "keyboard": _keyboard,
    "colours": _colours,
    "screens": _screens,
    "refresh": _refresh,
    "paste": _paste,
    "disconnect": _disconnect,
}
