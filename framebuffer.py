"""The framebuffer: what pixel format we ask for, and how we decode updates.

asyncvnc's own video path is hardwired to 32 bits per pixel — it reads
width * height * 4 bytes per rectangle and its format table holds only 32bpp
entries — and it raises on any encoding but Raw and ZLib. Lower colour depths
and CopyRect therefore mean owning the decode, which is what lives here.

Measured on a 1920x1080 frame, zlib'd bytes against 32bpp: 16bpp is 1.5x
smaller on text and 2.4x on photographic content, 8bpp is 2.7x and 12x. The
spread is why the depth is a choice rather than a default.
"""

from __future__ import annotations

import struct
from dataclasses import dataclass

import numpy as np

# Client-to-server message types (RFC 6143 7.5).
SET_PIXEL_FORMAT = 0
SET_ENCODINGS = 2
FRAMEBUFFER_UPDATE_REQUEST = 3

# Encodings, most preferred first. CopyRect earns its place cheaply: dragging
# or scrolling a window becomes "copy that rectangle from there" instead of
# a screenful of pixels.
RAW, COPY_RECT, ZLIB = 0, 1, 6
ENCODINGS = (ZLIB, COPY_RECT, RAW)

_LAYOUTS = {
    # bits: (depth, red_max, green_max, blue_max, red_shift, green_shift, blue_shift)
    32: (24, 255, 255, 255, 16, 8, 0),   # BGRA in memory, little-endian
    16: (16, 31, 63, 31, 11, 5, 0),      # RGB565
    8: (8, 7, 7, 3, 0, 3, 6),            # BGR233, the conventional low colour
}
_DTYPES = {8: np.dtype(np.uint8), 16: np.dtype("<u2"), 32: np.dtype("<u4")}


@dataclass(frozen=True)
class PixelFormat:
    """A true-colour, little-endian pixel layout."""

    bits: int
    depth: int
    red_max: int
    green_max: int
    blue_max: int
    red_shift: int
    green_shift: int
    blue_shift: int

    @classmethod
    def for_bits(cls, bits: int) -> "PixelFormat":
        if bits not in _LAYOUTS:
            supported = ", ".join(str(key) for key in sorted(_LAYOUTS))
            raise ValueError(f"unsupported colour depth {bits}; choose {supported}")
        return cls(bits, *_LAYOUTS[bits])

    @property
    def bytes_per_pixel(self) -> int:
        return self.bits // 8

    @property
    def dtype(self) -> np.dtype:
        return _DTYPES[self.bits]

    def size_for(self, width: int, height: int) -> int:
        """Bytes a Raw rectangle of this size occupies on the wire."""
        return width * height * self.bytes_per_pixel

    def to_bytes(self) -> bytes:
        """The 16-byte PIXEL_FORMAT structure (RFC 6143 7.4)."""
        return struct.pack(
            ">BBBBHHHBBB3x",
            self.bits,
            self.depth,
            0,  # big-endian-flag: little, to match numpy on x86
            1,  # true-colour-flag: no colour map to track
            self.red_max,
            self.green_max,
            self.blue_max,
            self.red_shift,
            self.green_shift,
            self.blue_shift,
        )

    def unpack(self, raw: bytes, width: int, height: int) -> np.ndarray:
        """Decode Raw pixel bytes into an (h, w, 4) RGBA array."""
        values = np.frombuffer(raw, dtype=self.dtype, count=width * height)
        values = values.astype(np.uint32).reshape(height, width)
        out = np.empty((height, width, 4), np.uint8)
        channels = (
            (self.red_shift, self.red_max),
            (self.green_shift, self.green_max),
            (self.blue_shift, self.blue_max),
        )
        for index, (shift, maximum) in enumerate(channels):
            # Scaling by 255/max keeps the endpoints exact, so white stays
            # white at every depth.
            out[:, :, index] = ((values >> shift) & maximum) * 255 // maximum
        out[:, :, 3] = 255
        return out


_NAMES = {32: "32bpp BGRA", 16: "16bpp RGB565", 8: "8bpp BGR233"}

# The depths offered in the interface, full colour first as the default.
DEPTHS = (32, 16, 8)
DEPTH_LABELS = {32: "Full colour", 16: "16-bit", 8: "256 colours"}
DEPTH_SHORT = {32: "full", 16: "16", 8: "256"}


def next_depth(bits: int) -> int:
    """The next depth when cycling through the offered choices."""
    if bits not in DEPTHS:
        return DEPTHS[0]
    return DEPTHS[(DEPTHS.index(bits) + 1) % len(DEPTHS)]


