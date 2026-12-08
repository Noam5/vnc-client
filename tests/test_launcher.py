"""The desktop entry, the icon artwork, and installing/removing both."""
import os
import shutil
import stat
import subprocess
import sys

import pytest

import launcher

VALIDATE = shutil.which("desktop-file-validate")


# --- desktop entry -----------------------------------------------------------

def entry(command=("/opt/app/python", "/opt/app/vnc_client.py")):
    return launcher.desktop_entry(list(command))


def test_the_entry_declares_itself_an_application():
    text = entry()
    assert text.startswith("[Desktop Entry]")
    assert "Type=Application" in text


def test_the_entry_runs_the_given_command():
    assert "Exec=/opt/app/python /opt/app/vnc_client.py" in entry()


def test_the_entry_does_not_ask_for_a_terminal():
    # A GUI app launched with Terminal=true opens a stray console window.
    assert "Terminal=false" in entry()


def test_the_icon_is_referenced_by_theme_name_not_by_path():
    # A themed name lets the launcher pick the right size; a path cannot.
    assert f"Icon={launcher.ICON_NAME}\n" in entry()
    assert "Icon=/" not in entry()


def test_the_entry_is_filed_under_network_remote_access():
    assert "Categories=Network;RemoteAccess;" in entry()


def test_the_entry_names_the_window_class_so_the_taskbar_matches_it():
    # Without this KDE shows a generic icon for the running window.
    assert f"StartupWMClass={launcher.WM_CLASS}" in entry()


def test_a_command_path_containing_spaces_is_quoted():
    # Exec is a list, not a string: "/home/a b/python /home/a b/x.py" cannot be
    # split back into arguments unambiguously.
    text = launcher.desktop_entry(["/home/a b/python", "/home/a b/vnc_client.py"])
    assert 'Exec="/home/a b/python" "/home/a b/vnc_client.py"' in text


def test_a_plain_command_is_left_unquoted():
    assert "Exec=/usr/bin/python /opt/vnc_client.py" in launcher.desktop_entry(
        ["/usr/bin/python", "/opt/vnc_client.py"]
    )


def test_the_entry_ends_with_a_newline():
    assert entry().endswith("\n")


@pytest.mark.skipif(VALIDATE is None, reason="desktop-file-validate not installed")
def test_the_entry_passes_the_freedesktop_validator(tmp_path):
    path = tmp_path / f"{launcher.ICON_NAME}.desktop"
    path.write_text(entry())
    result = subprocess.run([VALIDATE, str(path)], capture_output=True, text=True)
    assert result.returncode == 0, result.stdout + result.stderr


# --- artwork -----------------------------------------------------------------

def test_the_icon_is_rgba_at_the_requested_size():
    image = launcher.icon_image(64)
    assert image.size == (64, 64)
    assert image.mode == "RGBA"


def test_the_corners_are_transparent_so_the_bezel_looks_rounded():
    image = launcher.icon_image(256)
    for corner in ((0, 0), (255, 0), (0, 255), (255, 255)):
        assert image.getpixel(corner)[3] == 0, corner


def test_the_middle_of_the_screen_is_opaque_and_blue():
    r, g, b, a = launcher.icon_image(256).getpixel((128, 110))
    assert a == 255
    assert b > r and b > g, f"expected a blue screen, got {(r, g, b)}"


def test_the_cursor_is_lighter_than_the_screen_behind_it():
    image = launcher.icon_image(512)
    screen = image.getpixel((150, 200))
    cursor = image.getpixel(launcher.cursor_probe_point(512))
    assert sum(cursor[:3]) > sum(screen[:3]) + 120, (screen, cursor)


def test_the_smallest_size_still_draws_something():
    import numpy as np

    alpha = np.array(launcher.icon_image(16))[:, :, 3]
    opaque = int((alpha > 0).sum())
    assert opaque > 40, f"only {opaque} of 256 pixels drawn"


