"""Text field editing, focus order and button hit-testing.

Editing uses pygame's TEXTINPUT events rather than KEYDOWN characters, so
shifted and non-ASCII input works the way the platform intends.
"""
import pygame

from widgets import Button, Form, TextField


def typed(text):
    return pygame.event.Event(pygame.TEXTINPUT, {"text": text})


def pressed(key, mod=0):
    return pygame.event.Event(pygame.KEYDOWN, {"key": key, "mod": mod, "unicode": ""})


def field(**kwargs):
    return TextField("Host", **kwargs)


# --- typing and editing ------------------------------------------------------

def test_typing_appends_characters():
    f = field()
    for char in "10.0":
        f.handle(typed(char))
    assert f.value == "10.0"


def test_a_multi_character_text_event_is_inserted_whole():
    # One TEXTINPUT event can carry more than one character.
    f = field()
    f.handle(typed("hello"))
    assert f.value == "hello"


def test_text_is_inserted_at_the_cursor_not_the_end():
    f = field(value="ac")
    f.handle(pressed(pygame.K_LEFT))
    f.handle(typed("b"))
    assert f.value == "abc"


def test_backspace_deletes_before_the_cursor():
    f = field(value="abc")
    f.handle(pressed(pygame.K_BACKSPACE))
    assert f.value == "ab"


def test_backspace_at_the_start_does_nothing():
    f = field(value="abc")
    f.handle(pressed(pygame.K_HOME))
    f.handle(pressed(pygame.K_BACKSPACE))
    assert f.value == "abc"


def test_delete_removes_the_character_under_the_cursor():
    f = field(value="abc")
    f.handle(pressed(pygame.K_HOME))
    f.handle(pressed(pygame.K_DELETE))
    assert f.value == "bc"


def test_cursor_movement_is_clamped_to_the_text():
    f = field(value="ab")
    for _ in range(5):
        f.handle(pressed(pygame.K_RIGHT))
    assert f.cursor == 2
    for _ in range(5):
        f.handle(pressed(pygame.K_LEFT))
    assert f.cursor == 0


def test_home_and_end_jump_to_the_ends():
    f = field(value="abcd")
    f.handle(pressed(pygame.K_HOME))
    assert f.cursor == 0
    f.handle(pressed(pygame.K_END))
    assert f.cursor == 4


def test_ctrl_u_clears_the_field():
    f = field(value="abcd")
    f.handle(pressed(pygame.K_u, mod=pygame.KMOD_CTRL))
    assert f.value == ""
    assert f.cursor == 0


def test_a_maximum_length_is_enforced():
    f = field(max_length=3)
    f.handle(typed("abcdef"))
    assert f.value == "abc"


def test_a_numeric_field_ignores_non_digits():
    port = TextField("Port", value="", numeric=True)
    port.handle(typed("59a0b0"))
    assert port.value == "5900"


def test_paste_inserts_from_the_clipboard():
    f = TextField("Host", clipboard=lambda: "10.0.0.5")
    f.handle(pressed(pygame.K_v, mod=pygame.KMOD_CTRL))
    assert f.value == "10.0.0.5"


def test_paste_with_nothing_on_the_clipboard_is_harmless():
    f = TextField("Host", clipboard=lambda: None)
    f.handle(pressed(pygame.K_v, mod=pygame.KMOD_CTRL))
    assert f.value == ""


def test_paste_strips_newlines_that_would_never_be_typed():
    f = TextField("Host", clipboard=lambda: "10.0.0.5\n")
    f.handle(pressed(pygame.K_v, mod=pygame.KMOD_CTRL))
    assert f.value == "10.0.0.5"


# --- masking -----------------------------------------------------------------

def test_a_masked_field_hides_its_display_text_but_keeps_the_value():
    f = TextField("Password", value="hunter2", masked=True)
    assert f.value == "hunter2"
    assert set(f.display()) == {"•"}
    assert len(f.display()) == 7


def test_an_unmasked_field_displays_what_was_typed():
    assert field(value="visible").display() == "visible"


# --- focus -------------------------------------------------------------------

def test_tab_moves_focus_and_wraps():
    form = Form([field(), field(), field()])
    assert form.focus == 0
    form.handle(pressed(pygame.K_TAB))
    assert form.focus == 1
    form.handle(pressed(pygame.K_TAB))
    form.handle(pressed(pygame.K_TAB))
    assert form.focus == 0


def test_shift_tab_moves_focus_backwards():
    form = Form([field(), field()])
    form.handle(pressed(pygame.K_TAB, mod=pygame.KMOD_SHIFT))
    assert form.focus == 1


def test_typing_reaches_only_the_focused_field():
    first, second = field(), field()
    form = Form([first, second])
    form.handle(typed("a"))
    form.handle(pressed(pygame.K_TAB))
    form.handle(typed("b"))
    assert (first.value, second.value) == ("a", "b")


def test_focus_can_be_set_directly_for_clicks():
    form = Form([field(), field()])
    form.set_focus(1)
    form.handle(typed("x"))
    assert form.fields[1].value == "x"


# --- buttons -----------------------------------------------------------------

def test_a_click_inside_a_button_hits_it():
    assert Button("Connect", (10, 20, 100, 30)).hit((50, 30)) is True


def test_a_click_outside_a_button_misses():
    button = Button("Connect", (10, 20, 100, 30))
    assert button.hit((5, 30)) is False
    assert button.hit((50, 60)) is False


def test_button_edges_are_inclusive_at_the_top_left_only():
    button = Button("Connect", (10, 20, 100, 30))
    assert button.hit((10, 20)) is True
    assert button.hit((110, 50)) is False
