"""Asking the desktop to stop consuming its own keyboard shortcuts.

A core X keyboard grab is not enough and is actively harmful: KWin registers
its global shortcuts through XInput2, so Alt+Tab reaches it regardless and it
switches windows locally as well as delivering the keys to us. Measured in
fullscreen, grabbing the keyboard causes the local switch; blocking KDE's
global shortcuts prevents it.
"""
from shortcuts import GlobalShortcuts


class FakeRunner:
    def __init__(self, succeeds=True):
        self.commands = []
        self.succeeds = succeeds

    def __call__(self, command):
        self.commands.append(tuple(command))
        return self.succeeds

    @property
    def arguments(self):
        return [command[-1] for command in self.commands]


def shortcuts(succeeds=True):
    runner = FakeRunner(succeeds)
    return GlobalShortcuts(run=runner), runner


def test_blocking_asks_the_desktop_to_stop_handling_shortcuts():
    manager, runner = shortcuts()
    assert manager.set_blocked(True) is True
    assert runner.arguments == ["true"]
    assert "blockGlobalShortcuts" in " ".join(runner.commands[0])


def test_unblocking_hands_them_back():
    manager, runner = shortcuts()
    manager.set_blocked(True)
    assert manager.set_blocked(False) is False
    assert runner.arguments == ["true", "false"]


def test_blocked_reflects_the_current_state():
    manager, _ = shortcuts()
    assert manager.blocked is False
    manager.set_blocked(True)
    assert manager.blocked is True


def test_repeating_a_request_does_not_repeat_the_call():
    manager, runner = shortcuts()
    manager.set_blocked(True)
    manager.set_blocked(True)
    assert runner.arguments == ["true"]


def test_a_desktop_that_cannot_block_reports_failure():
    # Not KDE, or kglobalaccel absent: the caller must know it did not work
    # rather than believing keystrokes are going to the remote.
    manager, _ = shortcuts(succeeds=False)
    assert manager.set_blocked(True) is False
    assert manager.blocked is False


def test_release_always_sends_an_unblock_even_when_not_blocked():
    # Belt and braces for shutdown: a desktop left with its shortcuts blocked
    # is unusable, so never skip the unblock on the assumption of clean state.
    manager, runner = shortcuts()
    manager.release()
    assert runner.arguments == ["false"]


def test_release_clears_the_blocked_state():
    manager, _ = shortcuts()
    manager.set_blocked(True)
    manager.release()
    assert manager.blocked is False


def test_release_is_idempotent():
    manager, runner = shortcuts()
    manager.release()
    manager.release()
    assert runner.arguments == ["false", "false"]


def test_a_failed_release_still_forgets_the_block():
    # If we cannot talk to the desktop there is nothing more we can do, and
    # claiming shortcuts are still blocked would be wrong.
    manager, _ = shortcuts(succeeds=False)
    manager._blocked = True
    manager.release()
    assert manager.blocked is False


def test_the_command_targets_kglobalaccel():
    manager, runner = shortcuts()
    manager.set_blocked(True)
    joined = " ".join(runner.commands[0])
    assert "org.kde.kglobalaccel" in joined
    assert "/kglobalaccel" in joined


def test_main_hands_shortcuts_back_at_both_ends_even_if_connecting_fails():
    """The block is desktop-wide and not reference-counted, so it is released
    on the way in as well as out: on the way in to clear whatever a previous
    crash left behind, on the way out because we took it."""
    import vnc_client

    calls = []
    original = vnc_client._reset_global_shortcuts
    vnc_client._reset_global_shortcuts = lambda: calls.append(1)
    try:
        # Port 1 refuses immediately, so this returns without a window.
        status = vnc_client.main(["127.0.0.1", "-p", "1", "--password", "x"])
    finally:
        vnc_client._reset_global_shortcuts = original
    assert status == 1
    assert len(calls) >= 2, f"expected a release at entry and exit, got {len(calls)}"
