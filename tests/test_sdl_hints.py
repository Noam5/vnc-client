"""SDL behaviour the client overrides before pygame starts."""
import os


def test_fullscreen_is_not_minimized_when_focus_is_lost():
    """pygame's FULLSCREEN is SDL's exclusive fullscreen, which SDL minimizes
    on every focus loss by default so the desktop video mode can be restored.
    We never change the mode, so it only sends the viewer to the taskbar on
    each Alt+Tab or click elsewhere."""
    import vnc_client  # noqa: F401  (sets the hint on import)

    assert os.environ.get("SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS") == "0"
