"""Connect and trust dialog behaviour, independent of how they are drawn."""
from datetime import datetime, timedelta, timezone

import pygame
import pytest

from dialogs import CANCEL, CONNECT, ONCE, QUIT, ConnectDialog, TrustDialog
from security import CertInfo
from store import Store
from viewer import LEFT, RIGHT, SCREENS, SINGLE


def pressed(key, mod=0):
    return pygame.event.Event(pygame.KEYDOWN, {"key": key, "mod": mod, "unicode": ""})


def typed(text):
    return pygame.event.Event(pygame.TEXTINPUT, {"text": text})


def clicked(pos):
    return pygame.event.Event(pygame.MOUSEBUTTONDOWN, {"button": 1, "pos": pos})


@pytest.fixture
def store(tmp_path):
    return Store(root=tmp_path)


def dialog(store, **kwargs):
    return ConnectDialog(store, **kwargs)


# --- submitting and cancelling ----------------------------------------------

def test_enter_submits(store):
    d = dialog(store, host="10.0.0.5", password="pw")
    assert d.handle(pressed(pygame.K_RETURN)) == CONNECT


def test_escape_quits(store):
    assert dialog(store).handle(pressed(pygame.K_ESCAPE)) == QUIT


def test_closing_the_window_quits(store):
    assert dialog(store).handle(pygame.event.Event(pygame.QUIT, {})) == QUIT


def test_clicking_connect_submits(store):
    d = dialog(store, host="10.0.0.5")
    assert d.handle(clicked(d.connect_button.rect.center)) == CONNECT


def test_clicking_quit_quits(store):
    d = dialog(store)
    assert d.handle(clicked(d.quit_button.rect.center)) == QUIT


def test_typing_does_not_submit(store):
    assert dialog(store).handle(typed("1")) is None


# --- gathering what was entered ---------------------------------------------

def test_credentials_come_back_from_the_fields(store):
    d = dialog(store, host="10.0.0.5", port=5901, password="hunter2")
    d.handle(pressed(pygame.K_RETURN))
    assert d.credentials() == ("10.0.0.5", 5901, "hunter2")


def test_typing_into_the_focused_field_changes_it(store):
    d = dialog(store)
    d.handle(typed("10.0.0.5"))
    assert d.credentials()[0] == "10.0.0.5"


def test_password_is_masked_on_screen(store):
    d = dialog(store, password="secret")
    assert set(d.password_field.display()) == {"•"}


def test_a_blank_password_means_none_not_empty(store):
    # Servers offering auth type None must not be sent an empty password.
    d = dialog(store, host="10.0.0.5", password="")
    d.handle(pressed(pygame.K_RETURN))
    assert d.credentials()[2] is None


def test_an_emptied_port_falls_back_to_the_default(store):
    d = dialog(store, host="10.0.0.5", port=5901)
    d.port_field.clear()
    d.handle(pressed(pygame.K_RETURN))
    assert d.credentials()[1] == 5900


# --- validation --------------------------------------------------------------

def test_a_blank_host_does_not_submit_and_explains_why(store):
    d = dialog(store, host="")
    assert d.handle(pressed(pygame.K_RETURN)) is None
    assert "host" in d.error.lower()


def test_an_out_of_range_port_does_not_submit(store):
    d = dialog(store, host="10.0.0.5")
    d.port_field.clear()
    d.port_field.insert("99999")
    assert d.handle(pressed(pygame.K_RETURN)) is None
    assert "port" in d.error.lower()


def test_typing_clears_a_previous_error(store):
    d = dialog(store, host="")
    d.handle(pressed(pygame.K_RETURN))
    assert d.error
    d.handle(typed("1"))
    assert d.error is None


def test_a_connection_failure_can_be_shown_and_keeps_the_host(store):
    # The point of the dialog: a rejected password re-asks instead of exiting.
    d = dialog(store, host="10.0.0.5", password="wrong")
    d.set_error("Authentication rejected")
    assert d.error == "Authentication rejected"
    assert d.credentials()[0] == "10.0.0.5"


