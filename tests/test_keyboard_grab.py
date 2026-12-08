"""When the keyboard should be grabbed so Alt+Tab reaches the remote.

A grab is what stops the local window manager from swallowing Alt+Tab. It is
only wanted in fullscreen, where the session already owns the screen, so
windowed mode keeps local window switching working.
"""
from viewer import KeyboardGrab


class FakeGrabber:
    """Stands in for pygame's keyboard grab; records and can refuse."""

    def __init__(self, succeeds=True):
        self.calls = []
        self.succeeds = succeeds
        self.state = False

    def __call__(self, wanted):
        self.calls.append(wanted)
        self.state = wanted and self.succeeds
        return self.state


def grab(fullscreen=False, focused=True, succeeds=True):
    grabber = FakeGrabber(succeeds)
    keyboard = KeyboardGrab(apply=grabber)
    keyboard.set_focused(focused)
    keyboard.set_fullscreen(fullscreen)
    return keyboard, grabber


# --- policy ------------------------------------------------------------------

def test_windowed_mode_leaves_the_keyboard_alone():
    keyboard, _ = grab(fullscreen=False)
    assert keyboard.wanted is False


def test_fullscreen_grabs_the_keyboard():
    keyboard, _ = grab(fullscreen=True)
    assert keyboard.wanted is True


def test_an_unfocused_window_never_grabs():
    # The grab only takes when the window holds keyboard focus, and holding it
    # while unfocused would steal keys from whatever the user switched to.
    keyboard, _ = grab(fullscreen=True, focused=False)
    assert keyboard.wanted is False


def test_losing_focus_releases_the_grab():
    keyboard, grabber = grab(fullscreen=True)
    assert grabber.state is True
    keyboard.set_focused(False)
    assert grabber.state is False


def test_regaining_focus_reapplies_the_grab():
    # SDL only establishes the grab while focused, so it has to be re-applied
    # rather than set once at startup.
    keyboard, grabber = grab(fullscreen=True)
    keyboard.set_focused(False)
    keyboard.set_focused(True)
    assert grabber.state is True


def test_leaving_fullscreen_releases_the_grab():
    keyboard, grabber = grab(fullscreen=True)
    keyboard.set_fullscreen(False)
    assert grabber.state is False


# --- manual override ---------------------------------------------------------

def test_the_override_can_grab_in_windowed_mode():
    keyboard, grabber = grab(fullscreen=False)
    keyboard.toggle()
    assert keyboard.wanted is True
    assert grabber.state is True


def test_the_override_can_release_in_fullscreen():
    keyboard, grabber = grab(fullscreen=True)
    keyboard.toggle()
    assert keyboard.wanted is False
    assert grabber.state is False


def test_toggling_twice_returns_to_the_previous_state():
    keyboard, _ = grab(fullscreen=True)
    keyboard.toggle()
    keyboard.toggle()
    assert keyboard.wanted is True


def test_changing_mode_forgets_the_override():
    # Entering or leaving fullscreen re-establishes that mode's default, so an
    # override does not silently persist into a mode where it makes no sense.
    keyboard, _ = grab(fullscreen=False)
    keyboard.toggle()
    assert keyboard.wanted is True
    keyboard.set_fullscreen(True)
    keyboard.set_fullscreen(False)
    assert keyboard.wanted is False


def test_focus_changes_do_not_forget_the_override():
    keyboard, _ = grab(fullscreen=False)
    keyboard.toggle()
    keyboard.set_focused(False)
    keyboard.set_focused(True)
    assert keyboard.wanted is True


# --- reporting ---------------------------------------------------------------

def test_active_reflects_what_actually_happened_not_what_was_asked():
    # A grab can be refused; the toolbar must not claim otherwise.
    keyboard, _ = grab(fullscreen=True, succeeds=False)
    assert keyboard.wanted is True
    assert keyboard.active is False


def test_active_is_true_once_the_grab_takes():
    keyboard, _ = grab(fullscreen=True)
    assert keyboard.active is True


def test_redundant_state_changes_do_not_re_apply_the_grab():
    keyboard, grabber = grab(fullscreen=True)
    before = len(grabber.calls)
    keyboard.set_fullscreen(True)
    keyboard.set_focused(True)
    assert len(grabber.calls) == before


# --- how the handover is actually performed ----------------------------------

from shortcuts import GlobalShortcuts  # noqa: E402
from viewer import KeyboardHandover  # noqa: E402


class FakeRunner:
    def __init__(self, succeeds=True):
        self.succeeds = succeeds
        self.calls = []

    def __call__(self, command):
        self.calls.append(command[-1])
        return self.succeeds


def handover(desktop_can_block=True):
    runner = FakeRunner(desktop_can_block)
    grabs = []

    def grab(wanted):
        grabs.append(wanted)
        return wanted

    return KeyboardHandover(GlobalShortcuts(run=runner), grab), runner, grabs


def test_blocking_desktop_shortcuts_is_preferred():
    apply, runner, grabs = handover()
    assert apply(True) is True
    assert runner.calls == ["true"]


def test_a_keyboard_grab_is_not_taken_when_blocking_works():
    # Measured: in fullscreen a core keyboard grab makes KWin switch the local
    # window as well, which is the bug this replaces. Never do both.
    apply, _, grabs = handover()
    apply(True)
    assert grabs == [], "a keyboard grab alongside the block reintroduces the bug"


def test_a_keyboard_grab_is_the_fallback_elsewhere():
    # On a desktop with no kglobalaccel, a core grab is the best available.
    apply, _, grabs = handover(desktop_can_block=False)
    assert apply(True) is True
    assert grabs == [True]


def test_the_fallback_reports_what_the_grab_achieved():
    shortcuts = GlobalShortcuts(run=FakeRunner(False))
    apply = KeyboardHandover(shortcuts, lambda wanted: False)
    assert apply(True) is False


def test_releasing_both_unblocks_and_ungrabs():
    apply, runner, grabs = handover()
    apply(True)
    apply.release()
    assert runner.calls == ["true", "false"]
    assert grabs == [False]
