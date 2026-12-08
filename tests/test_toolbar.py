"""Toolbar reveal behaviour and the framebuffer's viewport within the window."""
import pygame

from viewer import (
    COLOURS,
    DISCONNECT,
    FULLSCREEN,
    KEYBOARD,
    PASTE,
    REFRESH,
    SCREEN,
    Toolbar,
    initial_size,
    viewport_rect,
)


def bar(width=800, fullscreen=False):
    toolbar = Toolbar(width)
    toolbar.set_fullscreen(fullscreen)
    return toolbar


# --- viewport ----------------------------------------------------------------

def test_with_no_inset_the_viewport_fills_the_window():
    assert viewport_rect(1920, 1080, 1920, 1080, 0) == (0, 0, 1920, 1080)


def test_an_inset_pushes_the_image_below_the_bar():
    # A 30px bar plus a 1080-tall image needs a 1110-tall window to fit 1:1.
    assert viewport_rect(1920, 1080, 1920, 1110, 30) == (0, 30, 1920, 1080)


def test_the_image_never_rides_up_under_the_bar():
    _, y, _, _ = viewport_rect(1920, 1080, 900, 500, 30)
    assert y >= 30


def test_the_inset_shrinks_the_space_the_image_is_fitted_into():
    # Same window, but 30px of it is spoken for, so the image must be smaller.
    _, _, w_free, _ = viewport_rect(1000, 1000, 600, 600, 0)
    _, _, w_inset, _ = viewport_rect(1000, 1000, 600, 600, 30)
    assert w_inset < w_free


def test_a_window_shorter_than_the_bar_does_not_crash():
    x, y, w, h = viewport_rect(1920, 1080, 800, 20, 30)
    assert (w, h) == (0, 0)


# --- visibility --------------------------------------------------------------

def test_windowed_mode_always_shows_the_bar():
    toolbar = bar(fullscreen=False)
    assert toolbar.visible is True
    toolbar.pointer_moved((400, 500))
    assert toolbar.visible is True


def test_fullscreen_starts_with_the_bar_hidden():
    assert bar(fullscreen=True).visible is False


def test_touching_the_top_edge_reveals_the_bar_in_fullscreen():
    toolbar = bar(fullscreen=True)
    toolbar.pointer_moved((400, 0))
    assert toolbar.visible is True


def test_the_reveal_band_is_only_a_few_pixels():
    toolbar = bar(fullscreen=True)
    toolbar.pointer_moved((400, Toolbar.REVEAL_BAND))
    assert toolbar.visible is True

    toolbar = bar(fullscreen=True)
    toolbar.pointer_moved((400, Toolbar.REVEAL_BAND + 1))
    assert toolbar.visible is False, "must touch the very top to reveal"


def test_a_revealed_bar_stays_up_while_the_pointer_is_over_it():
    # Otherwise the bar would vanish before the pointer reached a button.
    toolbar = bar(fullscreen=True)
    toolbar.pointer_moved((400, 0))
    toolbar.pointer_moved((400, Toolbar.HEIGHT - 1))
    assert toolbar.visible is True


def test_moving_off_the_bar_hides_it_again():
    toolbar = bar(fullscreen=True)
    toolbar.pointer_moved((400, 0))
    toolbar.pointer_moved((400, Toolbar.HEIGHT + 10))
    assert toolbar.visible is False


def test_entering_fullscreen_hides_a_bar_that_was_showing():
    toolbar = bar(fullscreen=False)
    assert toolbar.visible is True
    toolbar.set_fullscreen(True)
    assert toolbar.visible is False


def test_leaving_fullscreen_brings_the_bar_back():
    toolbar = bar(fullscreen=True)
    toolbar.set_fullscreen(False)
    assert toolbar.visible is True


# --- labels and hit-testing --------------------------------------------------

def test_the_button_label_names_the_mode_it_switches_to():
    # Each label names the destination, not the current state, which also
    # keeps it short enough for three buttons at the minimum window width.
    assert bar(fullscreen=False).fullscreen_button.label == "Fullscreen"
    assert bar(fullscreen=True).fullscreen_button.label == "Windowed"


def test_a_visible_bar_consumes_pointer_events_over_itself():
    toolbar = bar(fullscreen=False)
    assert toolbar.consumes((400, 5)) is True
    assert toolbar.consumes((400, Toolbar.HEIGHT + 5)) is False


def test_a_hidden_bar_consumes_nothing():
    toolbar = bar(fullscreen=True)
    assert toolbar.consumes((400, 1)) is False


def test_clicking_the_buttons_reports_the_action():
    toolbar = bar(fullscreen=False)
    assert toolbar.action_at(toolbar.fullscreen_button.rect.center) == FULLSCREEN
    assert toolbar.action_at(toolbar.disconnect_button.rect.center) == DISCONNECT


def test_clicking_empty_bar_space_is_not_an_action():
    toolbar = bar(fullscreen=False)
    empty = (toolbar.buttons[-1].rect.right + 20, 5)
    assert toolbar.rect.collidepoint(empty), "pick a point still inside the bar"
    assert toolbar.action_at(empty) is None


