"""Aspect-preserving fit of the remote framebuffer into the local window,
and the reverse mapping used to place the remote pointer."""

import pytest

from viewer import (
    LEFT, RIGHT, SINGLE, DesktopLayout, fit_rect, next_screen, parse_screen,
    screen_layout, to_remote,
)


def test_exact_size_match_fills_window():
    assert fit_rect(1920, 1080, 1920, 1080) == (0, 0, 1920, 1080)


def test_scales_down_preserving_aspect():
    assert fit_rect(1920, 1080, 960, 540) == (0, 0, 960, 540)


def test_scales_up_to_fill_larger_window():
    assert fit_rect(640, 480, 1280, 960) == (0, 0, 1280, 960)


def test_window_wider_than_remote_letterboxes_horizontally():
    # 1:1 remote in a 2:1 window is height-constrained, with equal side bars.
    assert fit_rect(1000, 1000, 800, 400) == (200, 0, 400, 400)


def test_window_taller_than_remote_letterboxes_vertically():
    assert fit_rect(1000, 1000, 400, 800) == (0, 200, 400, 400)


def test_odd_leftover_pixel_does_not_overflow_the_window():
    # 801 wide leaves 401 slack; floor division must keep x + w <= 801.
    x, y, w, h = fit_rect(1000, 1000, 801, 400)
    assert x + w <= 801 and y + h <= 400


def test_top_left_of_image_maps_to_remote_origin():
    rect = (200, 0, 400, 400)
    assert to_remote((200, 0), rect, 1000, 1000) == (0, 0)


def test_centre_of_image_maps_to_centre_of_remote():
    rect = (200, 0, 400, 400)
    assert to_remote((400, 200), rect, 1000, 1000) == (500, 500)


def test_bottom_right_pixel_stays_inside_the_framebuffer():
    # Must not return 1000, which would be off the end of a 1000px buffer.
    rect = (200, 0, 400, 400)
    assert to_remote((599, 399), rect, 1000, 1000) == (997, 997)


def test_click_in_letterbox_bar_maps_to_nothing():
    rect = (200, 0, 400, 400)
    assert to_remote((50, 200), rect, 1000, 1000) is None
    assert to_remote((700, 200), rect, 1000, 1000) is None


# --- a streamed screen inside a larger remote desktop -------------------------


def test_layout_parses_size_and_offset():
    assert DesktopLayout.parse("3840x1080+1920+0") == DesktopLayout(3840, 1080, 1920, 0)


def test_layout_offset_defaults_to_the_origin():
    assert DesktopLayout.parse("3840x1080") == DesktopLayout(3840, 1080, 0, 0)


def test_layout_round_trips_through_its_text_form():
    layout = DesktopLayout(3840, 1200, 0, 120)
    assert DesktopLayout.parse(str(layout)) == layout


@pytest.mark.parametrize("spec", ["", "3840", "3840x", "0x1080", "3840x1080+5", "ax1080"])
def test_malformed_layouts_are_rejected(spec):
    with pytest.raises(ValueError):
        DesktopLayout.parse(spec)


def test_left_screen_of_a_double_width_desktop_halves_x_only():
    # krfb scales the framebuffer coordinate across the whole desktop, so the
    # middle of the left screen has to be sent as a quarter of the way across.
    layout = DesktopLayout(3840, 1080, 0, 0)
    assert layout.place((960, 540), 1920, 1080) == (480, 540)
    assert layout.place((0, 0), 1920, 1080) == (0, 0)


def test_right_screen_of_a_double_width_desktop_is_offset_into_the_right_half():
    layout = DesktopLayout(3840, 1080, 1920, 0)
    assert layout.place((0, 0), 1920, 1080) == (960, 0)
    assert layout.place((1919, 1079), 1920, 1080) == (1919, 1079)


def test_a_taller_neighbour_scales_y_as_well():
    layout = DesktopLayout(3840, 1200, 0, 0)
    assert layout.place((0, 1079), 1920, 1080) == (0, 1079 * 1080 // 1200)


def test_a_layout_matching_the_framebuffer_changes_nothing():
    layout = DesktopLayout(1920, 1080)
    assert layout.place((1234, 567), 1920, 1080) == (1234, 567)


# --- choosing the streamed screen ---------------------------------------------

def test_a_single_screen_needs_no_correction():
    assert screen_layout(SINGLE, 1920, 1080) is None


def test_left_of_two_assumes_a_matching_neighbour_on_the_right():
    assert screen_layout(LEFT, 1920, 1080) == DesktopLayout(3840, 1080, 0, 0)


def test_right_of_two_assumes_a_matching_neighbour_on_the_left():
    assert screen_layout(RIGHT, 1920, 1080) == DesktopLayout(3840, 1080, 1920, 0)


def test_an_exact_geometry_is_used_as_given():
    assert screen_layout("4480x1440+0+0", 1920, 1080) == DesktopLayout(4480, 1440)


def test_screen_choices_are_normalised():
    assert parse_screen(" Left ") == LEFT
    assert parse_screen("4480x1440") == "4480x1440+0+0"


def test_an_unknown_screen_choice_is_rejected():
    with pytest.raises(ValueError):
        parse_screen("middle")


def test_the_screen_choices_cycle_single_left_right():
    assert [next_screen(c) for c in (SINGLE, LEFT, RIGHT)] == [LEFT, RIGHT, SINGLE]


def test_cycling_from_an_exact_geometry_starts_over_at_single():
    assert next_screen("4480x1440+0+0") == SINGLE
