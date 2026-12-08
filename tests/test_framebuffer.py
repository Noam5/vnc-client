"""Framebuffer setup and rectangle decoding, including CopyRect."""
import asyncio
import struct
import zlib

import numpy as np
import pytest

from framebuffer import COPY_RECT, RAW, ZLIB, Framebuffer, PixelFormat

RED = (255, 0, 0, 255)
BLUE = (0, 0, 255, 255)


class FakeWriter:
    def __init__(self):
        self.buf = bytearray()

    def write(self, data):
        self.buf.extend(data)

    async def drain(self):
        pass


def server_init(width, height, name=b"remote"):
    return (
        struct.pack(">HH", width, height)
        + PixelFormat.for_bits(32).to_bytes()
        + struct.pack(">I", len(name))
        + name
    )


def raw_pixels(fmt, colours):
    values = np.zeros(len(colours), dtype=np.uint32)
    for index, (r, g, b) in enumerate(colours):
        values[index] = (
            ((r * fmt.red_max + 127) // 255 << fmt.red_shift)
            | ((g * fmt.green_max + 127) // 255 << fmt.green_shift)
            | ((b * fmt.blue_max + 127) // 255 << fmt.blue_shift)
        )
    return values.astype(fmt.dtype).tobytes()


def offered_encodings(sent):
    """The encodings from the SetEncodings message, which follows at byte 21."""
    count = struct.unpack(">H", sent[23:25])[0]
    return [struct.unpack(">i", sent[25 + 4 * i : 29 + 4 * i])[0] for i in range(count)]


def rect(x, y, width, height, encoding, body):
    return struct.pack(">HHHHi", x, y, width, height, encoding) + body


async def make(width=4, height=2, bits=32, trailing=b""):
    reader = asyncio.StreamReader()
    reader.feed_data(server_init(width, height) + trailing)
    reader.feed_eof()
    writer = FakeWriter()
    buffer = await Framebuffer.create(reader, writer, bits=bits)
    return buffer, writer


# --- setup -------------------------------------------------------------------

async def test_creation_reads_the_server_geometry_and_name():
    buffer, _ = await make(width=800, height=600)
    assert (buffer.width, buffer.height) == (800, 600)
    assert buffer.name == "remote"


async def test_creation_sends_client_init_then_our_format_and_encodings():
    buffer, writer = await make(bits=16)
    sent = bytes(writer.buf)
    # ClientInit is 1 byte, then SetPixelFormat is type + 3 padding + 16.
    assert sent[0] == 1, "ClientInit, shared"
    assert sent[1] == 0, "SetPixelFormat message type"
    assert sent[5:21] == PixelFormat.for_bits(16).to_bytes()
    assert sent[21] == 2, "SetEncodings message type"
    assert offered_encodings(sent) == [ZLIB, COPY_RECT, RAW]


async def test_copyrect_is_advertised_so_drags_do_not_resend_pixels():
    _, writer = await make()
    assert COPY_RECT in offered_encodings(bytes(writer.buf))


async def test_the_mode_is_reported_for_the_connection_message():
    buffer, _ = await make(bits=8)
    assert "8bpp" in buffer.mode


# --- update requests ---------------------------------------------------------

async def test_the_first_request_asks_for_the_whole_screen_then_goes_incremental():
    buffer, writer = await make(width=4, height=2, trailing=rect(
        0, 0, 4, 2, RAW, raw_pixels(PixelFormat.for_bits(32), [(0, 0, 0)] * 8)))
    base = len(writer.buf)
    buffer.refresh()
    first = bytes(writer.buf[base:])
    await buffer.read()
    base = len(writer.buf)
    buffer.refresh()
    second = bytes(writer.buf[base:])
    assert first[:2] == b"\x03\x00"
    assert second[:2] == b"\x03\x01"


async def test_a_full_refresh_asks_for_the_whole_screen_even_with_a_frame():
    """Some servers miss a change and never send it; asking non-incrementally
    is the only way to make them send every pixel again."""
    buffer, writer = await make(width=4, height=2, trailing=rect(
        0, 0, 4, 2, RAW, raw_pixels(PixelFormat.for_bits(32), [(0, 0, 0)] * 8)))
    buffer.refresh()
    await buffer.read()
    base = len(writer.buf)
    buffer.refresh(full=True)
    assert bytes(writer.buf[base:])[:2] == b"\x03\x00"


async def test_the_request_covers_the_full_framebuffer():
    buffer, writer = await make(width=800, height=600)
    base = len(writer.buf)
    buffer.refresh()
    _, _, x, y, w, h = struct.unpack(">BBHHHH", bytes(writer.buf[base:]))
    assert (x, y, w, h) == (0, 0, 800, 600)


# --- decoding rectangles -----------------------------------------------------

async def test_a_raw_rectangle_lands_in_the_buffer():
    fmt = PixelFormat.for_bits(32)
    body = raw_pixels(fmt, [(255, 0, 0), (0, 0, 255)])
    buffer, _ = await make(width=2, height=1, trailing=rect(0, 0, 2, 1, RAW, body))
    await buffer.read()
    out = buffer.as_rgba()
    assert tuple(out[0, 0]) == RED
    assert tuple(out[0, 1]) == BLUE


async def test_a_raw_rectangle_decodes_at_a_lower_depth():
    fmt = PixelFormat.for_bits(16)
    body = raw_pixels(fmt, [(255, 0, 0), (0, 0, 255)])
    buffer, _ = await make(width=2, height=1, bits=16,
                           trailing=rect(0, 0, 2, 1, RAW, body))
    await buffer.read()
    out = buffer.as_rgba()
    assert tuple(out[0, 0]) == RED
    assert tuple(out[0, 1]) == BLUE


async def test_a_zlib_rectangle_is_inflated():
    fmt = PixelFormat.for_bits(32)
    payload = zlib.compress(raw_pixels(fmt, [(255, 0, 0), (0, 0, 255)]))
    body = struct.pack(">I", len(payload)) + payload
    buffer, _ = await make(width=2, height=1, trailing=rect(0, 0, 2, 1, ZLIB, body))
    await buffer.read()
    assert tuple(buffer.as_rgba()[0, 0]) == RED


async def test_a_copyrect_moves_pixels_already_on_screen():
    # The whole point: a window drag costs 4 bytes, not a screenful.
    fmt = PixelFormat.for_bits(32)
    first = rect(0, 0, 2, 1, RAW, raw_pixels(fmt, [(255, 0, 0), (0, 0, 255)]))
    copy = rect(0, 1, 2, 1, COPY_RECT, struct.pack(">HH", 0, 0))
    buffer, _ = await make(width=2, height=2, trailing=first + copy)
    await buffer.read()
    await buffer.read()
    out = buffer.as_rgba()
    assert tuple(out[1, 0]) == RED
    assert tuple(out[1, 1]) == BLUE


async def test_a_copyrect_with_overlapping_source_and_destination_is_not_smeared():
    fmt = PixelFormat.for_bits(32)
    first = rect(0, 0, 4, 1, RAW, raw_pixels(
        fmt, [(255, 0, 0), (0, 255, 0), (0, 0, 255), (255, 255, 255)]))
    # Shift the row one pixel right, overlapping itself.
    copy = rect(1, 0, 3, 1, COPY_RECT, struct.pack(">HH", 0, 0))
    buffer, _ = await make(width=4, height=1, trailing=first + copy)
    await buffer.read()
    await buffer.read()
    out = buffer.as_rgba()
    assert tuple(out[0, 1]) == RED
    assert tuple(out[0, 2]) == (0, 255, 0, 255)
    assert tuple(out[0, 3]) == BLUE


async def test_a_copyrect_before_any_pixels_arrive_is_ignored():
    copy = rect(0, 0, 2, 1, COPY_RECT, struct.pack(">HH", 0, 0))
    buffer, _ = await make(width=2, height=2, trailing=copy)
    await buffer.read()          # must not raise
    assert buffer.as_rgba().shape == (2, 2, 4)


async def test_an_encoding_we_cannot_decode_is_named_in_the_error():
    body = b""
    buffer, _ = await make(width=2, height=1, trailing=rect(0, 0, 2, 1, 7, body))
    with pytest.raises(ValueError, match="7"):
        await buffer.read()


# --- completeness ------------------------------------------------------------

async def test_the_frame_is_incomplete_until_every_pixel_has_arrived():
    fmt = PixelFormat.for_bits(32)
    half = rect(0, 0, 2, 1, RAW, raw_pixels(fmt, [(1, 2, 3)] * 2))
    rest = rect(0, 1, 2, 1, RAW, raw_pixels(fmt, [(4, 5, 6)] * 2))
    buffer, _ = await make(width=2, height=2, trailing=half + rest)
    assert buffer.is_complete() is False
    await buffer.read()
    assert buffer.is_complete() is False
    await buffer.read()
    assert buffer.is_complete() is True


async def test_an_untouched_framebuffer_reads_as_black():
    buffer, _ = await make(width=3, height=2)
    out = buffer.as_rgba()
    assert out.shape == (2, 3, 4)
    assert (out[:, :, :3] == 0).all()


# --- switching colour depth mid-session -------------------------------------

async def test_switching_format_tells_the_server_and_changes_the_mode():
    buffer, writer = await make(width=4, height=2, bits=32)
    base = len(writer.buf)
    buffer.set_format(8)
    sent = bytes(writer.buf[base:])
    assert sent[0] == 0, "SetPixelFormat message type"
    assert sent[4:20] == PixelFormat.for_bits(8).to_bytes()
    assert "8bpp" in buffer.mode


async def test_switching_format_forces_a_fresh_full_frame():
    """Everything on screen was encoded in the old format, so the buffer has
    to be dropped or the next incremental update would paint into stale
    pixels."""
    fmt = PixelFormat.for_bits(32)
    body = raw_pixels(fmt, [(255, 0, 0)] * 8)
    buffer, writer = await make(width=4, height=2, trailing=rect(0, 0, 4, 2, RAW, body))
    await buffer.read()
    assert buffer.is_complete() is True

    buffer.set_format(16)
    assert buffer.is_complete() is False, "the old pixels are no longer valid"
    base = len(writer.buf)
    buffer.refresh()
    assert bytes(writer.buf[base:])[:2] == b"\x03\x00", "must be non-incremental"


async def test_after_switching_the_new_format_is_used_to_decode():
    fmt32 = PixelFormat.for_bits(32)
    fmt16 = PixelFormat.for_bits(16)
    first = rect(0, 0, 2, 1, RAW, raw_pixels(fmt32, [(255, 0, 0), (0, 0, 255)]))
    second = rect(0, 0, 2, 1, RAW, raw_pixels(fmt16, [(0, 0, 255), (255, 0, 0)]))
    buffer, _ = await make(width=2, height=1, trailing=first + second)
    await buffer.read()
    assert tuple(buffer.as_rgba()[0, 0]) == RED
    buffer.set_format(16)
    await buffer.read()
    assert tuple(buffer.as_rgba()[0, 0]) == BLUE


async def test_switching_to_the_depth_already_in_use_is_harmless():
    buffer, writer = await make(bits=16)
    base = len(writer.buf)
    buffer.set_format(16)
    assert len(writer.buf) == base, "no need to renegotiate the same format"
