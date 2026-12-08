"""The RFB security handshake, including VeNCrypt.

asyncvnc negotiates only Apple ARD, None and VNC Authentication, and has no
TLS at all, so a server configured for VeNCrypt (security type 19) is simply
unreachable through it. This module replaces the security phase and hands back
a connected asyncvnc Client, so all of its framebuffer decoding, input classes
and pixel-format handling stay in use.

It also closes a leak: asyncvnc's connect() builds its client before entering
its own try/finally, so a failed handshake never closes the socket.
"""

from __future__ import annotations

import asyncio
import contextlib
import hashlib
import ssl
from dataclasses import dataclass
from datetime import datetime, timezone
from typing import Callable

from framebuffer import Framebuffer
from session import Session
from cryptography import x509
from cryptography.hazmat.primitives.ciphers import Cipher, modes

try:  # cryptography moved TripleDES once it was deprecated
    from cryptography.hazmat.decrepit.ciphers.algorithms import TripleDES
except ImportError:  # pragma: no cover - older cryptography
    from cryptography.hazmat.primitives.ciphers.algorithms import TripleDES

# RFB security types (RFC 6143 7.1.2, plus VeNCrypt as an extension).
NONE, VNC_AUTH, VENCRYPT = 1, 2, 19

# VeNCrypt sub-types.
PLAIN, TLS_NONE, TLS_VNC, X509_NONE, X509_VNC = 256, 257, 258, 260, 261

# Most protective first. VeNCrypt leads so we never silently choose an
# unencrypted path when the server would have given us an encrypted one.
_SECURITY_PREFERENCE = (VENCRYPT, VNC_AUTH, NONE)

# X.509 before anonymous TLS: anon-TLS cannot be authenticated at all, and
# needs Diffie-Hellman-anonymous ciphers that modern OpenSSL ships disabled.
# Within each, the variant that also checks a password comes first.
_SUBTYPE_PREFERENCE = (X509_VNC, X509_NONE, TLS_VNC, TLS_NONE)

_INNER_AUTH = {
    X509_VNC: VNC_AUTH,
    TLS_VNC: VNC_AUTH,
    X509_NONE: NONE,
    TLS_NONE: NONE,
}

_SUBTYPE_NAMES = {
    PLAIN: "Plain", TLS_NONE: "TLSNone", TLS_VNC: "TLSVnc",
    X509_NONE: "X509None", X509_VNC: "X509Vnc",
}

VENCRYPT_VERSION = (0, 2)
CHALLENGE_SIZE = 16
# RFB 3.8 says a reason string follows a failed SecurityResult, but real
# servers (TigerVNC among them) send none and hold the connection open, so
# waiting for it without a bound hangs the client instead of reporting the
# rejected password.
REASON_TIMEOUT = 2.0
# Closing a TLS stream waits for the peer to complete the SSL shutdown, and
# asyncio's default patience for that is 30 seconds. A peer that never answers
# would otherwise freeze the client on the way out.
CLOSE_TIMEOUT = 2.0
_PASSWORD_LIMIT = 8


class UnsupportedSecurity(Exception):
    """The server offers nothing this client can do."""


class TlsTrustError(Exception):
    """The server's certificate could not be trusted under the given policy."""


def choose_security(offered) -> int:
    """Pick the best security type we support from those on offer."""
    for candidate in _SECURITY_PREFERENCE:
        if candidate in offered:
            return candidate
    raise UnsupportedSecurity(
        "server offers no security type this client supports: "
        + ", ".join(str(kind) for kind in sorted(offered))
    )


def choose_subtype(offered) -> int:
    """Pick the best VeNCrypt sub-type we support from those on offer."""
    for candidate in _SUBTYPE_PREFERENCE:
        if candidate in offered:
            return candidate
    names = ", ".join(_SUBTYPE_NAMES.get(kind, str(kind)) for kind in offered)
    detail = (
        " (Plain is refused: it sends the password with no encryption)"
        if PLAIN in offered
        else ""
    )
    raise UnsupportedSecurity(
        f"server offers no usable VeNCrypt sub-type: {names}{detail}"
    )


def inner_auth(subtype: int) -> int:
    """The authentication that runs inside the tunnel for a sub-type."""
    return _INNER_AUTH[subtype]