class Framebuffer:
    """The remote screen, and the rectangles that change it.

    Stands in for asyncvnc's Video: same duck-typed surface (``refresh``,
    ``read``, ``as_rgba``, ``is_complete``, ``width``, ``height``, ``name``)
    so its Client can keep dispatching to it, but it dictates the pixel format
    instead of accepting the server's, and it understands CopyRect.
    """

    def __init__(self, reader, writer, name: str, width: int, height: int,
                 pixel_format: PixelFormat) -> None:
        self._reader = reader
        self._writer = writer
        self.name = name
        self.width = width
        self.height = height
        self.format = pixel_format
        self.data: np.ndarray | None = None
        self._painted = np.zeros((height, width), dtype=bool)
        self._inflate = __import__("zlib").decompressobj().decompress

    @classmethod
    async def create(cls, reader, writer, bits: int = 32) -> "Framebuffer":
        """Finish the handshake: ClientInit, ServerInit, then our terms."""
        pixel_format = PixelFormat.for_bits(bits)
        writer.write(b"\x01")  # ClientInit, sharing the desktop

        width, height = struct.unpack(">HH", await reader.readexactly(4))
        await reader.readexactly(16)  # the server's preferred format, which we override
        name_length = int.from_bytes(await reader.readexactly(4), "big")
        name = (await reader.readexactly(name_length)).decode("utf-8", "replace")

        # Always dictate the format rather than adapt to the server's: it is
        # what makes a lower colour depth possible, and it means one decode
        # path instead of one per format a server might offer.
        writer.write(bytes([SET_PIXEL_FORMAT, 0, 0, 0]) + pixel_format.to_bytes())
        writer.write(
            struct.pack(">BBH", SET_ENCODINGS, 0, len(ENCODINGS))
            + b"".join(struct.pack(">i", encoding) for encoding in ENCODINGS)
        )
        return cls(reader, writer, name, width, height, pixel_format)

    @property
    def mode(self) -> str:
        return _NAMES[self.format.bits]

    def set_format(self, bits: int) -> None:
        """Renegotiate the pixel format and force a fresh full frame.

        Everything currently on screen was encoded in the old format, so the
        buffer is dropped: that makes the next request non-incremental, which
        is the only way to get a whole screen back in the new encoding.

        Callers must ensure no updates are still in flight — a rectangle
        carries no marker saying which format encoded it, so an old-format
        update decoded with a new format paints garbage.
        """
        if bits == self.format.bits:
            return
        self.format = PixelFormat.for_bits(bits)
        self._writer.write(
            bytes([SET_PIXEL_FORMAT, 0, 0, 0]) + self.format.to_bytes()
        )
        self.data = None
        self._painted[:] = False

    def refresh(self, full: bool = False) -> None:
        """Ask for an update: the whole screen first, changes only afterwards.

        `full` asks for the whole screen regardless, for a server that has
        missed a change and would otherwise never send it.
        """
        incremental = self.data is not None and not full
        self._writer.write(
            struct.pack(
                ">BBHHHH", FRAMEBUFFER_UPDATE_REQUEST, int(incremental),
                0, 0, self.width, self.height,
            )
        )

    def as_rgba(self) -> np.ndarray:
        if self.data is None:
            return np.zeros((self.height, self.width, 4), np.uint8)
        return self.data

    def is_complete(self) -> bool:
        """True once every pixel has been painted at least once."""
        return bool(self._painted.all())

    async def read(self) -> None:
        """Read and apply exactly one rectangle."""
        x, y, width, height, encoding = struct.unpack(
            ">HHHHi", await self._reader.readexactly(12)
        )
        if encoding == RAW:
            raw = await self._reader.readexactly(self.format.size_for(width, height))
            self._paint(x, y, self.format.unpack(raw, width, height))
        elif encoding == ZLIB:
            length = int.from_bytes(await self._reader.readexactly(4), "big")
            raw = self._inflate(await self._reader.readexactly(length))
            self._paint(x, y, self.format.unpack(raw, width, height))
        elif encoding == COPY_RECT:
            source_x, source_y = struct.unpack(
                ">HH", await self._reader.readexactly(4)
            )
            self._copy(x, y, width, height, source_x, source_y)
        else:
            raise ValueError(
                f"server sent framebuffer encoding {encoding}, which this "
                f"client cannot decode"
            )

    def _ensure(self) -> None:
        if self.data is None:
            self.data = np.zeros((self.height, self.width, 4), np.uint8)
            self.data[:, :, 3] = 255

    def _paint(self, x: int, y: int, pixels: np.ndarray) -> None:
        self._ensure()
        height, width = pixels.shape[:2]
        self.data[y : y + height, x : x + width] = pixels
        self._painted[y : y + height, x : x + width] = True

    def _copy(self, x: int, y: int, width: int, height: int,
              source_x: int, source_y: int) -> None:
        if self.data is None:
            # Nothing on screen to copy from yet; the server will resend.
            return
        # Copy out first: source and destination often overlap, as when a
        # window is dragged a few pixels.
        region = self.data[source_y : source_y + height,
                           source_x : source_x + width].copy()
        self.data[y : y + region.shape[0], x : x + region.shape[1]] = region
        self._painted[y : y + region.shape[0], x : x + region.shape[1]] = True