def test_a_hidden_bar_reports_no_action():
    toolbar = bar(fullscreen=True)
    assert toolbar.action_at(toolbar.fullscreen_button.rect.center) is None


def test_the_buttons_stay_inside_the_bar_when_it_is_relaid_out():
    toolbar = bar(width=1920)
    toolbar.layout(640)
    for button in (toolbar.fullscreen_button, toolbar.disconnect_button):
        assert toolbar.rect.contains(button.rect), button.label


# --- initial window size -----------------------------------------------------

def test_a_small_remote_opens_at_1_to_1_plus_room_for_the_bar():
    assert initial_size(320, 240, 1920, 1080, Toolbar.HEIGHT) == (320, 270)


def test_the_image_is_then_unscaled_inside_that_window():
    # The point of the extra height: adding the toolbar must not force the
    # remote image to be resampled.
    win_w, win_h = initial_size(320, 240, 1920, 1080, Toolbar.HEIGHT)
    assert viewport_rect(320, 240, win_w, win_h, Toolbar.HEIGHT) == (0, 30, 320, 240)


def test_a_remote_as_big_as_the_screen_is_clamped_to_fit_with_margins():
    assert initial_size(1920, 1080, 1920, 1080, Toolbar.HEIGHT) == (1840, 960)


def test_a_tiny_desktop_still_gets_a_usable_minimum():
    win_w, win_h = initial_size(1920, 1080, 320, 200, Toolbar.HEIGHT)
    assert (win_w, win_h) == (320, 240)


def test_chrome_of_zero_matches_the_remote_exactly():
    assert initial_size(800, 600, 1920, 1080, 0) == (800, 600)


# --- keyboard button ---------------------------------------------------------

def test_the_keyboard_button_reports_where_keys_are_going():
    toolbar = bar()
    toolbar.set_keyboard(False)
    assert toolbar.keys_button.label == "Keys: local"
    toolbar.set_keyboard(True)
    assert toolbar.keys_button.label == "Keys: remote"


def test_clicking_the_keyboard_button_reports_its_action():
    toolbar = bar()
    assert toolbar.action_at(toolbar.keys_button.rect.center) == KEYBOARD


def test_a_hidden_bar_reports_no_keyboard_action():
    toolbar = bar(fullscreen=True)
    assert toolbar.action_at(toolbar.keys_button.rect.center) is None


def test_every_button_fits_inside_the_bar():
    for width in (320, 480, 640, 1920):
        toolbar = bar(width=width)
        toolbar.layout(width)
        for button in toolbar.buttons:
            assert toolbar.rect.contains(button.rect), f"{button.label} at {width}"


def test_the_buttons_never_overlap_each_other():
    for width in (320, 480, 1920):
        toolbar = bar(width=width)
        toolbar.layout(width)
        rects = sorted((b.rect for b in toolbar.buttons), key=lambda r: r.x)
        for left, right in zip(rects, rects[1:]):
            assert left.right <= right.x, f"overlap at width {width}"


# --- colour depth button -----------------------------------------------------

def test_the_colour_button_shows_the_current_depth():
    toolbar = bar()
    for bits, expected in ((32, "full"), (16, "16"), (8, "256")):
        toolbar.set_colours(bits)
        assert expected in toolbar.colours_button.label


def test_clicking_the_colour_button_reports_its_action():
    toolbar = bar()
    assert toolbar.action_at(toolbar.colours_button.rect.center) == COLOURS


def test_icon_buttons_keep_their_size_even_in_the_smallest_window():
    narrow = bar(width=320)
    narrow.layout(320)
    wide = bar(width=1920)
    wide.layout(1920)
    assert [b.rect.size for b in narrow.buttons] == [b.rect.size for b in wide.buttons]
    for button in narrow.buttons:
        assert narrow.rect.contains(button.rect), button.label


def test_the_window_cycles_the_depth_and_reports_it():
    """The window owns the current depth and the toolbar label; the session
    hears about the change through the callback so it can renegotiate."""
    import viewer

    seen = []
    window = viewer.Window(64, 48, "cycle-test", colours=32, on_colours=seen.append)
    try:
        assert window.colours == 32
        window.cycle_colours()
        assert window.colours == 16
        assert seen == [16]
        assert "16" in window.toolbar.colours_button.label
    finally:
        pygame.quit()


def test_the_window_starts_at_the_depth_it_is_given():
    import viewer

    window = viewer.Window(64, 48, "start-test", colours=8)
    try:
        assert window.colours == 8
        assert "256" in window.toolbar.colours_button.label
    finally:
        pygame.quit()


def test_the_window_passes_a_refresh_on_to_the_session():
    import viewer

    seen = []
    window = viewer.Window(64, 48, "refresh-test", on_refresh=lambda: seen.append(1))
    try:
        window.refresh_screen()
        assert seen == [1]
    finally:
        pygame.quit()


# --- screen button -----------------------------------------------------------

def test_the_screen_button_reports_its_action():
    toolbar = bar()
    assert toolbar.action_at(toolbar.screen_button.rect.center) == SCREEN


