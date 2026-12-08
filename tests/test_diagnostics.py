"""A small session log, so "it does not work" can become evidence.

Deliberately records what happened and never what was copied: a log holding
clipboard contents would sooner or later hold a password.
"""
import pytest

from diagnostics import SessionLog


@pytest.fixture
def log(tmp_path):
    return SessionLog(tmp_path / "session.log")


def test_a_line_is_written(log):
    log.write("connected")
    assert "connected" in log.path.read_text()


def test_lines_are_timestamped(log):
    log.write("hello")
    first = log.path.read_text().splitlines()[0]
    assert first.startswith("["), first
    assert "hello" in first


def test_each_session_starts_a_fresh_log(tmp_path):
    path = tmp_path / "session.log"
    first = SessionLog(path)
    first.write("from the old session")
    second = SessionLog(path)
    second.write("from the new one")
    text = path.read_text()
    assert "old session" not in text
    assert "new one" in text


def test_the_log_cannot_grow_without_bound(tmp_path):
    log = SessionLog(tmp_path / "session.log", max_lines=5)
    for index in range(50):
        log.write(f"line {index}")
    lines = log.path.read_text().splitlines()
    assert len(lines) <= 6, len(lines)
    assert "truncated" in lines[-1].lower()


def test_an_unwritable_location_is_not_fatal(tmp_path):
    blocked = tmp_path / "not-a-directory"
    blocked.write_text("in the way")
    log = SessionLog(blocked / "session.log")
    log.write("this must not raise")


def test_clipboard_events_record_sizes_and_never_contents(log):
    log.clipboard_sent("hunter2 the password")
    log.clipboard_received("secret from the remote")
    log.clipboard_unchanged()
    text = log.path.read_text()
    assert "hunter2" not in text
    assert "secret" not in text
    assert "20" in text, "the length of what was sent should be recorded"
    assert "22" in text


def test_a_refused_clipboard_is_recorded_with_the_reason(log):
    log.clipboard_skipped("too large")
    assert "too large" in log.path.read_text()


def test_the_log_says_where_it_is(log):
    assert str(log.path) in log.describe()
