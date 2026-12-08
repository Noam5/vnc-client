"""A scripted in-memory RFB server, injected via asyncvnc's `opener` hook.

The handshake is strictly sequential and the client never waits on its own
writes, so the whole server side can be queued up front.
"""
import asyncio
import struct

# 32bpp, depth 24, little-endian, true colour, 8-bit channels shifted for BGRA.
# This is what asyncvnc recognises as mode 'bgra' (see its video_modes table).
PIXEL_FORMAT_BGRA = b"\x20\x18\x00\x01\x00\xff\x00\xff\x00\xff\x10\x08\x00" + b"\x00\x00\x00"

AUTH_NONE, AUTH_VNC = 1, 2
RESULT_OK, RESULT_FAILED = 0, 1


class FakeWriter:
    """Captures everything the client sends."""

    def __init__(self) -> None:
        self.buf = bytearray()
        self.closed = False

    def write(self, data: bytes) -> None:
        self.buf.extend(data)

    async def drain(self) -> None:
        pass

    def close(self) -> None:
        self.closed = True

    async def wait_closed(self) -> None:
        pass


def server_init(width: int, height: int, name: str) -> bytes:
    encoded = name.encode()
    return (
        struct.pack(">HH", width, height)
        + PIXEL_FORMAT_BGRA
        + struct.pack(">I", len(encoded))
        + encoded
    )


def raw_rect(x: int, y: int, width: int, height: int, pixels: bytes) -> bytes:
    """A FramebufferUpdate carrying one Raw-encoded rectangle."""
    return (
        b"\x00\x00"                                   # message type 0, padding
        + struct.pack(">H", 1)                        # one rectangle
        + struct.pack(">HHHHI", x, y, width, height, 0)
        + pixels
    )


def script(
    *,
    version: bytes = b"RFB 003.008\n",
    auth_types: bytes = bytes([AUTH_VNC]),
    challenge: bytes = bytes(range(16)),
    auth_result: int = RESULT_OK,
    init: bytes | None = None,
    trailing: bytes = b"",
) -> bytes:
    """Assemble the server's side of a session."""
    if init is None:
        init = server_init(4, 2, "test-desktop")
    out = version + bytes([len(auth_types)]) + auth_types
    if AUTH_VNC in auth_types:
        out += challenge
    out += struct.pack(">I", auth_result)
    if auth_result == RESULT_OK:
        out += init + trailing
    return out


def opener_for(data: bytes):
    """An asyncvnc-compatible opener replaying `data` as the server."""
    writer = FakeWriter()

    async def opener(host, port):
        reader = asyncio.StreamReader()
        reader.feed_data(data)
        reader.feed_eof()
        return reader, writer

    opener.writer = writer
    return opener


VENCRYPT = 19
PLAIN, TLS_NONE, TLS_VNC, X509_NONE, X509_VNC = 256, 257, 258, 260, 261


def vencrypt_script(
    *,
    version: tuple[int, int] = (0, 2),
    version_ack: int = 0,
    subtypes=(X509_VNC,),
    subtype_ack: int = 1,
) -> bytes:
    """A server offering only VeNCrypt, up to just before the TLS handshake.

    Everything past that point needs a real TLS transport, so the in-memory
    tests stop here and the TLS path is covered end-to-end instead.
    """
    return (
        b"RFB 003.008\n"
        + bytes([1, VENCRYPT])
        + bytes(version)
        + bytes([version_ack])
        + bytes([len(subtypes)])
        + b"".join(struct.pack(">I", kind) for kind in subtypes)
        + bytes([subtype_ack])
    )


def refused_script(reason: str) -> bytes:
    """A server that offers no security types and explains why."""
    encoded = reason.encode()
    return b"RFB 003.008\n" + bytes([0]) + struct.pack(">I", len(encoded)) + encoded