def vnc_auth_response(password: str, challenge: bytes) -> bytes:
    """The DES response to a VNC Authentication challenge.

    VNC uses DES with the bit order of every key byte reversed, and truncates
    the password to eight characters. cryptography dropped single DES, so this
    goes through TripleDES with an 8-byte key, which degenerates to it.
    """
    key = password.encode("latin-1")[:_PASSWORD_LIMIT].ljust(_PASSWORD_LIMIT, b"\x00")
    key = bytes(int(f"{byte:08b}"[::-1], 2) for byte in key)
    encryptor = Cipher(TripleDES(key), modes.ECB()).encryptor()
    return encryptor.update(challenge) + encryptor.finalize()


@dataclass(frozen=True)
class CertInfo:
    """A certificate reduced to what a person needs in order to judge it."""

    fingerprint: str
    subject: str
    issuer: str
    self_signed: bool
    not_before: datetime
    not_after: datetime

    @property
    def grouped_fingerprint(self) -> str:
        """The fingerprint in colon-separated pairs, for reading aloud."""
        digest = self.fingerprint
        return ":".join(digest[i : i + 2] for i in range(0, len(digest), 2))

    @property
    def expired(self) -> bool:
        return not self.not_before <= datetime.now(timezone.utc) <= self.not_after


def describe_certificate(der: bytes) -> CertInfo:
    """Summarise a DER certificate for presentation to the user."""
    cert = x509.load_der_x509_certificate(der)
    return CertInfo(
        fingerprint=hashlib.sha256(der).hexdigest(),
        subject=cert.subject.rfc4514_string(),
        issuer=cert.issuer.rfc4514_string(),
        self_signed=cert.subject == cert.issuer,
        not_before=cert.not_valid_before_utc,
        not_after=cert.not_valid_after_utc,
    )


@dataclass(frozen=True)
class TlsPolicy:
    """How to decide whether a server's certificate is acceptable.

    Checked in order: a CA validates the chain during the handshake, a pinned
    fingerprint must match exactly, `insecure` accepts anything, and only if
    none of those apply is `prompt` asked. A pinned fingerprint that does not
    match is a mismatch to report, never a fresh question — re-prompting on a
    changed certificate just teaches people to click through the warning.
    """

    fingerprint: str | None = None
    ca_file: str | None = None
    insecure: bool = False
    prompt: Callable[[CertInfo], bool] | None = None

    def context(self) -> ssl.SSLContext:
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        # VNC certificates name the host, but connections are usually made by
        # IP, so hostname matching would reject even a perfectly good
        # certificate. Trust is decided in verify() instead.
        context.check_hostname = False
        if self.ca_file:
            context.verify_mode = ssl.CERT_REQUIRED
            context.load_verify_locations(self.ca_file)
        else:
            context.verify_mode = ssl.CERT_NONE
        return context

    def verify(self, der: bytes) -> None:
        """Raise unless this certificate is acceptable."""
        actual = hashlib.sha256(der).hexdigest()
        if self.ca_file:
            return  # the handshake already validated the chain
        if self.fingerprint is not None:
            expected = self.fingerprint.replace(":", "").strip().lower()
            if len(expected) != 64:
                raise ValueError(
                    "--tls-fingerprint should be a 64-character SHA-256 hex "
                    f"digest, got {len(expected)} characters"
                )
            if expected != actual:
                raise TlsTrustError(
                    f"certificate fingerprint mismatch: expected {expected}, "
                    f"server presented {actual}"
                )
            return
        if self.insecure:
            return
        if self.prompt is not None:
            if self.prompt(describe_certificate(der)):
                return
            raise TlsTrustError("certificate declined")
        raise TlsTrustError(
            f"the server's TLS certificate is not trusted (SHA-256 {actual}). "
            f"Pin it with --tls-fingerprint {actual}, validate it with "
            f"--tls-ca <file>, or accept any certificate with --tls-insecure."
        )


