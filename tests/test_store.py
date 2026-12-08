"""Trusted certificates and recent hosts on disk."""
import stat

import pytest

from store import Store

FP_A = "a" * 64
FP_B = "b" * 64


@pytest.fixture
def store(tmp_path):
    return Store(root=tmp_path)


# --- known certificates ------------------------------------------------------

def test_unknown_host_has_no_fingerprint(store):
    assert store.fingerprint_for("10.0.0.5", 5900) is None


def test_a_trusted_fingerprint_is_returned(store):
    store.trust("10.0.0.5", 5900, FP_A)
    assert store.fingerprint_for("10.0.0.5", 5900) == FP_A


def test_trust_survives_a_new_store_over_the_same_directory(tmp_path):
    Store(root=tmp_path).trust("10.0.0.5", 5900, FP_A)
    assert Store(root=tmp_path).fingerprint_for("10.0.0.5", 5900) == FP_A


def test_re_trusting_a_host_replaces_the_old_fingerprint(store):
    store.trust("10.0.0.5", 5900, FP_A)
    store.trust("10.0.0.5", 5900, FP_B)
    assert store.fingerprint_for("10.0.0.5", 5900) == FP_B
    assert store.known_hosts_file.read_text().count("10.0.0.5") == 1


def test_the_same_host_on_two_ports_is_two_entries(store):
    store.trust("10.0.0.5", 5900, FP_A)
    store.trust("10.0.0.5", 5901, FP_B)
    assert store.fingerprint_for("10.0.0.5", 5900) == FP_A
    assert store.fingerprint_for("10.0.0.5", 5901) == FP_B


def test_fingerprints_are_stored_normalised(store):
    noisy = ":".join(FP_A[i : i + 2] for i in range(0, 64, 2)).upper()
    store.trust("10.0.0.5", 5900, noisy)
    assert store.fingerprint_for("10.0.0.5", 5900) == FP_A


def test_ipv6_hosts_round_trip_despite_their_colons(store):
    store.trust("fd7a:115c::1", 5900, FP_A)
    assert store.fingerprint_for("fd7a:115c::1", 5900) == FP_A


def test_forgetting_a_host_removes_it(store):
    store.trust("10.0.0.5", 5900, FP_A)
    store.forget("10.0.0.5", 5900)
    assert store.fingerprint_for("10.0.0.5", 5900) is None


def test_blank_and_comment_and_malformed_lines_are_ignored(store):
    store.known_hosts_file.parent.mkdir(parents=True, exist_ok=True)
    store.known_hosts_file.write_text(
        f"# a comment\n\n   \ngarbage-with-no-fingerprint\n10.0.0.5:5900 sha256:{FP_A}\n"
    )
    assert store.fingerprint_for("10.0.0.5", 5900) == FP_A


def test_known_hosts_is_not_world_readable(store):
    store.trust("10.0.0.5", 5900, FP_A)
    mode = stat.S_IMODE(store.known_hosts_file.stat().st_mode)
    assert mode == 0o600, oct(mode)


# --- recent hosts ------------------------------------------------------------

def test_no_recent_hosts_initially(store):
    assert store.recent() == []


def test_remembered_host_comes_back(store):
    store.remember("10.0.0.5", 5900)
    assert store.recent() == [("10.0.0.5", 5900)]


def test_most_recent_host_is_first(store):
    store.remember("a", 5900)
    store.remember("b", 5901)
    assert store.recent() == [("b", 5901), ("a", 5900)]


def test_re_remembering_moves_a_host_to_the_front_without_duplicating(store):
    store.remember("a", 5900)
    store.remember("b", 5900)
    store.remember("a", 5900)
    assert store.recent() == [("a", 5900), ("b", 5900)]


def test_recent_list_is_capped(store):
    for n in range(Store.RECENT_LIMIT + 5):
        store.remember(f"host{n}", 5900)
    recent = store.recent()
    assert len(recent) == Store.RECENT_LIMIT
    assert recent[0] == (f"host{Store.RECENT_LIMIT + 4}", 5900)


def test_recent_ipv6_hosts_round_trip(store):
    store.remember("fd7a:115c::1", 5901)
    assert store.recent() == [("fd7a:115c::1", 5901)]


