"""Our own security handshake, against a scripted in-memory server."""
import pytest

import fake_server as fs
import framebuffer
import security
from security import TlsPolicy, open_client
from vnc_client import describe_error

OPEN = TlsPolicy(insecure=True)
# security.vnc_auth_response("secret", bytes(range(16))), pinned in test_security.
SECRET_RESPONSE = bytes.fromhex("ee22539f33a5983ec12f9c2edbc995dd")


async def test_handshake_completes_and_reads_server_init():
    opener = fs.opener_for(fs.script(init=fs.server_init(800, 600, "my-desktop")))
    client = await open_client("10.0.0.1", 5900, "secret", OPEN, opener=opener)
    assert (client.video.width, client.video.height) == (800, 600)
    assert client.video.name == "my-desktop"
    assert client.video.mode == "32bpp BGRA"


async def test_client_sends_version_auth_choice_and_challenge_response():
    opener = fs.opener_for(fs.script())
    await open_client("10.0.0.1", 5900, "secret", OPEN, opener=opener)
    sent = bytes(opener.writer.buf)
    assert sent[:12] == b"RFB 003.008\n"
    assert sent[12] == fs.AUTH_VNC
    assert sent[13:29] == SECRET_RESPONSE
    assert sent[29] == 1                   # ClientInit, shared
    # Then our own terms: the pixel format we want, and our encodings.
    assert sent[30] == 0, "SetPixelFormat"
    assert sent[34:50] == framebuffer.PixelFormat.for_bits(32).to_bytes()
    assert sent[50] == 2, "SetEncodings"
    count = int.from_bytes(sent[52:54], "big")
    offered = [int.from_bytes(sent[54 + 4 * i : 58 + 4 * i], "big") for i in range(count)]
    assert offered == list(framebuffer.ENCODINGS)
    assert framebuffer.COPY_RECT in offered


async def test_the_requested_colour_depth_reaches_the_wire():
    for bits in (32, 16, 8):
        opener = fs.opener_for(fs.script())
        client = await open_client(
            "10.0.0.1", 5900, "secret", OPEN, opener=opener, colours=bits
        )
        sent = bytes(opener.writer.buf)
        assert sent[34:50] == framebuffer.PixelFormat.for_bits(bits).to_bytes()
        assert str(bits) in client.video.mode


async def test_challenge_response_depends_on_the_password():
    responses = []
    for password in ("secret", "another"):
        opener = fs.opener_for(fs.script())
        await open_client("10.0.0.1", 5900, password, OPEN, opener=opener)
        responses.append(bytes(opener.writer.buf[13:29]))
    assert responses[0] != responses[1]


async def test_raw_rectangle_decodes_into_the_framebuffer():
    # One 2x1 rect: pure red then pure blue, written as BGRA on the wire.
    pixels = bytes([0x00, 0x00, 0xFF, 0x00]) + bytes([0xFF, 0x00, 0x00, 0x00])
    opener = fs.opener_for(
        fs.script(
            init=fs.server_init(2, 1, "tiny"),
            trailing=fs.raw_rect(0, 0, 2, 1, pixels),
        )
    )
    client = await open_client("10.0.0.1", 5900, "secret", OPEN, opener=opener)
    client.video.refresh()
    await client.read()
    rgba = client.video.as_rgba()
    assert tuple(rgba[0, 0]) == (0xFF, 0x00, 0x00, 0xFF)
    assert tuple(rgba[0, 1]) == (0x00, 0x00, 0xFF, 0xFF)


async def test_first_refresh_requests_a_full_frame_then_goes_incremental():
    opener = fs.opener_for(
        fs.script(
            init=fs.server_init(2, 1, "tiny"),
            trailing=fs.raw_rect(0, 0, 2, 1, bytes(8)),
        )
    )
    client = await open_client("10.0.0.1", 5900, "secret", OPEN, opener=opener)
    base = len(opener.writer.buf)
    client.video.refresh()
    first = bytes(opener.writer.buf[base:])
    await client.read()
    base = len(opener.writer.buf)
    client.video.refresh()
    second = bytes(opener.writer.buf[base:])
    assert first[:2] == b"\x03\x00"     # FramebufferUpdateRequest, incremental=0
    assert second[:2] == b"\x03\x01"    # incremental=1


async def test_rejected_password_raises_permission_error():
    opener = fs.opener_for(fs.script(auth_result=fs.RESULT_FAILED))
    with pytest.raises(PermissionError):
        await open_client("10.0.0.1", 5900, "wrong", OPEN, opener=opener)