def test_the_screen_button_names_the_choice():
    from viewer import LEFT, RIGHT, SINGLE

    toolbar = bar()
    for choice, expected in ((SINGLE, "single"), (LEFT, "left"), (RIGHT, "right")):
        toolbar.set_screen(choice)
        assert expected in toolbar.screen_button.label.lower()


def test_the_screen_icon_follows_the_choice():
    from viewer import LEFT, RIGHT, SINGLE

    toolbar = bar()
    icons = set()
    for choice in (SINGLE, LEFT, RIGHT, "4480x1440+0+0"):
        toolbar.set_screen(choice)
        icons.add(toolbar.screen_button.icon)
    assert len(icons) == 4


def test_the_window_cycles_the_screen_and_reports_it():
    """Like the depth: the window owns the choice and applies it to the
    pointer at once; the session hears so it can remember it."""
    import viewer

    seen = []
    window = viewer.Window(64, 48, "screen-test", on_screen=seen.append)
    try:
        assert window.screen == viewer.SINGLE and window.layout is None
        window.cycle_screen()
        assert window.screen == viewer.LEFT
        assert window.layout == viewer.DesktopLayout(128, 48, 0, 0)
        assert "left" in window.toolbar.screen_button.label.lower()
        window.cycle_screen()
        window.cycle_screen()
        assert window.screen == viewer.SINGLE and window.layout is None
        assert seen == [viewer.LEFT, viewer.RIGHT, viewer.SINGLE]
    finally:
        pygame.quit()


def test_the_window_starts_on_the_screen_it_is_given():
    import viewer

    window = viewer.Window(64, 48, "screen-start", screen=viewer.RIGHT)
    try:
        assert window.layout == viewer.DesktopLayout(128, 48, 64, 0)
        assert "right" in window.toolbar.screen_button.label.lower()
    finally:
        pygame.quit()


# --- refresh button ----------------------------------------------------------

def test_the_refresh_button_reports_its_action():
    toolbar = bar()
    assert toolbar.action_at(toolbar.refresh_button.rect.center) == REFRESH


# --- paste button ------------------------------------------------------------

def test_the_paste_button_reports_its_action():
    toolbar = bar()
    assert toolbar.action_at(toolbar.paste_button.rect.center) == PASTE


def test_the_toolbar_carries_seven_buttons():
    assert len(bar().buttons) == 7


def test_seven_buttons_still_fit_and_do_not_overlap():
    for width in (320, 640, 1920):
        toolbar = bar(width=width)
        toolbar.layout(width)
        rects = sorted((b.rect for b in toolbar.buttons), key=lambda r: r.x)
        for button in toolbar.buttons:
            assert toolbar.rect.contains(button.rect), (button.label, width)
        for left, right in zip(rects, rects[1:]):
            assert left.right <= right.x, width


# --- icons and tooltips ------------------------------------------------------

def test_every_button_is_an_icon():
    for button in bar().buttons:
        assert button.icon is not None, button.label


def test_the_fullscreen_icon_follows_the_mode():
    assert bar(fullscreen=False).fullscreen_button.icon == "fullscreen"
    assert bar(fullscreen=True).fullscreen_button.icon == "windowed"


def test_the_colour_icon_follows_the_depth():
    toolbar = bar()
    icons = set()
    for bits in (32, 16, 8):
        toolbar.set_colours(bits)
        icons.add(toolbar.colours_button.icon)
    assert len(icons) == 3


def test_resting_on_a_button_hovers_it():
    toolbar = bar()
    toolbar.pointer_moved(toolbar.paste_button.rect.center)
    assert toolbar.hovered is toolbar.paste_button


def test_nothing_is_hovered_off_the_buttons():
    toolbar = bar()
    toolbar.pointer_moved((400, Toolbar.HEIGHT + 50))
    assert toolbar.hovered is None


def test_leaving_the_window_drops_the_hover():
    toolbar = bar()
    toolbar.pointer_moved(toolbar.paste_button.rect.center)
    toolbar.pointer_left()
    assert toolbar.hovered is None


def test_a_hidden_bar_hovers_nothing():
    toolbar = bar(fullscreen=True)
    toolbar.pointer_moved((toolbar.paste_button.rect.centerx, Toolbar.HEIGHT + 50))
    assert toolbar.hovered is None


def test_the_bar_draws_its_icons_and_tooltip():
    pygame.font.init()
    try:
        font = pygame.font.SysFont("dejavusans,liberationsans,arial", 13)
        surface = pygame.Surface((320, 80))
        toolbar = bar(width=320)
        toolbar.set_keyboard(True)
        toolbar.pointer_moved(toolbar.disconnect_button.rect.center)
        toolbar.draw(surface, font)
        # The tooltip sits below the bar, where nothing else draws.
        below = pygame.Rect(0, Toolbar.HEIGHT, 320, 50)
        assert any(
            surface.get_at((x, y))[:3] != (0, 0, 0)
            for x in range(below.left, below.right)
            for y in range(below.top, below.bottom)
        )
    finally:
        pygame.font.quit()
