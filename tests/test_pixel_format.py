"""Pixel formats: what we ask the server for, and how we decode it.

asyncvnc only ever handles 32bpp, so lower colour depths mean owning the
framebuffer decode. Measured savings on a 1920x1080 frame: 16bpp is 1.5-2.4x
smaller on the wire than 32bpp and 8bpp is 2.7-12x, the spread depending on
whether the screen is text or photographic.
"""
import numpy as np
import pytest

from framebuffer import PixelFormat

BLACK = (0, 0, 0)
WHITE = (255, 255, 255)
RED = (255, 0, 0)
GREEN = (0, 255, 0)
BLUE = (0, 0, 255)


def encode(fmt, colours):
    """Build wire bytes for a row of colours, using the format's own layout.

    Rounds rather than truncates when narrowing a channel, which is what a
    real server does; truncating would exaggerate the loss at 8bpp.
    """
    def narrow(value, maximum):
        return (value * maximum + 127) // 255

    values = np.zeros(len(colours), dtype=np.uint32)
    for index, (r, g, b) in enumerate(colours):
        values[index] = (
            (narrow(r, fmt.red_max) << fmt.red_shift)
            | (narrow(g, fmt.green_max) << fmt.green_shift)
            | (narrow(b, fmt.blue_max) << fmt.blue_shift)
        )
    return values.astype(fmt.dtype).tobytes()


# --- the SetPixelFormat message ---------------------------------------------

@pytest.mark.parametrize("bits", [32, 16, 8])
def test_the_format_message_is_sixteen_bytes(bits):
    assert len(PixelFormat.for_bits(bits).to_bytes()) == 16


@pytest.mark.parametrize("bits", [32, 16, 8])
def test_the_message_declares_true_colour_and_little_endian(bits):
    data = PixelFormat.for_bits(bits).to_bytes()
    assert data[0] == bits, "bits-per-pixel"
    assert data[2] == 0, "big-endian flag"
    assert data[3] == 1, "true-colour flag"


def test_thirty_two_bit_is_eight_bits_per_channel():
    fmt = PixelFormat.for_bits(32)
    assert (fmt.red_max, fmt.green_max, fmt.blue_max) == (255, 255, 255)
    assert fmt.bytes_per_pixel == 4


def test_sixteen_bit_is_rgb565():
    fmt = PixelFormat.for_bits(16)
    assert (fmt.red_max, fmt.green_max, fmt.blue_max) == (31, 63, 31)
    assert fmt.bytes_per_pixel == 2


def test_eight_bit_is_bgr233():
    # The conventional VNC low-colour format: 3 bits red, 3 green, 2 blue.
    fmt = PixelFormat.for_bits(8)
    assert (fmt.red_max, fmt.green_max, fmt.blue_max) == (7, 7, 3)
    assert fmt.bytes_per_pixel == 1


def test_an_unsupported_depth_is_refused():
    with pytest.raises(ValueError, match="24"):
        PixelFormat.for_bits(24)


# --- decoding ----------------------------------------------------------------

@pytest.mark.parametrize("bits", [32, 16, 8])
def test_black_and_white_survive_every_depth(bits):
    fmt = PixelFormat.for_bits(bits)
    out = fmt.unpack(encode(fmt, [BLACK, WHITE]), 2, 1)
    assert tuple(out[0, 0]) == (0, 0, 0, 255)
    assert tuple(out[0, 1]) == (255, 255, 255, 255)


@pytest.mark.parametrize("bits", [32, 16, 8])
def test_the_primaries_stay_in_their_own_channels(bits):
    # A shift or mask error shows up as red arriving in the blue channel.
    fmt = PixelFormat.for_bits(bits)
    out = fmt.unpack(encode(fmt, [RED, GREEN, BLUE]), 3, 1)
    red, green, blue = out[0, 0], out[0, 1], out[0, 2]
    assert red[0] == 255 and red[1] == 0 and red[2] == 0
    assert green[1] == 255 and green[0] == 0 and green[2] == 0
    assert blue[2] == 255 and blue[0] == 0 and blue[1] == 0


def test_thirty_two_bit_is_lossless():
    fmt = PixelFormat.for_bits(32)
    colours = [(17, 99, 213), (200, 5, 60)]
    out = fmt.unpack(encode(fmt, colours), 2, 1)
    assert tuple(out[0, 0][:3]) == colours[0]
    assert tuple(out[0, 1][:3]) == colours[1]


def test_lower_depths_are_lossy_but_close():
    # Banding is the price of the bandwidth; it must still be roughly right.
    colours = [(17, 99, 213), (200, 5, 60)]
    for bits, tolerance in ((16, 10), (8, 48)):
        fmt = PixelFormat.for_bits(bits)
        out = fmt.unpack(encode(fmt, colours), 2, 1)
        for index, colour in enumerate(colours):
            for channel in range(3):
                delta = abs(int(out[0, index][channel]) - colour[channel])
                assert delta <= tolerance, (bits, colour, channel, delta)


@pytest.mark.parametrize("bits", [32, 16, 8])
def test_the_alpha_channel_is_always_opaque(bits):
    fmt = PixelFormat.for_bits(bits)
    out = fmt.unpack(encode(fmt, [RED, GREEN, BLUE, WHITE]), 4, 1)
    assert (out[:, :, 3] == 255).all()


@pytest.mark.parametrize("bits", [32, 16, 8])
def test_the_output_shape_follows_the_rectangle(bits):
    fmt = PixelFormat.for_bits(bits)
    out = fmt.unpack(encode(fmt, [RED] * 6), 3, 2)
    assert out.shape == (2, 3, 4)
    assert out.dtype == np.uint8


@pytest.mark.parametrize("bits", [32, 16, 8])
def test_the_expected_byte_count_is_reported(bits):
    fmt = PixelFormat.for_bits(bits)
    assert fmt.size_for(10, 4) == 10 * 4 * fmt.bytes_per_pixel


# --- the choices offered in the interface ------------------------------------

def test_the_offered_depths_are_the_ones_we_can_decode():
    from framebuffer import DEPTHS

    for bits in DEPTHS:
        PixelFormat.for_bits(bits)          # must not raise
    assert DEPTHS[0] == 32, "full colour first, as the default"


def test_every_depth_has_labels_for_the_interface():
    from framebuffer import DEPTH_LABELS, DEPTH_SHORT, DEPTHS

    for bits in DEPTHS:
        assert DEPTH_LABELS[bits] and DEPTH_SHORT[bits]


def test_cycling_visits_every_depth_and_returns_to_the_start():
    from framebuffer import DEPTHS, next_depth

    seen, bits = [], DEPTHS[0]
    for _ in range(len(DEPTHS)):
        seen.append(bits)
        bits = next_depth(bits)
    assert seen == list(DEPTHS)
    assert bits == DEPTHS[0]


def test_cycling_from_an_unknown_depth_lands_somewhere_sane():
    from framebuffer import DEPTHS, next_depth

    assert next_depth(24) in DEPTHS