async def close_stream(writer) -> None:
    """Close a stream without waiting indefinitely on a TLS shutdown."""
    writer.close()
    with contextlib.suppress(Exception):
        await asyncio.wait_for(writer.wait_closed(), CLOSE_TIMEOUT)
    # A graceful close on a TLS transport waits for the peer's shutdown, and
    # if that errors or times out the socket can be left for the garbage
    # collector. abort() releases it now, and is a no-op once already closed.
    transport = getattr(writer, "transport", None)
    if transport is not None:
        with contextlib.suppress(Exception):
            transport.abort()


async def _read_int(reader, length: int) -> int:
    return int.from_bytes(await reader.readexactly(length), "big")


async def _read_text(reader) -> str:
    length = await _read_int(reader, 4)
    return (await reader.readexactly(length)).decode("utf-8", "replace")


async def _negotiate_vencrypt(reader, writer, host: str, tls: TlsPolicy) -> int:
    """Run the VeNCrypt sub-negotiation and upgrade the stream to TLS."""
    offered_version = (await _read_int(reader, 1), await _read_int(reader, 1))
    if offered_version < VENCRYPT_VERSION:
        raise UnsupportedSecurity(
            f"server speaks VeNCrypt {offered_version[0]}.{offered_version[1]}; "
            f"this client needs 0.2"
        )
    writer.write(bytes(VENCRYPT_VERSION))
    await writer.drain()
    if await _read_int(reader, 1) != 0:
        raise UnsupportedSecurity("server rejected VeNCrypt version 0.2")

    count = await _read_int(reader, 1)
    offered = [await _read_int(reader, 4) for _ in range(count)]
    subtype = choose_subtype(offered)
    writer.write(subtype.to_bytes(4, "big"))
    await writer.drain()
    # Note the asymmetry with the version acknowledgement above: here 1 means
    # proceed, whereas there 0 did. Both confirmed against a live server.
    if await _read_int(reader, 1) != 1:
        name = _SUBTYPE_NAMES.get(subtype, str(subtype))
        raise UnsupportedSecurity(f"server refused VeNCrypt sub-type {name}")

    await writer.start_tls(tls.context(), server_hostname=host)
    ssl_object = writer.get_extra_info("ssl_object")
    tls.verify(ssl_object.getpeercert(binary_form=True))
    return inner_auth(subtype)


async def perform_security(
    reader, writer, host: str, password: str | None, tls: TlsPolicy
) -> None:
    """Take a fresh connection through to the end of the security phase."""
    intro = await reader.readline()
    if intro[:4] != b"RFB ":
        raise ValueError("not a VNC server")
    writer.write(b"RFB 003.008\n")

    count = await _read_int(reader, 1)
    if count == 0:
        raise ValueError(f"server refused the connection: {await _read_text(reader)}")
    offered = set(await reader.readexactly(count))
    chosen = choose_security(offered)
    writer.write(bytes([chosen]))
    await writer.drain()

    if chosen == VENCRYPT:
        chosen = await _negotiate_vencrypt(reader, writer, host, tls)

    if chosen == VNC_AUTH:
        if password is None:
            raise ValueError("server requires password")
        challenge = await reader.readexactly(CHALLENGE_SIZE)
        writer.write(vnc_auth_response(password, challenge))
        await writer.drain()

    if await _read_int(reader, 4) != 0:
        reason = ""
        # Unlike the timeouts avoided elsewhere in this client, a truncated
        # read is harmless here: the connection is being abandoned anyway.
        with contextlib.suppress(Exception):
            reason = await asyncio.wait_for(_read_text(reader), REASON_TIMEOUT)
        raise PermissionError(reason or "authentication failed")


async def open_client(
    host: str,
    port: int,
    password: str | None,
    tls: TlsPolicy,
    opener=None,
    colours: int = 32,
) -> Session:
    """Connect, authenticate, and build a session on the stream.

    `colours` is bits per pixel: 32, 16 or 8. Lower depths cost a fraction of
    the bandwidth at the price of visible banding; see framebuffer.py.
    """
    opener = opener or asyncio.open_connection
    reader, writer = await opener(host, port)
    try:
        await perform_security(reader, writer, host, password, tls)
        return Session(
            reader=reader,
            writer=writer,
            video=await Framebuffer.create(reader, writer, bits=colours),
        )
    except BaseException:
        await close_stream(writer)
        raise