def test_the_svg_is_scalable_and_well_formed():
    import xml.etree.ElementTree as ET

    svg = launcher.icon_svg()
    root = ET.fromstring(svg)
    assert root.tag.endswith("svg")
    assert root.get("viewBox"), "a scalable icon needs a viewBox"


# --- install and remove ------------------------------------------------------

def installed(root):
    return sorted(p.relative_to(root).as_posix() for p in root.rglob("*") if p.is_file())


def test_installing_writes_the_entry_and_every_icon_size(tmp_path):
    launcher.install(root=tmp_path, command=["/x/python", "/x/vnc_client.py"])
    files = installed(tmp_path)
    assert f"applications/{launcher.ICON_NAME}.desktop" in files
    for size in launcher.ICON_SIZES:
        assert f"icons/hicolor/{size}x{size}/apps/{launcher.ICON_NAME}.png" in files
    assert f"icons/hicolor/scalable/apps/{launcher.ICON_NAME}.svg" in files


def test_the_installed_entry_is_readable_but_not_executable(tmp_path):
    launcher.install(root=tmp_path, command=["/x/python", "/x/vnc_client.py"])
    path = tmp_path / "applications" / f"{launcher.ICON_NAME}.desktop"
    assert stat.S_IMODE(path.stat().st_mode) == 0o644


def test_installing_twice_is_harmless(tmp_path):
    first = launcher.install(root=tmp_path, command=["/x/python", "/x/y.py"])
    second = launcher.install(root=tmp_path, command=["/x/python", "/x/y.py"])
    assert first == second


def test_uninstalling_removes_everything_it_installed(tmp_path):
    launcher.install(root=tmp_path, command=["/x/python", "/x/y.py"])
    launcher.uninstall(root=tmp_path)
    assert installed(tmp_path) == []


def test_uninstalling_leaves_other_peoples_files_alone(tmp_path):
    stranger = tmp_path / "applications" / "someone-else.desktop"
    stranger.parent.mkdir(parents=True)
    stranger.write_text("[Desktop Entry]\n")
    launcher.install(root=tmp_path, command=["/x/python", "/x/y.py"])
    launcher.uninstall(root=tmp_path)
    assert stranger.exists()


def test_uninstalling_when_nothing_is_installed_is_not_an_error(tmp_path):
    assert launcher.uninstall(root=tmp_path) == []


def test_the_default_command_points_at_this_checkout(tmp_path):
    # The launcher must run the venv's python and this repo's script, not
    # whatever "python" happens to be on PATH when clicked.
    interpreter, script = launcher.default_command()
    assert "python" in interpreter
    assert script.endswith("vnc_client.py")
    assert launcher.Path(script).exists(), "the launcher must point at a real script"


def test_the_client_sets_the_window_class_the_entry_declares():
    """If these drift apart the taskbar silently shows a generic icon for the
    running window instead of ours."""
    import vnc_client

    assert vnc_client.WM_CLASS == launcher.WM_CLASS
    assert os.environ.get("SDL_VIDEO_X11_WMCLASS") == launcher.WM_CLASS


def test_the_venv_interpreter_is_not_resolved_through_its_symlink(tmp_path):
    """A venv's bin/python is a symlink to the base interpreter. Following it
    launches an interpreter with none of the venv's site-packages, so the app
    fails to import pygame and the launcher appears to do nothing at all."""
    base = tmp_path / "usr" / "bin" / "python3.11"
    base.parent.mkdir(parents=True)
    base.write_text("#!/bin/sh\n")
    venv = tmp_path / ".venv" / "bin" / "python"
    venv.parent.mkdir(parents=True)
    venv.symlink_to(base)
    (tmp_path / "vnc_client.py").write_text("")

    interpreter, script = launcher.default_command(root=tmp_path)
    assert interpreter == str(venv), "must keep the venv path, not its target"
    assert script == str(tmp_path / "vnc_client.py")


def test_without_a_venv_the_running_interpreter_is_used(tmp_path):
    (tmp_path / "vnc_client.py").write_text("")
    interpreter, _ = launcher.default_command(root=tmp_path)
    assert interpreter == sys.executable
