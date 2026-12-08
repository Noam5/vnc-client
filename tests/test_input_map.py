"""Local key/button events to X11 keysyms and RFB button bits."""
import pygame

from input_map import KeyTracker, button_bit

XK_a, XK_A, XK_c, XK_at = 0x0061, 0x0041, 0x0063, 0x0040
XK_Return, XK_BackSpace, XK_Left, XK_F1, XK_Control_L = 0xFF0D, 0xFF08, 0xFF51, 0xFFBE, 0xFFE3


def test_plain_letter_maps_to_its_keysym():
    assert KeyTracker().press(pygame.K_a, "a") == XK_a


def test_shifted_letter_sends_the_uppercase_keysym():
    assert KeyTracker().press(pygame.K_a, "A") == XK_A


def test_shifted_digit_sends_the_symbol_not_the_digit():
    # Shift+2 must reach the remote as '@', not as '2'.
    assert KeyTracker().press(pygame.K_2, "@") == XK_at


def test_control_combination_maps_to_the_base_letter():
    # pygame reports Ctrl+C as the control character '\x03', which is not a
    # keysym; the remote needs XK_c with Control_L held separately.
    assert KeyTracker().press(pygame.K_c, "\x03") == XK_c


def test_named_key_with_no_printable_character_uses_the_special_table():
    tracker = KeyTracker()
    assert tracker.press(pygame.K_RETURN, "\r") == XK_Return
    assert tracker.press(pygame.K_BACKSPACE, "\b") == XK_BackSpace
    assert tracker.press(pygame.K_LEFT, "") == XK_Left
    assert tracker.press(pygame.K_F1, "") == XK_F1
    assert tracker.press(pygame.K_LCTRL, "") == XK_Control_L


def test_release_returns_the_keysym_that_was_pressed():
    # The bug this prevents: pygame gives no character on KEYUP, so deriving
    # the keysym again would release XK_a after pressing XK_A, leaving the
    # remote convinced Shift+A is still held down.
    tracker = KeyTracker()
    tracker.press(pygame.K_a, "A")
    assert tracker.release(pygame.K_a) == XK_A


def test_releasing_a_key_that_was_never_pressed_sends_nothing():
    assert KeyTracker().release(pygame.K_a) is None


def test_a_key_cannot_be_released_twice():
    tracker = KeyTracker()
    tracker.press(pygame.K_a, "a")
    tracker.release(pygame.K_a)
    assert tracker.release(pygame.K_a) is None


def test_release_all_frees_every_held_key_and_forgets_them():
    # On focus loss, held modifiers must not stick down on the remote.
    tracker = KeyTracker()
    tracker.press(pygame.K_LCTRL, "")
    tracker.press(pygame.K_a, "a")
    assert sorted(tracker.release_all()) == sorted([XK_Control_L, XK_a])
    assert tracker.release_all() == []


def test_unmappable_key_is_ignored():
    assert KeyTracker().press(pygame.K_MODE, "") is None


def test_mouse_buttons_map_to_their_rfb_bit_positions():
    assert button_bit(1) == 0   # left
    assert button_bit(2) == 1   # middle
    assert button_bit(3) == 2   # right
    assert button_bit(4) == 3   # wheel up
    assert button_bit(5) == 4   # wheel down


def test_unknown_mouse_button_has_no_bit():
    assert button_bit(9) is None


# --- typing text as keystrokes ----------------------------------------------

def test_plain_text_becomes_one_keysym_per_character():
    from input_map import keysyms_for_text

    assert keysyms_for_text("ab") == [0x0061, 0x0062]


def test_capitals_and_symbols_use_their_own_keysyms():
    # The keysym carries the character, so no separate Shift is needed.
    from input_map import keysyms_for_text

    assert keysyms_for_text("A@") == [0x0041, 0x0040]


def test_newlines_become_return_and_tabs_become_tab():
    from input_map import keysyms_for_text

    assert keysyms_for_text("a\nb\tc") == [0x0061, 0xFF0D, 0x0062, 0xFF09, 0x0063]


def test_carriage_returns_do_not_produce_a_second_return():
    from input_map import keysyms_for_text

    assert keysyms_for_text("a\r\nb") == [0x0061, 0xFF0D, 0x0062]


def test_accented_latin_characters_survive():
    from input_map import keysyms_for_text

    assert len(keysyms_for_text("café")) == 4


def test_characters_with_no_keysym_are_skipped_not_fatal():
    from input_map import keysyms_for_text

    result = keysyms_for_text("a\U0001f600b")
    assert result == [0x0061, 0x0062]


def test_empty_text_produces_nothing():
    from input_map import keysyms_for_text

    assert keysyms_for_text("") == []
