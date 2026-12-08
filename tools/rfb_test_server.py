"""A minimal RFB 3.8 server serving a synthetic animated desktop.

Exists so the client can be exercised without a remote machine. Speaks Raw
encoding, and either plain VNC Authentication or VeNCrypt X509Vnc (TLS with a
self-signed certificate, then the VNC password inside the tunnel). Records the
client-to-server messages it receives so tests can assert on them.
"""
import asyncio
import contextlib
import zlib
import datetime
import hashlib
import ssl
import struct
import tempfile
from pathlib import Path

import numpy as np

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import rsa
from cryptography.hazmat.primitives.ciphers import Cipher, modes
from cryptography.x509.oid import NameOID

try:
    from cryptography.hazmat.decrepit.ciphers.algorithms import TripleDES
except ImportError:  # pragma: no cover
    from cryptography.hazmat.primitives.ciphers.algorithms import TripleDES

WIDTH, HEIGHT = 320, 240
PIXEL_FORMAT_BGRA = b"\x20\x18\x00\x01\x00\xff\x00\xff\x00\xff\x10\x08\x00" + b"\x00\x00\x00"
CHALLENGE = bytes(range(16))
VENCRYPT, X509_VNC = 19, 261

# Client-to-server message lengths after the type byte.
FIXED_LEN = {0: 19, 3: 9, 4: 7, 5: 5}
LABELS = {0: "SetPixelFormat", 3: "FramebufferUpdateRequest",
          4: "KeyEvent", 5: "PointerEvent"}

# Live connection handlers. asyncio.start_server spawns these as independent
# tasks, so cancelling the listener leaves them alive; if the loop closes with
# one still mid-read its socket is never closed, and the ResourceWarning that
# follows lands on whichever test happens to be running when it is collected.
_CONNECTIONS: set = set()


async def close_connections() -> None:
    """Finish every live handler, so no socket outlives the event loop."""
    for task in list(_CONNECTIONS):
        task.cancel()
    for task in list(_CONNECTIONS):
        with contextlib.suppress(BaseException):
            await task
    _CONNECTIONS.clear()


def des_response(password: str, challenge: bytes) -> bytes:
    key = password.encode("latin-1")[:8].ljust(8, b"\x00")
    key = bytes(int(f"{byte:08b}"[::-1], 2) for byte in key)
    enc = Cipher(TripleDES(key), modes.ECB()).encryptor()
    return enc.update(challenge) + enc.finalize()


class Certificate:
    """A throwaway self-signed certificate on disk, with its fingerprint."""

    def __init__(self, common_name: str = "test-vnc-server") -> None:
        key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, common_name)])
        now = datetime.datetime.now(datetime.timezone.utc)
        cert = (
            x509.CertificateBuilder()
            .subject_name(name)
            .issuer_name(name)
            .public_key(key.public_key())
            .serial_number(x509.random_serial_number())
            .not_valid_before(now - datetime.timedelta(days=1))
            .not_valid_after(now + datetime.timedelta(days=365))
            .sign(key, hashes.SHA256())
        )
        self._dir = tempfile.TemporaryDirectory()
        root = Path(self._dir.name)
        self.cert_file = root / "cert.pem"
        self.key_file = root / "key.pem"
        self.der = cert.public_bytes(serialization.Encoding.DER)
        self.common_name = common_name
        der = self.der
        self.cert_file.write_bytes(cert.public_bytes(serialization.Encoding.PEM))
        self.key_file.write_bytes(
            key.private_bytes(
                serialization.Encoding.PEM,
                serialization.PrivateFormat.TraditionalOpenSSL,
                serialization.NoEncryption(),
            )
        )
        self.fingerprint = hashlib.sha256(der).hexdigest()

    def context(self) -> ssl.SSLContext:
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(str(self.cert_file), str(self.key_file))
        return context

    def cleanup(self) -> None:
        self._dir.cleanup()


DEFAULT_FORMAT = {
    "bits": 32, "red_max": 255, "green_max": 255, "blue_max": 255,
    "red_shift": 16, "green_shift": 8, "blue_shift": 0,
}
_DTYPES = {8: np.uint8, 16: np.dtype("<u2"), 32: np.dtype("<u4")}


def parse_pixel_format(body: bytes) -> dict:
    """Read the 16-byte PIXEL_FORMAT a client asked for."""
    (bits, _depth, big_endian, _true_colour, red_max, green_max, blue_max,
     red_shift, green_shift, blue_shift) = struct.unpack(">BBBBHHHBBB", body[:13])
    assert not big_endian, "this test server only speaks little-endian"
    return {
        "bits": bits, "red_max": red_max, "green_max": green_max,
        "blue_max": blue_max, "red_shift": red_shift,
        "green_shift": green_shift, "blue_shift": blue_shift,
    }