def test_unreadable_config_directory_is_not_fatal(tmp_path):
    # A store that cannot read or write must degrade to "nothing remembered"
    # rather than stopping the user from connecting.
    blocked = tmp_path / "file-where-a-dir-should-be"
    blocked.write_text("not a directory")
    store = Store(root=blocked)
    assert store.recent() == []
    assert store.fingerprint_for("10.0.0.5", 5900) is None
    store.trust("10.0.0.5", 5900, FP_A)      # must not raise
    store.remember("10.0.0.5", 5900)         # must not raise


# --- remembered colour depth -------------------------------------------------

def test_a_host_with_no_remembered_depth_reports_none(store):
    store.remember("10.0.0.5", 5900)
    assert store.depth_for("10.0.0.5", 5900) is None


def test_a_remembered_depth_comes_back(store):
    store.remember("10.0.0.5", 5900, colours=16)
    assert store.depth_for("10.0.0.5", 5900) == 16


def test_the_depth_is_per_host(store):
    store.remember("slow", 5900, colours=8)
    store.remember("fast", 5900, colours=32)
    assert store.depth_for("slow", 5900) == 8
    assert store.depth_for("fast", 5900) == 32


def test_re_remembering_updates_the_depth(store):
    store.remember("10.0.0.5", 5900, colours=8)
    store.remember("10.0.0.5", 5900, colours=16)
    assert store.depth_for("10.0.0.5", 5900) == 16


def test_a_depth_survives_a_new_store(tmp_path):
    Store(root=tmp_path).remember("10.0.0.5", 5901, colours=8)
    assert Store(root=tmp_path).depth_for("10.0.0.5", 5901) == 8


def test_remembering_a_depth_does_not_disturb_the_recent_list(store):
    store.remember("a", 5900, colours=16)
    store.remember("b", 5901)
    assert store.recent() == [("b", 5901), ("a", 5900)]


def test_old_recent_lines_without_a_depth_still_load(store):
    store.recent_file.parent.mkdir(parents=True, exist_ok=True)
    store.recent_file.write_text("10.0.0.5:5900\n10.0.0.9:5901 8\n")
    assert store.recent() == [("10.0.0.5", 5900), ("10.0.0.9", 5901)]
    assert store.depth_for("10.0.0.5", 5900) is None
    assert store.depth_for("10.0.0.9", 5901) == 8


def test_a_corrupt_depth_is_ignored_rather_than_crashing(store):
    store.recent_file.parent.mkdir(parents=True, exist_ok=True)
    store.recent_file.write_text("10.0.0.5:5900 banana\n")
    assert store.recent() == [("10.0.0.5", 5900)]
    assert store.depth_for("10.0.0.5", 5900) is None


# --- remote desktop layout ---------------------------------------------------

def test_a_host_with_no_layout_reports_none(store):
    assert store.layout_for("10.0.0.5", 5900) is None


def test_a_remembered_layout_comes_back_per_host(store):
    store.remember_layout("10.0.0.5", 5900, "3840x1080+0+0")
    assert store.layout_for("10.0.0.5", 5900) == "3840x1080+0+0"
    assert store.layout_for("10.0.0.5", 5901) is None


def test_a_layout_survives_a_new_store(tmp_path):
    Store(root=tmp_path).remember_layout("h", 5900, "3840x1080+0+0")
    assert Store(root=tmp_path).layout_for("h", 5900) == "3840x1080+0+0"


def test_re_remembering_a_layout_replaces_it(store):
    store.remember_layout("h", 5900, "3840x1080+0+0")
    store.remember_layout("h", 5900, "3840x1200+1920+0")
    assert store.layout_for("h", 5900) == "3840x1200+1920+0"
    assert len(store.layouts_file.read_text().splitlines()) == 1


def test_forgetting_a_layout_removes_only_that_host(store):
    store.remember_layout("a", 5900, "3840x1080+0+0")
    store.remember_layout("b", 5900, "3840x1080+0+0")
    store.remember_layout("a", 5900, None)
    assert store.layout_for("a", 5900) is None
    assert store.layout_for("b", 5900) == "3840x1080+0+0"


def test_layouts_for_ipv6_hosts_round_trip(store):
    store.remember_layout("fd7a:115c::1", 5900, "3840x1080+0+0")
    assert store.layout_for("fd7a:115c::1", 5900) == "3840x1080+0+0"
