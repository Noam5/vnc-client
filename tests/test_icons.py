"""The toolbar icons render, at any size, without a display."""
import pygame
import pytest

import icons


NAMES = ["fullscreen", "windowed", "keyboard", "refresh", "paste", "disconnect"] + [
    icons.colours_icon(bits) for bits in (32, 16, 8)
] + [icons.screen_icon(choice) for choice in ("single", "left", "right", "4480x1440+0+0")]


@pytest.mark.parametrize("name", NAMES)
def test_each_icon_renders_something(name):
    icon = icons.render(name, 16, (255, 255, 255))
    assert icon.get_size() == (16, 16)
    assert any(
        icon.get_at((x, y)).a > 0 for x in range(16) for y in range(16)
    ), f"{name} came out blank"


def test_icons_leave_their_background_transparent():
    icon = icons.render("fullscreen", 16, (255, 255, 255))
    assert icon.get_at((8, 8)).a == 0, "the centre of the brackets is empty"


def test_rendered_icons_are_reused():
    assert icons.render("paste", 16, (1, 2, 3)) is icons.render("paste", 16, (1, 2, 3))


def test_the_depths_draw_differently():
    a = pygame.image.tobytes(icons.render(icons.colours_icon(32), 16, (0, 0, 0)), "RGBA")
    b = pygame.image.tobytes(icons.render(icons.colours_icon(8), 16, (0, 0, 0)), "RGBA")
    assert a != b
