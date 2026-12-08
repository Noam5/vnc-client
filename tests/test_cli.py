"""Target resolution and password sourcing."""
import pytest

from store import Store
from vnc_client import _screen, build_parser, resolve_password, split_target
from viewer import LEFT, RIGHT, SINGLE


def test_bare_host_gets_the_default_vnc_port():
    assert split_target("10.0.0.5", None) == ("10.0.0.5", 5900)


def test_port_can_be_appended_to_the_host():
    assert split_target("10.0.0.5:5901", None) == ("10.0.0.5", 5901)


def test_explicit_port_flag_wins_over_the_default():
    assert split_target("10.0.0.5", 5902) == ("10.0.0.5", 5902)


def test_explicit_port_flag_overrides_a_port_in_the_host():
    assert split_target("10.0.0.5:5901", 5902) == ("10.0.0.5", 5902)


def test_display_number_shorthand_is_offset_from_5900():
    # ":1" is the conventional way to name the second display.
    assert split_target("10.0.0.5::1", None) == ("10.0.0.5", 5901)


def test_bracketed_ipv6_literal_keeps_its_colons():
    assert split_target("[fd7a:115c::1]", None) == ("fd7a:115c::1", 5900)


def test_bracketed_ipv6_literal_with_a_port():
    assert split_target("[fd7a:115c::1]:5901", None) == ("fd7a:115c::1", 5901)


def test_non_numeric_suffix_is_not_mistaken_for_a_port():
    with pytest.raises(ValueError):
        split_target("10.0.0.5:vnc", None)


def test_explicit_password_is_used_as_given():
    assert resolve_password("hunter2", env={}, prompt=None) == "hunter2"


def test_environment_password_is_used_when_no_flag_given():
    assert resolve_password(None, env={"VNC_PASSWORD": "fromenv"}, prompt=None) == "fromenv"


def test_flag_takes_precedence_over_the_environment():
    assert resolve_password("flag", env={"VNC_PASSWORD": "fromenv"}, prompt=None) == "flag"


def test_falls_back_to_prompting():
    assert resolve_password(None, env={}, prompt=lambda: "typed") == "typed"


def test_blank_prompt_means_no_password_rather_than_an_empty_one():
    # Servers offering auth type None must not be sent an empty password.
    assert resolve_password(None, env={}, prompt=lambda: "") is None


# --- colour depth ------------------------------------------------------------

def parse(args):
    return build_parser().parse_args(args)


def test_full_colour_is_the_default():
    assert parse(["10.0.0.5"]).colours == 32


def test_a_lower_depth_can_be_asked_for():
    assert parse(["10.0.0.5", "--colours", "16"]).colours == 16
    assert parse(["10.0.0.5", "--colours", "8"]).colours == 8


def test_the_american_spelling_works_too():
    assert parse(["10.0.0.5", "--colors", "8"]).colours == 8


def test_a_depth_we_cannot_decode_is_rejected():
    import pytest

    with pytest.raises(SystemExit):
        parse(["10.0.0.5", "--colours", "24"])


# --- which remote screen is streamed ------------------------------------------

def test_no_remote_screen_choice_by_default():
    assert parse(["10.0.0.5"]).remote_screen is None


def test_a_remote_screen_choice_is_parsed():
    assert parse(["10.0.0.5", "--remote-screen", "left"]).remote_screen == LEFT


def test_an_exact_remote_desktop_geometry_is_accepted():
    args = parse(["10.0.0.5", "--remote-screen", "4480x1440"])
    assert args.remote_screen == "4480x1440+0+0"


def test_a_malformed_remote_screen_is_a_usage_error():
    with pytest.raises(SystemExit):
        parse(["10.0.0.5", "--remote-screen", "wide"])


def test_a_screen_chosen_once_is_remembered_for_that_host(tmp_path):
    store = Store(root=tmp_path)
    assert _screen("h", 5900, LEFT, store) == LEFT
    assert _screen("h", 5900, None, store) == LEFT
    assert _screen("other", 5900, None, store) == SINGLE


def test_choosing_single_forgets_a_remembered_screen(tmp_path):
    store = Store(root=tmp_path)
    _screen("h", 5900, RIGHT, store)
    assert _screen("h", 5900, SINGLE, store) == SINGLE
    assert store.layout_for("h", 5900) is None


def test_a_corrupt_remembered_screen_is_ignored(tmp_path):
    store = Store(root=tmp_path)
    store.remember_layout("h", 5900, "garbage")
    assert _screen("h", 5900, None, store) == SINGLE
