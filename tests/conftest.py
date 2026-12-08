import os

# Both must precede the first pygame import: one silences the startup banner,
# the other lets tests open a window without a display.
os.environ.setdefault("PYGAME_HIDE_SUPPORT_PROMPT", "1")
os.environ.setdefault("SDL_VIDEODRIVER", "dummy")


import gc

import pytest


@pytest.fixture(autouse=True)
def _collect_after_each_test():
    """Force collection between tests so a leaked socket fails the test that
    leaked it, rather than whichever test happens to be running when the
    garbage collector gets round to it."""
    yield
    gc.collect()