# --- focus and clicking ------------------------------------------------------

def test_clicking_a_field_focuses_it(store):
    d = dialog(store)
    d.handle(clicked(d.password_field.rect.center))
    d.handle(typed("x"))
    assert d.password_field.value == "x"


def test_the_host_field_is_focused_initially(store):
    d = dialog(store)
    d.handle(typed("h"))
    assert d.host_field.value == "h"


def test_the_password_is_focused_when_the_host_is_already_known(store):
    # Reconnecting to a remembered host should just want the password.
    d = dialog(store, host="10.0.0.5")
    d.handle(typed("p"))
    assert d.password_field.value == "p"
    assert d.host_field.value == "10.0.0.5"


# --- recent hosts ------------------------------------------------------------

def test_the_most_recent_host_prefills_the_field(store):
    store.remember("10.0.0.9", 5902)
    d = dialog(store)
    assert d.credentials()[0] == "10.0.0.9"
    assert d.credentials()[1] == 5902


def test_an_explicit_host_beats_the_remembered_one(store):
    store.remember("10.0.0.9", 5902)
    d = dialog(store, host="10.0.0.5")
    assert d.credentials()[0] == "10.0.0.5"


def test_down_and_up_cycle_through_remembered_hosts(store):
    store.remember("first", 5900)
    store.remember("second", 5901)
    d = dialog(store)                      # starts on "second", the newest
    d.form.set_focus(0)
    d.handle(pressed(pygame.K_DOWN))
    assert d.credentials()[:2] == ("first", 5900)
    d.handle(pressed(pygame.K_UP))
    assert d.credentials()[:2] == ("second", 5901)


def test_cycling_with_nothing_remembered_is_harmless(store):
    d = dialog(store)
    d.form.set_focus(0)
    d.handle(pressed(pygame.K_DOWN))
    assert d.credentials()[0] == ""


# --- trust dialog ------------------------------------------------------------

def info(**kwargs):
    now = datetime.now(timezone.utc)
    return CertInfo(
        fingerprint="ab" * 32,
        subject="CN=some-host",
        issuer="CN=some-host",
        self_signed=True,
        not_before=now - timedelta(days=1),
        not_after=now + timedelta(days=365),
        **kwargs,
    )


def test_trust_once_is_reported():
    d = TrustDialog(info(), "10.0.0.5")
    assert d.handle(clicked(d.once_button.rect.center)) == ONCE


def test_trust_always_is_reported():
    d = TrustDialog(info(), "10.0.0.5")
    assert d.handle(clicked(d.always_button.rect.center)) == "always"


def test_cancelling_is_reported():
    d = TrustDialog(info(), "10.0.0.5")
    assert d.handle(clicked(d.cancel_button.rect.center)) == CANCEL


def test_escape_cancels_the_trust_prompt():
    assert TrustDialog(info(), "10.0.0.5").handle(pressed(pygame.K_ESCAPE)) == CANCEL


def test_closing_the_trust_window_cancels():
    d = TrustDialog(info(), "10.0.0.5")
    assert d.handle(pygame.event.Event(pygame.QUIT, {})) == CANCEL


def test_enter_trusts_only_for_this_session():
    # Persisting on a bare Enter would be too easy to do by accident.
    d = TrustDialog(info(), "10.0.0.5")
    assert d.handle(pressed(pygame.K_RETURN)) == ONCE


def test_the_fingerprint_is_shown_grouped_for_reading():
    d = TrustDialog(info(), "10.0.0.5")
    assert any(":" in line and "ab:ab" in line for line in d.lines())


def test_a_self_signed_certificate_says_so():
    d = TrustDialog(info(), "10.0.0.5")
    assert any("self-signed" in line.lower() for line in d.lines())


# --- colour depth ------------------------------------------------------------

def test_full_colour_is_selected_by_default(store):
    assert dialog(store).colours == 32


def test_clicking_a_segment_selects_that_depth(store):
    d = dialog(store)
    for bits in (16, 8, 32):
        d.handle(clicked(d.segment_for(bits).rect.center))
        assert d.colours == bits