async def test_a_failed_handshake_closes_the_socket():
    opener = fs.opener_for(fs.script(auth_result=fs.RESULT_FAILED))
    with pytest.raises(PermissionError):
        await open_client("10.0.0.1", 5900, "wrong", OPEN, opener=opener)
    assert opener.writer.closed is True


async def test_server_that_is_not_vnc_is_rejected():
    opener = fs.opener_for(b"SSH-2.0-OpenSSH_9.6\r\n")
    with pytest.raises(ValueError, match="not a VNC server"):
        await open_client("10.0.0.1", 5900, "secret", OPEN, opener=opener)


async def test_password_required_when_server_demands_vnc_auth():
    opener = fs.opener_for(fs.script())
    with pytest.raises(ValueError, match="requires password"):
        await open_client("10.0.0.1", 5900, None, OPEN, opener=opener)


async def test_server_with_no_auth_needs_no_password():
    opener = fs.opener_for(fs.script(auth_types=bytes([fs.AUTH_NONE])))
    client = await open_client("10.0.0.1", 5900, None, OPEN, opener=opener)
    assert client.video.width == 4


async def test_server_offering_nothing_we_support_is_reported():
    opener = fs.opener_for(fs.script(auth_types=bytes([16, 18])))
    with pytest.raises(security.UnsupportedSecurity, match="16, 18"):
        await open_client("10.0.0.1", 5900, "secret", OPEN, opener=opener)


async def test_server_refusal_reason_is_surfaced():
    opener = fs.opener_for(fs.refused_script("too many connections"))
    with pytest.raises(ValueError, match="too many connections"):
        await open_client("10.0.0.1", 5900, "secret", OPEN, opener=opener)


# --- VeNCrypt sub-negotiation, up to the TLS handshake -----------------------

async def test_vencrypt_is_chosen_over_nothing_else_and_version_is_echoed():
    opener = fs.opener_for(fs.vencrypt_script(subtypes=(fs.PLAIN,)))
    with pytest.raises(security.UnsupportedSecurity):
        await open_client("10.0.0.1", 5900, "secret", OPEN, opener=opener)
    sent = bytes(opener.writer.buf)
    assert sent[12] == fs.VENCRYPT
    assert sent[13:15] == b"\x00\x02"    # the VeNCrypt version we accept


async def test_old_vencrypt_version_is_refused():
    opener = fs.opener_for(fs.vencrypt_script(version=(0, 1)))
    with pytest.raises(security.UnsupportedSecurity, match="0.1"):
        await open_client("10.0.0.1", 5900, "secret", OPEN, opener=opener)


async def test_rejected_vencrypt_version_is_reported():
    opener = fs.opener_for(fs.vencrypt_script(version_ack=1))
    with pytest.raises(security.UnsupportedSecurity, match="rejected"):
        await open_client("10.0.0.1", 5900, "secret", OPEN, opener=opener)


async def test_plain_subtype_alone_is_refused_as_unencrypted():
    opener = fs.opener_for(fs.vencrypt_script(subtypes=(fs.PLAIN,)))
    with pytest.raises(security.UnsupportedSecurity, match="no encryption"):
        await open_client("10.0.0.1", 5900, "secret", OPEN, opener=opener)


async def test_x509vnc_is_selected_when_offered_alongside_anon_tls():
    opener = fs.opener_for(
        fs.vencrypt_script(subtypes=(fs.TLS_VNC, fs.X509_VNC), subtype_ack=0)
    )
    with pytest.raises(security.UnsupportedSecurity, match="X509Vnc"):
        await open_client("10.0.0.1", 5900, "secret", OPEN, opener=opener)
    # The 4 bytes after the echoed version+ack are the sub-type we picked.
    assert bytes(opener.writer.buf[15:19]) == (261).to_bytes(4, "big")


@pytest.mark.parametrize(
    "exc, expected",
    [
        (PermissionError("Auth failed"), "password"),
        (ConnectionRefusedError(), "refused"),
        (ValueError("not a VNC server"), "5900"),
        (TimeoutError(), "timed out"),
        (TimeoutError("no framebuffer update within 15s"), "framebuffer update"),
        (ValueError("server requires password"), "requires a password"),
        (OSError("Network is unreachable"), "unreachable"),
        (security.TlsTrustError("fingerprint mismatch"), "TLS"),
        (security.UnsupportedSecurity("nothing usable"), "authenticate"),
    ],
)
def test_error_messages_name_the_cause_without_a_traceback(exc, expected):
    message = describe_error(exc, "10.0.0.1", 5900)
    assert expected in message
    assert "Traceback" not in message