def frame_rgb(tick: int) -> np.ndarray:
    """Red left half, blue right half, green block that moves down the screen."""
    img = np.zeros((HEIGHT, WIDTH, 3), np.uint8)
    img[:, : WIDTH // 2] = (255, 0, 0)
    img[:, WIDTH // 2 :] = (0, 0, 255)
    block_y = 40 + (tick * 7) % 120
    img[block_y : block_y + 40, 100:220] = (0, 255, 0)
    return img


def pack(rgb: np.ndarray, fmt: dict) -> bytes:
    """Encode an RGB array into the client's requested pixel format."""
    def narrow(channel, maximum):
        return (channel.astype(np.uint32) * maximum + 127) // 255

    values = (
        (narrow(rgb[:, :, 0], fmt["red_max"]) << fmt["red_shift"])
        | (narrow(rgb[:, :, 1], fmt["green_max"]) << fmt["green_shift"])
        | (narrow(rgb[:, :, 2], fmt["blue_max"]) << fmt["blue_shift"])
    )
    return values.astype(_DTYPES[fmt["bits"]]).tobytes()


def update_message(pixels: bytes) -> bytes:
    """One full-screen Raw rectangle."""
    return (
        b"\x00\x00"
        + struct.pack(">H", 1)
        + struct.pack(">HHHHi", 0, 0, WIDTH, HEIGHT, 0)
        + pixels
    )


def zlib_update_message(rgb, fmt, compressor) -> bytes:
    """One full-screen ZLib rectangle, which is what a real server picks when
    the client advertises ZLib ahead of Raw."""
    raw = pack(rgb, fmt)
    payload = compressor.compress(raw) + compressor.flush(zlib.Z_SYNC_FLUSH)
    return (
        b"\x00\x00"
        + struct.pack(">H", 1)
        + struct.pack(">HHHHi", 0, 0, WIDTH, HEIGHT, 6)
        + struct.pack(">I", len(payload))
        + payload
    )


def tiled_update_message(rgb, fmt, compressor, tiles=4) -> bytes:
    """Several partial rectangles in one update, as an incremental refresh
    from a real server would be: only the changed regions, not the screen."""
    band = HEIGHT // tiles
    body = b""
    for index in range(tiles):
        y = index * band
        height = band if index < tiles - 1 else HEIGHT - y
        piece = rgb[y : y + height, :, :]
        if index % 2 == 0:
            body += struct.pack(">HHHHi", 0, y, WIDTH, height, 0) + pack(piece, fmt)
        else:
            raw = pack(piece, fmt)
            payload = compressor.compress(raw) + compressor.flush(zlib.Z_SYNC_FLUSH)
            body += (
                struct.pack(">HHHHi", 0, y, WIDTH, height, 6)
                + struct.pack(">I", len(payload))
                + payload
            )
    return b"\x00\x00" + struct.pack(">H", tiles) + body


# Where the CopyRect test copies from and to: out of the blue right half into
# the red left half, so the effect is unmistakable.
COPY_SIZE = (WIDTH // 4, HEIGHT // 4)
COPY_SOURCE = (WIDTH // 2, 0)
COPY_DEST = (0, 0)


def bell_message() -> bytes:
    """RFC 6143 7.6.3: message type 2, no payload at all."""
    return bytes([2])


def cut_text_message(text: bytes = b"remote clipboard") -> bytes:
    """RFC 6143 7.6.4: message type 3, three padding bytes, length, text."""
    return bytes([3, 0, 0, 0]) + struct.pack(">I", len(text)) + text


def copy_rect_message(x, y, width, height, source_x, source_y) -> bytes:
    """A FramebufferUpdate carrying one CopyRect rectangle."""
    return (
        b"\x00\x00"
        + struct.pack(">H", 1)
        + struct.pack(">HHHHi", x, y, width, height, 1)
        + struct.pack(">HH", source_x, source_y)
    )


def server_init(name: bytes = b"smoke-desktop") -> bytes:
    return (
        struct.pack(">HH", WIDTH, HEIGHT)
        + PIXEL_FORMAT_BGRA
        + struct.pack(">I", len(name))
        + name
    )


class Recorder:
    def __init__(self):
        self.messages = []
        self.auth_ok = None
        self.client_version = None
        self.tls_established = False
        self.chosen_subtype = None
        self.pixel_format = None
        self.error = None

    def summary(self):
        kinds = {}
        for kind, _ in self.messages:
            kinds[kind] = kinds.get(kind, 0) + 1
        return kinds

    def of_kind(self, kind):
        return [body for label, body in self.messages if label == kind]


async def serve(
    password: str,
    recorder: Recorder,
    ready: asyncio.Event,
    port_box: list,
    certificate: Certificate | None = None,
    send_failure_reason: bool = True,
    copy_rect_after: int | None = None,
    encoding: str = "raw",
    bell_after: int | None = None,
    cut_text_after: int | None = None,
):
    """Serve one synthetic desktop. VeNCrypt is used if a certificate is given.

    send_failure_reason=False reproduces real TigerVNC behaviour: after a
    rejected password it sends SecurityResult and then nothing at all, holding
    the connection open rather than closing it.
    """

    async def handle(reader, writer):
        _CONNECTIONS.add(asyncio.current_task())
        try:
            writer.write(b"RFB 003.008\n")
            recorder.client_version = (await reader.readexactly(12)).decode().strip()

            if certificate is None:
                writer.write(bytes([1, 2]))
                assert (await reader.readexactly(1))[0] == 2
            else:
                writer.write(bytes([1, VENCRYPT]))
                assert (await reader.readexactly(1))[0] == VENCRYPT
                writer.write(bytes([0, 2]))
                await writer.drain()
                await reader.readexactly(2)              # client's version
                writer.write(bytes([0]))                 # version accepted
                writer.write(bytes([1]) + struct.pack(">I", X509_VNC))
                await writer.drain()
                recorder.chosen_subtype = struct.unpack(
                    ">I", await reader.readexactly(4)
                )[0]
                writer.write(bytes([1]))                 # proceed to TLS
                await writer.drain()
                await writer.start_tls(certificate.context())
                recorder.tls_established = True

            writer.write(CHALLENGE)
            await writer.drain()
            got = await reader.readexactly(16)
            recorder.auth_ok = got == des_response(password, CHALLENGE)
            writer.write(struct.pack(">I", 0 if recorder.auth_ok else 1))
            if not recorder.auth_ok:
                if send_failure_reason:
                    reason = b"authentication failed"
                    writer.write(struct.pack(">I", len(reason)) + reason)
                    await writer.drain()
                else:
                    await asyncio.sleep(300)   # silent, and stays open
                return

            await reader.readexactly(1)                  # ClientInit
            writer.write(server_init())
            await writer.drain()

            tick = 0
            fmt = dict(DEFAULT_FORMAT)
            compressor = zlib.compressobj()
            while True:
                kind = (await reader.readexactly(1))[0]
                if kind == 2:                            # SetEncodings
                    await reader.readexactly(1)
                    count = struct.unpack(">H", await reader.readexactly(2))[0]
                    recorder.messages.append(
                        ("SetEncodings", await reader.readexactly(4 * count))
                    )
                elif kind == 6:                          # ClientCutText
                    await reader.readexactly(3)
                    n = struct.unpack(">I", await reader.readexactly(4))[0]
                    recorder.messages.append(
                        ("ClientCutText", await reader.readexactly(n))
                    )
                elif kind in FIXED_LEN:
                    body = await reader.readexactly(FIXED_LEN[kind])
                    recorder.messages.append((LABELS[kind], body))
                    if kind == 0:                        # SetPixelFormat
                        fmt = parse_pixel_format(body[3:])
                        recorder.pixel_format = fmt
                    elif kind == 3:                      # update request
                        tick += 1
                        if bell_after is not None and tick == bell_after:
                            writer.write(bell_message())
                        if cut_text_after is not None and tick == cut_text_after:
                            writer.write(cut_text_message())
                        if copy_rect_after is not None and tick > copy_rect_after:
                            writer.write(copy_rect_message(
                                *COPY_DEST, *COPY_SIZE, *COPY_SOURCE))
                        elif encoding == "zlib":
                            writer.write(zlib_update_message(
                                frame_rgb(tick), fmt, compressor))
                        elif encoding == "tiled":
                            writer.write(tiled_update_message(
                                frame_rgb(tick), fmt, compressor))
                        else:
                            writer.write(update_message(pack(frame_rgb(tick), fmt)))
                        await writer.drain()
                        await asyncio.sleep(0.02)
                else:
                    recorder.error = f"unknown client message type {kind}"
                    return
        except (asyncio.IncompleteReadError, ConnectionResetError,
                BrokenPipeError, ssl.SSLError):
            pass
        except Exception as exc:  # noqa: BLE001
            recorder.error = f"{type(exc).__name__}: {exc}"
        finally:
            _CONNECTIONS.discard(asyncio.current_task())
            # abort(), not close(): a graceful close on a TLS transport waits
            # for the peer's SSL shutdown, and awaiting that inside an already
            # cancelled task re-raises at once, leaving the socket open for the
            # garbage collector to complain about later.
            transport = getattr(writer, "transport", None)
            if transport is not None:
                transport.abort()
            else:  # pragma: no cover - non-asyncio writer
                writer.close()

    server = await asyncio.start_server(handle, "127.0.0.1", 0)
    port_box.append(server.sockets[0].getsockname()[1])
    ready.set()
    async with server:
        await server.serve_forever()
