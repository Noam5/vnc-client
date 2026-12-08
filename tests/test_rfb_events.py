"""RFB client-to-server input message encoding (RFC 6143 sections 7.5.4, 7.5.5)."""
import pytest

from input_map import key_event, pointer_event


def test_key_event_press_encodes_message_type_4_with_down_flag():
    # RFC 6143 7.5.4: u8 type=4, u8 down-flag, 2 padding, u32 keysym.
    # 0xff0d is XK_Return.
    assert key_event(0xFF0D, down=True) == b"\x04\x01\x00\x00\x00\x00\xff\x0d"


def test_key_event_release_clears_down_flag():
    assert key_event(0xFF0D, down=False) == b"\x04\x00\x00\x00\x00\x00\xff\x0d"


def test_key_event_encodes_keysym_big_endian():
    # 0x0041 is XK_A; low byte must land last.
    assert key_event(0x0041, down=True)[4:] == b"\x00\x00\x00\x41"


def test_pointer_event_encodes_mask_and_position_big_endian():
    # RFC 6143 7.5.5: u8 type=5, u8 button-mask, u16 x, u16 y.
    assert pointer_event(0b001, 300, 500) == b"\x05\x01\x01\x2c\x01\xf4"


def test_pointer_event_with_no_buttons_held_has_zero_mask():
    assert pointer_event(0, 0, 0) == b"\x05\x00\x00\x00\x00\x00"


def test_pointer_event_rejects_coordinates_outside_u16():
    # Silently truncating would send the pointer to a wrong place.
    with pytest.raises(ValueError):
        pointer_event(0, 70000, 0)
