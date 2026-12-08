"""Dispatching server-to-server messages (RFC 6143 7.6).

asyncvnc maps type 2 to a clipboard update and type 3 to a bell, which is the
wrong way round: 2 is Bell with no payload at all, 3 is ServerCutText with a
length and text. Reading a bell as a clipboard message swallows seven bytes
plus a bogus length from whatever followed, and the stream never recovers.
"""
import asyncio
import struct

import pytest

from session import ServerMessage, Session


class FakeWriter:
    def __init__(self):
        self.buf = bytearray()

    def write(self, data):
        self.buf.extend(data)

    async def drain(self):
        pass


class FakeVideo:
    def __init__(self):
        self.rectangles = 0

    async def read(self):
        self.rectangles += 1


def make(data):
    reader = asyncio.StreamReader()
    reader.feed_data(data)
    reader.feed_eof()
    return Session(reader, FakeWriter(), FakeVideo())


def framebuffer_update(rectangles=1):
    return bytes([0, 0]) + struct.pack(">H", rectangles)


def bell():
    return bytes([2])


def cut_text(text=b"hello"):
    return bytes([3, 0, 0, 0]) + struct.pack(">I", len(text)) + text


def colour_map(count=2):
    return bytes([1, 0]) + struct.pack(">HH", 0, count) + bytes(6 * count)


async def test_a_framebuffer_update_reads_each_rectangle():
    session = make(framebuffer_update(rectangles=3))
    assert await session.read() is ServerMessage.FRAMEBUFFER_UPDATE
    assert session.video.rectangles == 3


async def test_a_bell_has_no_payload():
    session = make(bell())
    assert await session.read() is ServerMessage.BELL


async def test_cut_text_is_captured():
    session = make(cut_text(b"from the remote"))
    assert await session.read() is ServerMessage.CUT_TEXT
    assert session.clipboard == "from the remote"


async def test_a_colour_map_is_skipped_over():
    # We always ask for true colour, so a colour map is not useful — but its
    # bytes still have to be consumed or the stream desyncs.
    session = make(colour_map(count=4))
    assert await session.read() is ServerMessage.SET_COLOUR_MAP


@pytest.mark.parametrize(
    "interruption, name",
    [(bell(), "bell"), (cut_text(), "cut text"), (colour_map(), "colour map")],
)
async def test_the_stream_survives_a_message_between_updates(interruption, name):
    """The regression that matters: whatever comes in between, the next
    framebuffer update must still parse."""
    session = make(framebuffer_update(1) + interruption + framebuffer_update(2))
    assert await session.read() is ServerMessage.FRAMEBUFFER_UPDATE
    await session.read()
    assert await session.read() is ServerMessage.FRAMEBUFFER_UPDATE, name
    assert session.video.rectangles == 3


async def test_an_unknown_message_type_is_named_in_the_error():
    session = make(bytes([9]))
    with pytest.raises(ValueError, match="9"):
        await session.read()


async def test_drain_and_writer_are_exposed_for_input():
    session = make(b"")
    session.writer.write(b"\x04ab")
    await session.drain()
    assert bytes(session.writer.buf) == b"\x04ab"


# --- sending our clipboard to the server -------------------------------------

async def test_cut_text_is_sent_as_client_message_six():
    session = make(b"")
    session.send_cut_text("hello")
    sent = bytes(session.writer.buf)
    # RFC 6143 7.5.6: type 6, three padding bytes, u32 length, latin-1 text.
    assert sent[0] == 6
    assert sent[1:4] == b"\x00\x00\x00"
    assert struct.unpack(">I", sent[4:8])[0] == 5
    assert sent[8:] == b"hello"


async def test_sent_text_is_latin1_with_replacements():
    session = make(b"")
    session.send_cut_text("café")
    sent = bytes(session.writer.buf)
    assert struct.unpack(">I", sent[4:8])[0] == len(sent) - 8
    assert sent[8:].decode("latin-1") == "café"


async def test_text_outside_latin1_does_not_raise():
    session = make(b"")
    session.send_cut_text("你好")
    assert bytes(session.writer.buf)[0] == 6


async def test_poll_gives_up_on_silence_without_consuming_anything():
    """Used before a colour-depth switch, where a server that merged our
    requests has nothing more to send. Giving up must leave the stream intact,
    so a message arriving afterwards still reads whole."""
    reader = asyncio.StreamReader()
    session = Session(reader, FakeWriter(), FakeVideo())
    assert await session.poll(0.05) is None

    reader.feed_data(cut_text(b"late"))
    assert await session.poll(0.05) is ServerMessage.CUT_TEXT
    assert session.clipboard == "late"


async def test_poll_reads_a_message_that_is_already_waiting():
    session = make(framebuffer_update(rectangles=2))
    assert await session.poll(0.05) is ServerMessage.FRAMEBUFFER_UPDATE
    assert session.video.rectangles == 2


async def test_read_unless_gives_way_to_the_event_without_consuming_anything():
    """A refresh has to reach the socket owner while it waits on a server that
    has nothing to say. Giving way before a message starts must leave the
    stream intact, so a message arriving afterwards still reads whole."""
    reader = asyncio.StreamReader()
    session = Session(reader, FakeWriter(), FakeVideo())
    wake = asyncio.Event()
    asyncio.get_running_loop().call_later(0.02, wake.set)
    assert await asyncio.wait_for(session.read_unless(wake), 1) is None

    reader.feed_data(cut_text(b"late"))
    assert await session.read_unless(asyncio.Event()) is ServerMessage.CUT_TEXT
    assert session.clipboard == "late"


async def test_read_unless_prefers_a_message_that_is_already_waiting():
    session = make(framebuffer_update(rectangles=2))
    wake = asyncio.Event()
    wake.set()
    assert await session.read_unless(wake) is ServerMessage.FRAMEBUFFER_UPDATE
    assert session.video.rectangles == 2
