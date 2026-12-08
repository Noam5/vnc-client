"""Keeping the two clipboards in step without letting them echo each other.

RFB cut text is Latin-1 with LF-only line endings (RFC 6143 7.5.6), so text is
normalised on the way out and anything outside Latin-1 cannot be carried.
"""
import pytest

from clipboard import ClipboardSync


class FakeLocal:
    """Stands in for the desktop clipboard."""

    def __init__(self, text=None):
        self.text = text
        self.writes = []

    def read(self):
        return self.text

    def write(self, text):
        self.text = text
        self.writes.append(text)


def sync(local_text=None, max_bytes=64 * 1024):
    local = FakeLocal(local_text)
    sent = []
    return ClipboardSync(local, sent.append, max_bytes=max_bytes), local, sent


# --- local to remote ---------------------------------------------------------

def test_nothing_is_sent_when_the_clipboard_has_not_changed():
    clipboard, local, sent = sync("unchanged")
    assert clipboard.poll() is False
    assert sent == []


def test_whatever_was_already_on_the_clipboard_is_not_blasted_at_connect():
    # Connecting should not push the contents of an old copy to the remote.
    clipboard, local, sent = sync("copied before connecting")
    clipboard.poll()
    assert sent == []


def test_a_new_local_copy_is_sent():
    clipboard, local, sent = sync("old")
    local.text = "new"
    assert clipboard.poll() is True
    assert sent == ["new"]


def test_line_endings_are_normalised_to_bare_linefeeds():
    clipboard, local, sent = sync()
    local.text = "one\r\ntwo\rthree"
    clipboard.poll()
    assert sent == ["one\ntwo\nthree"]


def test_characters_outside_latin1_are_replaced_rather_than_crashing():
    clipboard, local, sent = sync()
    local.text = "café 你好 \U0001f600"
    clipboard.poll()
    assert len(sent) == 1
    assert sent[0].startswith("café ")
    assert "你" not in sent[0]


def test_an_empty_clipboard_is_not_sent():
    clipboard, local, sent = sync("something")
    local.text = ""
    assert clipboard.poll() is False
    assert sent == []


def test_an_enormous_clipboard_is_dropped_rather_than_flooding_the_link():
    clipboard, local, sent = sync(max_bytes=32)
    local.text = "x" * 100
    assert clipboard.poll() is False
    assert sent == []


def test_a_clipboard_at_the_limit_still_goes():
    clipboard, local, sent = sync(max_bytes=32)
    local.text = "x" * 32
    assert clipboard.poll() is True


# --- remote to local ---------------------------------------------------------

def test_text_from_the_remote_reaches_the_local_clipboard():
    clipboard, local, sent = sync()
    assert clipboard.receive("from the remote") is True
    assert local.text == "from the remote"


def test_the_same_remote_text_twice_is_only_applied_once():
    clipboard, local, sent = sync()
    clipboard.receive("same")
    assert clipboard.receive("same") is False
    assert local.writes == ["same"]


# --- the loop ----------------------------------------------------------------

def test_text_received_from_the_remote_is_not_sent_straight_back():
    """The bug this exists to prevent: writing the remote's text locally makes
    our own poller see a change and bounce it back forever."""
    clipboard, local, sent = sync("original")
    clipboard.receive("from the remote")
    assert clipboard.poll() is False
    assert sent == []


def test_our_own_text_coming_back_is_not_re_applied_locally():
    clipboard, local, sent = sync("old")
    local.text = "ours"
    clipboard.poll()
    assert sent == ["ours"]
    assert clipboard.receive("ours") is False
    assert local.writes == [], "no need to rewrite what is already there"


def test_a_genuine_local_change_after_a_remote_one_still_goes():
    clipboard, local, sent = sync()
    clipboard.receive("theirs")
    local.text = "mine"
    assert clipboard.poll() is True
    assert sent == ["mine"]


def test_a_genuine_remote_change_after_a_local_one_still_arrives():
    clipboard, local, sent = sync()
    local.text = "mine"
    clipboard.poll()
    assert clipboard.receive("theirs") is True
    assert local.text == "theirs"


def test_a_local_clipboard_that_cannot_be_read_is_tolerated():
    # Reading can fail outright on some desktops; that must not stop a session.
    clipboard, local, sent = sync("start")

    def boom():
        raise RuntimeError("no clipboard here")

    local.read = boom
    assert clipboard.poll() is False


def test_a_local_clipboard_that_cannot_be_written_is_tolerated():
    clipboard, local, sent = sync()

    def boom(text):
        raise RuntimeError("read-only clipboard")

    local.write = boom
    assert clipboard.receive("text") is False


# --- what gets recorded ------------------------------------------------------

class FakeLog:
    def __init__(self):
        self.messages = []

    def write(self, message):
        self.messages.append(message)

    def clipboard_sent(self, text):
        self.messages.append(f"sent {len(text)}")

    def clipboard_received(self, text):
        self.messages.append(f"received {len(text)}")

    def clipboard_skipped(self, reason):
        self.messages.append(f"skipped: {reason}")

    @property
    def joined(self):
        return " | ".join(self.messages)


def logged(local_text=None, max_bytes=64 * 1024):
    local = FakeLocal(local_text)
    sent, log = [], FakeLog()
    return ClipboardSync(local, sent.append, max_bytes=max_bytes, log=log), local, sent, log


def test_whether_the_local_clipboard_is_readable_is_recorded():
    _, _, _, log = logged("readable")
    assert "readable" in log.joined.lower()


def test_sending_is_recorded_by_size():
    clipboard, local, sent, log = logged("old")
    local.text = "twelve chars"
    clipboard.poll()
    assert "sent 12" in log.joined


def test_re_copying_the_remotes_own_text_is_recognised_as_an_echo():
    # Straight after receive() the local text simply has not changed, so the
    # echo guard is not what stops it. This is the path that does reach it:
    # the user copies something else, then copies the remote's text again.
    clipboard, local, sent, log = logged("start")
    clipboard.receive("from the remote")
    local.text = "something else"
    clipboard.poll()
    local.text = "from the remote"
    assert clipboard.poll() is False
    assert "skipped" in log.joined
    assert sent == ["something else"]


def test_an_oversized_clipboard_says_why_it_was_dropped():
    clipboard, local, sent, log = logged(max_bytes=8)
    local.text = "far too long to send"
    clipboard.poll()
    assert "skipped" in log.joined
    assert "large" in log.joined.lower()


def test_receiving_is_recorded_by_size():
    clipboard, local, sent, log = logged()
    clipboard.receive("sixteen chars!!!")
    assert "received 16" in log.joined


def test_the_log_never_sees_the_clipboard_contents():
    clipboard, local, sent, log = logged("old")
    local.text = "correct-horse-battery-staple"
    clipboard.poll()
    clipboard.receive("hunter2")
    assert "correct-horse" not in log.joined
    assert "hunter2" not in log.joined
