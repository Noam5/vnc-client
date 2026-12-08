# Rust client parity checklist

Run each item by hand against a real krfb host and, where you have one, a
TigerVNC host configured with `X509Vnc`. Each item is one action and the result
to look for; tick the box when it matches.

## Build and launch

- Build: `cd rust && cargo build --release`.
- Launch: `target/release/vnc-client` from `rust/`, or `vnc-client` / the menu
  entry after `target/release/vnc-client --install`.
- The session log is `~/.config/vnc-client/session.log`; read it when
  something looks wrong.
- The Python client keeps working alongside (`.venv/bin/python vnc_client.py`),
  so any item can be compared against it side by side.

## Connect dialog

- [ ] Quit, then launch with no arguments. The host you last used is
  pre-filled and the password field has focus. Press Up and Down in the host
  field and the remembered hosts cycle.
- [ ] Enter a wrong password and press Enter. You return to the dialog (the
  client does not exit) with the failure reason shown; retyping the right
  password connects.

## Display

- [ ] Connect with `--colours 32`, `16` and `8` in turn. Each shows a correct
  picture, with banding only at the lower depths. Click the colour toolbar
  button mid-session to switch depth: the screen redraws cleanly, with no
  garbage or stale tiles.
- [ ] Drag a window around on the remote desktop. It follows the pointer
  smoothly, with no tearing or visible repaint of its contents (CopyRect).

## Keyboard

- [ ] Windowed, press Alt+Tab. Your local windows switch and the remote does
  not change. Go fullscreen (Ctrl+Alt+F) and press Alt+Tab: the remote's
  windows switch and your local ones do not. The fullscreen handover is
  tested on KDE Plasma; other desktops use the keyboard-grab fallback.
- [ ] Press Ctrl+Alt+F (fullscreen toggles), Ctrl+Alt+K (the keyboard button
  lights or clears), Ctrl+Alt+R (the screen refetches), Ctrl+Alt+S (the Screen
  button cycles) and Ctrl+Alt+V (the clipboard is typed into the remote). Each
  does what its toolbar button does.
- [ ] Run `kill -TERM <pid>` on the client while it is fullscreen. The client
  exits, and afterwards your desktop's own shortcuts (Alt+Tab, the Meta key)
  work normally.

## Clipboard

- [ ] Copy text on the local machine and paste in a remote editor; copy text
  on the remote and paste locally. Both directions deliver the same text. If
  the remote is a Wayland session, remote-to-local is expected not to work;
  only local-to-remote and Ctrl+Alt+V must pass. Then
  focus a remote text editor and press Ctrl+Alt+V: the local clipboard is typed
  into it as keystrokes.

## Multi-monitor

- [ ] Against a two-monitor krfb, choose Left, then Right with the Screen
  button (or `--remote-screen left` / `right`). Moving to the corners and
  centre of the window puts the remote pointer at the matching spot on the
  streamed monitor, not further along.

## TLS (VeNCrypt)

- [ ] Connect to a TigerVNC host with `X509Vnc` and an unrecognised
  certificate. The trust prompt shows the fingerprint with Trust once, Trust
  always and Cancel. Once connects and asks again next time; Always connects
  and does not ask again; Cancel returns to the dialog without connecting.
- [ ] After choosing Always, change the host's certificate and reconnect. The
  client reports a certificate mismatch and does not show the trust prompt.

## Desktop launcher

- [ ] Run `target/release/vnc-client --install`, then click **VNC Client** in
  the application menu. The client launches, and the taskbar shows the VNC
  icon (not a generic one) for the running window.

## Known differences from the Python client

These are intended; do not report them as failures.

- There is no vsync. The Rust client draws only when something changed.
- Servers offering only anonymous TLS are refused with a clear message. The
  practical outcome is the same as Python, where the handshake failed.
- A password with characters outside Latin-1 is refused instead of being
  silently altered before it is sent.
- If the trusted-certificate file cannot be read, no trust prompt is shown.
- The fallback keyboard grab (used on desktops with no shortcut-blocking
  interface) is now released when the window loses focus. Python kept it.
- Ctrl+C in a terminal exits with status 130.