def test_every_offered_depth_has_a_segment(store):
    from framebuffer import DEPTHS

    d = dialog(store)
    for bits in DEPTHS:
        assert d.segment_for(bits) is not None


def test_the_segments_sit_inside_the_dialog(store):
    from framebuffer import DEPTHS

    d = dialog(store)
    bounds = pygame.Rect(0, 0, *d.SIZE)
    for bits in DEPTHS:
        assert bounds.contains(d.segment_for(bits).rect)


def test_the_segments_do_not_overlap(store):
    from framebuffer import DEPTHS

    d = dialog(store)
    rects = sorted((d.segment_for(b).rect for b in DEPTHS), key=lambda r: r.x)
    for left, right in zip(rects, rects[1:]):
        assert left.right <= right.x


def test_selecting_a_depth_is_not_a_submit(store):
    d = dialog(store, host="10.0.0.5")
    assert d.handle(clicked(d.segment_for(8).rect.center)) is None


def test_the_depth_last_used_with_a_host_is_preselected(store):
    # The point of remembering: a slow machine comes back at its lower depth.
    store.remember("10.0.0.9", 5902, colours=8)
    assert dialog(store).colours == 8


def test_a_host_with_no_remembered_depth_gets_full_colour(store):
    store.remember("10.0.0.9", 5902)
    assert dialog(store).colours == 32


def test_cycling_recent_hosts_brings_each_ones_depth(store):
    store.remember("slow", 5900, colours=8)
    store.remember("fast", 5901, colours=32)
    d = dialog(store)
    assert d.colours == 32
    d.form.set_focus(0)
    d.handle(pressed(pygame.K_DOWN))
    assert d.credentials()[0] == "slow"
    assert d.colours == 8


# --- which remote screen is streamed ------------------------------------------

def test_a_single_screen_is_selected_by_default(store):
    assert dialog(store, host="10.0.0.5").screen == SINGLE


def test_clicking_a_screen_segment_selects_it(store):
    d = dialog(store, host="10.0.0.5")
    assert d.handle(clicked(d.screen_segment_for(LEFT).rect.center)) is None
    assert d.screen == LEFT


def test_the_screen_remembered_for_a_host_is_preselected(store):
    store.remember("10.0.0.9", 5902)
    store.remember_layout("10.0.0.9", 5902, RIGHT)
    assert dialog(store).screen == RIGHT


def test_an_explicit_screen_beats_the_remembered_one(store):
    store.remember_layout("10.0.0.5", 5900, LEFT)
    assert dialog(store, host="10.0.0.5", screen=RIGHT).screen == RIGHT


def test_a_corrupt_remembered_screen_falls_back_to_single(store):
    store.remember_layout("10.0.0.5", 5900, "garbage")
    assert dialog(store, host="10.0.0.5").screen == SINGLE


def test_a_remembered_geometry_is_kept_as_it_is(store):
    store.remember_layout("10.0.0.5", 5900, "4480x1440+0+0")
    assert dialog(store, host="10.0.0.5").screen == "4480x1440+0+0"


def test_cycling_recent_hosts_brings_each_ones_screen(store):
    store.remember("dual", 5900)
    store.remember_layout("dual", 5900, LEFT)
    store.remember("single", 5901)
    d = dialog(store)
    assert d.screen == SINGLE
    d.form.set_focus(0)
    d.handle(pressed(pygame.K_DOWN))
    assert d.screen == LEFT
    d.handle(pressed(pygame.K_UP))
    assert d.screen == SINGLE


def test_the_screen_row_sits_below_the_colour_row_inside_the_dialog(store):
    d = dialog(store)
    bounds = pygame.Rect(0, 0, *d.SIZE)
    colour_bottom = d.segment_for(32).rect.bottom
    rects = [d.screen_segment_for(choice).rect for choice in SCREENS]
    for rect in rects:
        assert bounds.contains(rect)
        assert rect.top > colour_bottom
        assert rect.bottom < d.error_y < d.connect_button.rect.top
    for left, right in zip(rects, rects[1:]):
        assert left.right <= right.x
