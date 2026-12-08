# vnc-client

A small interactive VNC client. Connects to a host with a password, shows the
remote desktop in a resizable window, and forwards mouse and keyboard input.

Written in Rust, in `rust/`, with SDL2 for the window. The security handshake,
VeNCrypt over rustls, the framebuffer decode and the server message loop are
all implemented here; "How it works" describes how they fit together. It
replaces an earlier Python client built on [asyncvnc], which is still in the
repository (see "Python client (legacy)"). Only asyncvnc's X11 keysym table
lives on, converted into Rust by `tools/gen_keysyms.py`.

## Install

### From the .deb (Debian 12+, Ubuntu 24.04+, amd64)

Download `vnc-client_<version>_amd64.deb` from the
[Releases](https://github.com/Noam5/vnc-client/releases) page, then:

```sh
sudo apt install ./vnc-client_0.1.0_amd64.deb
```

It installs `/usr/bin/vnc-client`, a **VNC Client** entry in the application
menu and its icons. To build the package yourself, run
`packaging/build-in-docker.sh` (inside Debian 12, so the result also runs on
older systems) or `packaging/build-deb.sh` (on the host); either writes it to
`dist/`.

### From source

The client is a Rust program in `rust/`. Install Rust (<https://rustup.rs>) and
the build packages. On Debian or Ubuntu:

```sh
sudo apt install build-essential cmake libx11-dev libxext-dev libxrandr-dev \
    libxcursor-dev libxi-dev libxfixes-dev libxss-dev libwayland-dev \
    libxkbcommon-dev libgl-dev
```

Then build it:

```sh
cd rust && cargo build --release
```

The binary is `rust/target/release/vnc-client`.

## Install the launcher

```sh
target/release/vnc-client --install       # run from rust/; adds it to the application menu
vnc-client --uninstall
```

`--install` copies the binary to `~/.local/bin/vnc-client`, writes a desktop
entry to `~/.local/share/applications/` and a themed icon at every standard
size under `~/.local/share/icons/hicolor/`, then refreshes the desktop and icon
caches. No root required; `--prefix DIR` installs the entry and icons elsewhere.
`vnc-client` needs `~/.local/bin` on your `PATH` to be run by that name.

## Use

Click **VNC Client** in the application menu, or:

```sh
vnc-client
```

That opens a connection dialog asking for host, port and password. The most
recently used host is pre-filled and the password field is focused, so
reconnecting is password-and-Enter; Up and Down in the host field cycle through
remembered hosts. Tab moves between fields, Ctrl-U clears one, Ctrl-V pastes,
Escape quits. **A failed connection returns to the dialog with the reason
shown** rather than exiting, so a mistyped password just gets retyped.

Nothing needs to be typed at a shell, but the arguments still work, and a host
given on the command line simply pre-fills the dialog:

```sh
vnc-client 10.0.0.5
vnc-client 10.0.0.5:5901
vnc-client 10.0.0.5::1           # display 1, i.e. port 5901
vnc-client '[fd7a:115c::1]'      # IPv6 needs brackets
```

Passing **both** a host and a password (`--password` or `$VNC_PASSWORD`) skips
the dialog entirely and connects directly, which is the path for scripting.
Prefer the environment variable: anything on the command line is visible to
other users via `ps`. A blank password means "none", for servers that accept
unauthenticated connections.

The Python client (see "Python client (legacy)" below) still works and is kept
for comparison; the Rust client's manual parity checklist is in
`docs/rust-parity-checklist.md`.

### In the session

A toolbar of icon buttons sits above the remote image; rest the pointer on one
to see what it does. Left to right: **Fullscreen** (four corners; pulled inward
while fullscreen, to go back to a window), **Keys** (a keyboard), **Colour** (a
grid of swatches), **Screen** (one or two monitors), **Refresh** (a circular arrow), **Paste** (a clipboard) and
**Disconnect** (a red power symbol).

Windowed, it is always there and takes its own space, so it hides no remote
pixels. Fullscreen, it hides itself and reappears when the pointer touches the
top edge — which is also how you get back out, there being no title bar. It
stays up while the pointer is over it, so you can actually reach a button.

The keyboard button is lit blue while keystrokes go to the remote and plain
while they stay local. The colour grid gets coarser as the depth drops — four
by four at full colour, three by three at 16-bit, two by two at 256 colours —
and its tooltip names the depth. **Screen** cycles single, left of two and right
of two, with the streamed monitor filled in, for a multi-monitor remote whose
pointer lands in the wrong place (see
[Pointer moves too far](#pointer-moves-too-far-on-a-multi-monitor-remote)); it
takes effect on the next pointer movement and is remembered for the host.
**Refresh** fetches the whole remote screen
again, which also happens by itself shortly after input and every 5 seconds (see
[Stale screen](#stale-screen)). **Paste** types the local clipboard
into the remote.

**Ctrl+Alt+F** toggles fullscreen, **Ctrl+Alt+K** toggles the keyboard,
**Ctrl+Alt+R** refreshes the screen, **Ctrl+Alt+S** cycles the screen, and
**Ctrl+Alt+V** types the local
clipboard into the remote.
Ctrl+Alt combinations rather than bare function keys, deliberately: F11 stays
forwardable to the remote machine, which a browser running over there will
want. Local shortcuts keep working even while the keyboard is grabbed, because
the client acts on them before forwarding, so there is no way to get stuck.

### Alt+Tab and other window-manager shortcuts

By default your desktop swallows its own shortcuts, so Alt+Tab switches *your*
windows and never reaches the remote machine. In **fullscreen** the client asks
the desktop to stop handling them, and Alt+Tab then switches windows **inside
the remote session**.

| | Alt+Tab goes to |
|---|---|
| Windowed | your local desktop |
| Fullscreen | the remote session |

Fullscreen already means "I am working in the remote machine", so this is where
the handover belongs; windowed mode keeps local window switching intact.
**Ctrl+Alt+K** overrides it either way, and the toolbar shows which is in force.

**Why not a keyboard grab.** The obvious mechanism, a core X keyboard grab, is
wrong here and measurably worse than nothing. KWin registers its global
shortcuts through XInput2, which a core `XGrabKeyboard` does not suppress, so
Alt+Tab reached KWin regardless: it switched the local window *as well as*
delivering the keys to the remote. In fullscreen the grab also provoked a focus
loss, which dropped the grab, which let the next Alt+Tab through to KWin — so
the behaviour alternated between working and not. Measured in fullscreen:

| Mechanism | Keys reach remote | Local window also switches |
|---|---|---|
| Core keyboard grab | yes | **yes** |
| Blocking desktop shortcuts | yes | no |
| Both together | yes | **yes** |

So the two are never combined. `rust/src/shortcuts.rs` blocks the desktop's
shortcuts via `org.kde.KGlobalAccel.blockGlobalShortcuts` over D-Bus, and a core
keyboard grab remains only as a fallback for desktops that offer no equivalent.
Like the block, that fallback grab is dropped when the window loses focus.

**Safety.** That block is desktop-wide and not reference-counted, so a process
that died holding one would leave you with no shortcuts at all. Four things
guard against it: the block is only taken while this window has focus, so it is
dropped the moment you switch away; `release()` is unconditional rather than
conditional on believed state; the client releases on startup as well as
shutdown, clearing anything a previous crash left behind; and a panic or a
SIGHUP, SIGINT, SIGQUIT or SIGTERM releases it before the process ends
(`install_crash_guards`).

### Speed

Colour depth is chosen in the connect dialog — **Full colour**, **16-bit** or
**256 colours** — and can be changed **during a session** from the toolbar's
colour button, which cycles the three. The choice is **remembered per host**,
so a slow machine comes back at the depth you last used with it.

`--colours 32|16|8` does the same from the command line, for scripting.

Measured zlib'd bytes for a 1920x1080 full frame, against 32bpp:

| | text/editor | flat UI | photo/wallpaper |
|---|---|---|---|
| 32bpp (default) | 0.17M | 0.02M | 6.20M |
| 16bpp RGB565 | 1.6x | 1.8x | 2.4x |
| 8bpp BGR233 | 2.7x | 5.4x | 12x |

16bpp is very hard to tell from 32bpp by eye and is the one to reach for
first. 8bpp bands visibly on gradients and photographs, though it is fine for
plain UI work.

Switching mid-session is less trivial than it looks. Requests are pipelined, so
when the switch happens up to two updates are already in flight encoded in the
*old* format — and a rectangle carries no marker saying which format produced
it, so decoding one under the new format paints garbage. The change is
therefore parked for the network thread, which owns the socket; it stops issuing
requests, lets everything outstanding arrive, renegotiates, and only then pulls
a fresh full frame. "Everything outstanding" is judged by silence rather than
by counting replies: libvncserver, and so krfb, merges requests that arrive
before an update goes out, so two requests can get a single update, and
waiting for the second one froze the session. That last request deliberately stands alone: with the
buffer dropped every request is non-incremental again, so the usual two would
fetch two whole screens.

Two things matter more than colour depth, and both are free:

- **A photographic wallpaper costs about 300x more per full frame than flat
  UI** (6.20M against 0.02M above). A solid background on the remote is the
  single biggest saving available.
- **Check the network path.** `tailscale status` showing `relay "..."` rather
  than `direct` means traffic is going through a relay; a 120ms round trip
  caps the frame rate near 8fps no matter how few bytes are sent.
  `tailscale netcheck` shows what is blocking a direct connection.

On the client side, two things attack that latency rather than the byte count.
Update requests are **pipelined** — a second request is kept queued so the
server always has work ready instead of the link idling for a round trip per
frame. And **CopyRect** is advertised and decoded, so dragging or scrolling a
window sends "copy that rectangle from there" instead of a screenful of
pixels.

A note on Tight, since it is the obvious next step: it is 32x better than zlib
on photographic content but *worse* on text (measured 0.64x). Its value is
choosing per region, which is also why it is the expensive one to implement.

#### Rust client

Median of 50 runs, 1920x1080 full frame, release build, on an Intel(R) Core(TM)
Ultra 7 155U with the `opengl` renderer.

| | Python | Rust |
|---|---|---|
| 32bpp raw decode | 45.0 ms | 2.07 ms |
| 16bpp raw decode | 18.0 ms | 1.52 ms |
| 8bpp raw decode | 33.5 ms | 1.08 ms |
| 32bpp zlib, random data | 7.0 ms (inflate only) | 3.98 ms (inflate + decode) |
| 32bpp zlib, desktop-like data | 8.4 ms (inflate only) | 4.26 ms (inflate + decode) |
| draw, whole frame dirty, 1:1 | | 1.93 ms |
| draw, whole frame dirty, 960x540 | | 2.61 ms |
| draw, nothing dirty | | 0.71 ms |

Python's conversion figures are `PixelFormat.unpack` alone, and its zlib
figures are `zlib` decompress only (level 6, same frame size; "flat" all-zero
data for the desktop-like row), while Rust's `apply` also copies into the
framebuffer. The Rust zlib rows use level 6 with a sync flush: "random" is
incompressible noise, "desktop-like" is a gradient bar plus flat background
with text-like stripes (76 KB compressed). The framebuffer is touched before
each timed run. Draw times are CPU wall-clock around `draw` and may not
include all GPU work. Acceptance: `apply 32bpp raw` + `draw 1:1` = 4.00 ms
against the 5 ms target.

<details><summary>Raw output of this run</summary>

```
apply 32bpp raw: 2.07 ms (min 1.51)
apply 32bpp zlib (random): 3.98 ms (min 2.60)
(desktop-like frame compresses to 76157 bytes)
apply 32bpp zlib (desktop-like): 4.26 ms (min 2.56)
apply 16bpp raw: 1.52 ms (min 1.17)
apply 8bpp raw: 1.08 ms (min 0.92)
renderer opengl, window (1840, 1080), viewport (0, 37, 1840, 1035)
viewport for the 1:1 case: (0, 30, 1920, 1080)
draw 1:1: 1.93 ms (min 1.43)
apply 32bpp raw + draw 1:1: 4.00 ms (target < 5)
viewport for the halved case: (0, 30, 960, 540)
draw 960x540: 2.61 ms (min 2.26)
draw idle: 0.71 ms (min 0.24)
```

</details>

`cargo run --release --example bench_frame` in `rust/` reproduces these.

### Clipboard

The clipboard is synchronised **both ways, automatically** — provided the
server bridges it. Copy on the remote and paste here; copy here and paste
there, nothing to press.

**If the remote desktop is a Wayland session, that will not work.** RFB has no
access to a clipboard of its own: the *server* has to bridge between the RFB
messages and the desktop. On X11 that is an X selection and is easy; on Wayland
the clipboard is a compositor protocol and most VNC servers have no bridge to
it, so they neither send clipboard text nor apply what they receive. No client
can fix the remote-to-local direction — reading the remote clipboard needs the
server's cooperation by definition.

Local-to-remote has a way round it. **Paste** in the toolbar, or **Ctrl+Alt+V**,
types the local clipboard into the remote as keystrokes, one character at a
time, which works wherever key forwarding does. Two things to know: it types
into whatever has focus on the remote, so aim it first; and characters with no
keysym at all, such as emoji, are skipped rather than aborting the paste.

Be aware of what that means: **anything you copy on this machine is sent to the
remote as you copy it**, a password out of a password manager included. Whatever
was already on the clipboard when you connect is left alone — only changes made
during the session travel.

Two protocol limits are worth knowing. RFB cut text is **Latin-1 with LF-only
line endings** (RFC 6143 7.5.6), so accented characters survive but emoji and
CJK cannot be carried at all; they are replaced rather than raising. And a
copied blob over 256KB is dropped rather than stalling the link.

SDL does not report a local clipboard change, so the contents are polled about
three times a second (`CLIPBOARD_POLL` in `rust/src/session.rs`). The hazard
there is an echo: writing the remote's text locally looks like a local change
and would bounce it back forever, so the last text sent and the last received
are both remembered and neither direction repeats the other. There are tests
for exactly that in `rust/src/clipboard.rs`.

### When something does not work

Each session writes `~/.config/vnc-client/session.log`, replaced at the start of
every connection. A GUI launched from an application menu has nowhere to print,
so anything worth knowing afterwards has to be written down:

```
[16:40:03] connecting to 10.0.0.5:5900 at 32 bits per pixel
[16:40:03] connected to 10.0.0.5:5900 — 1920x1080 32bpp BGRA, desktop 'workstation'
[16:40:03] clipboard: local clipboard is readable
[16:40:03] clipboard: received 16 characters from the remote and applied them locally
[16:40:05] clipboard: sent 21 characters to the remote
[16:40:07] session ended
```

It records **sizes and outcomes, never clipboard contents**. A log that holds
what was copied will sooner or later hold a password.

For a clipboard that is not working, the log distinguishes the two cases: a
`sent` line with nothing appearing on the remote means the server is not
applying it, and no `received` line at all means the server never sent one.
Both together point at a server with no clipboard bridge, which is what a
Wayland remote looks like.

#### Stale screen

krfb sends only what it believes has changed, and it can miss a big change
caused by input — switching windows with Alt+Tab or a click is the usual one —
so the old screen stays up until the pointer moves and the cursor redraw makes
it look again. The client always has a request waiting at the server, so the
fault is not in fetching; the server simply never offers the change.

So the client asks for **the whole screen again half a second after keyboard
or click input stops**. Typing counts as one burst, so it costs one full frame
per pause rather than one per keystroke; pointer motion does not count, since
it already makes krfb look.

krfb can also leave **part of the screen half-drawn** with no input involved,
and then nothing prompts it to send the rest. So the client also fetches **the
whole screen every 5 seconds** (`PERIODIC_REFRESH` in `rust/src/input.rs`), and a
refresh after input restarts that count rather than adding to it. A full frame
of ordinary desktop is 0.02–0.17MB, so this costs little; a photographic
wallpaper at full colour is the expensive case, at up to 6MB a frame, which is
one more reason for a solid background on the remote (see [Speed](#speed)).

**Refresh**, or **Ctrl+Alt+R**, does the same on demand, for a change the
automatic refresh did not catch. If even that shows the old picture, the server
never captured the new frame at all, and the fix belongs on the remote: a newer
KWin/Plasma, or running krfb under the other of X11 and Wayland.

#### Pointer moves too far on a multi-monitor remote

krfb on a Wayland desktop with more than one screen streams just one of them,
but spreads pointer coordinates across the bounding box of *all* of them. With
two 1920x1080 screens side by side, the remote cursor travels twice as far as
the local one horizontally, lines up only at the left edge, and vanishes onto
the other screen once the local pointer passes the middle of the window.

RFB has no message for the remote's monitor layout, and krfb describes only the
screen it streams, so the client cannot work this out for itself. Pick it once
in the connect dialog's **Screen** row — **Single** for an ordinary remote,
**Left of 2** or **Right of 2** for the streamed screen of two side by side —
or, once connected, with the toolbar's **Screen** button or **Ctrl+Alt+S**,
trying each until the remote cursor follows the local one.
The choice is remembered per host and comes back with it, including when Up and
Down cycle through hosts, and the session log notes when it is in effect.

Left and right assume the other screen is the same size as the streamed one.
When it is not, give the whole desktop as an X geometry on the command line
instead — its full size, and where the streamed screen sits in it. `kscreen-doctor
-o` on the remote prints each screen's geometry; the desktop is the box
enclosing them all, in logical (scaled) pixels:

```sh
vnc-client remote-host --remote-screen left
vnc-client remote-host --remote-screen 4480x1440+0+0   # beside a 2560x1440
```

Since a 1920-wide image is squeezed into half the coordinate range, the remote
pointer can only land on every other pixel horizontally.

### What is remembered

Under `$XDG_CONFIG_HOME/vnc-client/` (`~/.config/vnc-client/` by default), as
plain text you can read and edit:

| File | Contents |
|---|---|
| `known_hosts` | `host:port sha256:...`, one per line, mode `0600`. The ssh idea, for VNC. |
| `recent` | Recently used `host:port`, newest first, capped at 10, each with the colour depth last used there. |
| `layouts` | `host:port SCREEN` — `left`, `right` or a `WxH+X+Y` geometry — chosen in the dialog's Screen row or with `--remote-screen`, for multi-monitor krfb. |

**Passwords are never written to disk.** A config directory that cannot be read
or written degrades to "nothing remembered" rather than blocking a connection.
The one exception is a `known_hosts` that exists but cannot be read: then no
certificate is pinned and none is asked about, so a TLS server is refused as
untrusted while servers without TLS still connect. A pinned certificate must
never quietly turn into a first-time question.

### TLS, for servers offering VeNCrypt

Servers that require VeNCrypt present a certificate, which is usually
self-signed and names the machine rather than the IP you dialled. Hostname
matching would therefore reject a perfectly good certificate, so trust is
decided explicitly instead.

The first time a host presents an unrecognised certificate, a dialog shows its
subject, issuer, validity and grouped SHA-256 fingerprint, and offers **Trust
once**, **Trust always** or **Cancel**. "Always" records the fingerprint in
`known_hosts` and you are not asked again; Enter is deliberately "once", so
persisting a certificate takes a real click rather than a reflex. If a known
host later presents a *different* certificate that is reported as a mismatch,
never re-asked — re-prompting on a changed certificate only teaches people to
click through the warning.

For scripted runs, where no dialog should ever appear, the decision is passed
as a flag instead. With none of them given a scripted run fails closed and
prints the fingerprint it saw.

| Option | Meaning |
|---|---|
| `--tls-fingerprint SHA256` | Trust exactly this certificate. Strongest practical choice for a self-signed server. |
| `--tls-ca FILE` | Validate the chain against a CA you supply. |
| `--tls-insecure` | Encrypt without verifying. Stops passive sniffing, not an active MITM. |

Flags win over anything remembered, so a stored fingerprint can always be
overridden.

Once TLS is expected, its absence is refused. If a host has a fingerprint in
`known_hosts`, or any of the three flags is given, and the server then offers
no VeNCrypt, the client stops before choosing a security type, so the password
is never sent: a server that stopped offering TLS could be someone in the
middle. The message says how to accept the
change — remove the host's line from `known_hosts`, or drop the flag.

Sub-types are chosen most-protective-first: `X509Vnc`, then `X509None`. VeNCrypt
`Plain` is refused outright — it sends the password with no encryption at all.
The anonymous-TLS sub-types, `TLSVnc` and `TLSNone`, are refused too: they
cannot authenticate the server, and rustls has no Diffie-Hellman-anonymous
ciphers to run them with. A server offering only those is told to configure an
X.509 certificate.

## Python client (legacy)

### Install

```sh
python3 -m venv .venv
.venv/bin/pip install -r requirements.txt
```

### Install the launcher

```sh
.venv/bin/python launcher.py              # adds it to the application menu
.venv/bin/python launcher.py --uninstall
```

That writes a desktop entry to `~/.local/share/applications/` and a themed icon
at every standard size (16 to 512, plus a scalable SVG) under
`~/.local/share/icons/hicolor/`, then refreshes the desktop and icon caches. No
root required; `--prefix DIR` installs elsewhere.

The icon is drawn with Pillow rather than shipped as binary blobs, so it is
generated at install time from `launcher.py`. `desktop-file-validate` is run on
the result if it is available.

Two details that are easy to get wrong and silently break things:

- `Exec` points at `.venv/bin/python` **unresolved**. A virtualenv's
  `bin/python` is a symlink to the base interpreter, so resolving it launches a
  Python with none of the venv's packages — the app fails to import and the
  launcher appears to do nothing at all.
- `StartupWMClass` matches the `WM_CLASS` the window actually reports, which
  `vnc_client.py` sets through `SDL_VIDEO_X11_WMCLASS`. Without the pair
  agreeing, the taskbar shows a generic icon for the running window. A test
  asserts the two constants have not drifted apart.

### Run

Click **VNC Client** in the application menu, or:

```sh
.venv/bin/python vnc_client.py
```

That opens a connection dialog asking for host, port and password. The most
recently used host is pre-filled and the password field is focused, so
reconnecting is password-and-Enter; Up and Down in the host field cycle through
remembered hosts. Tab moves between fields, Ctrl-U clears one, Ctrl-V pastes,
Escape quits. **A failed connection returns to the dialog with the reason
shown** rather than exiting, so a mistyped password just gets retyped.

Nothing needs to be typed at a shell, but the arguments still work, and a host
given on the command line simply pre-fills the dialog:

```sh
.venv/bin/python vnc_client.py 10.0.0.5
.venv/bin/python vnc_client.py 10.0.0.5:5901
.venv/bin/python vnc_client.py 10.0.0.5::1           # display 1, i.e. port 5901
.venv/bin/python vnc_client.py '[fd7a:115c::1]'      # IPv6 needs brackets
```

Passing **both** a host and a password (`--password` or `$VNC_PASSWORD`) skips
the dialog entirely and connects directly, which is the path for scripting.
Prefer the environment variable: anything on the command line is visible to
other users via `ps`. A blank password means "none", for servers that accept
unauthenticated connections.

## What works

Live framebuffer with incremental updates, aspect-preserving scaling with
letterboxing, fullscreen with an auto-hiding toolbar, mouse movement, all three
buttons, click-drag, scroll wheel, and a full keyboard including shifted
symbols, modifier combinations such as Ctrl-C, function keys, arrows and the
numeric keypad. Keys held when the window
loses focus are released, so a stuck modifier can't silently alter everything
you type afterwards.

Security: `None`, VNC Authentication, and VeNCrypt (`X509Vnc`, `X509None`)
with an interactive trust prompt, certificate pinning or CA validation.

Dialog text entry goes through SDL's `TEXTINPUT` events rather than key-down
events, so shifted symbols, dead keys and IME composition behave as the
platform intends. Forwarding keystrokes to the remote desktop needs both:
`from_sdl` in `rust/src/input.rs` pairs each key press with the text it
produced, so the remote gets the keysym for the character typed. The release
then sends the same keysym as the press, even if Shift was let go in between.

## What doesn't

- **Tight encoding.** Raw, ZLib and CopyRect are decoded here; Tight is not.
  It is what TigerVNC and RealVNC are tuned for and is worth about 32x on
  photographic regions, though *worse* than plain zlib on text. If a server
  sends an encoding we do not decode, the client names the number rather than
  misrendering.
- **Encryption on plain-VncAuth servers.** If the server offers no VeNCrypt,
  there is nothing to encrypt with: VNC authentication protects only the
  password exchange, and weakly — the protocol truncates passwords to 8
  characters and the DES challenge is offline-crackable if captured. Everything
  after the handshake, screen and keystrokes alike, crosses the network in the
  clear. Run it over WireGuard/Tailscale, or tunnel it:
  `ssh -N -L 5900:localhost:5900 user@host`, then connect to `127.0.0.1`.
- **Anonymous TLS.** Servers offering only `TLSVnc` or `TLSNone` are refused;
  see "TLS, for servers offering VeNCrypt".
- **Passwords outside Latin-1.** VNC authentication can only send Latin-1, so
  such a password is refused with a message rather than altered before it is
  sent.
- Audio, file transfer, view-only mode, multi-monitor splitting.
- Clipboard text outside Latin-1. Carrying it needs the extended-clipboard
  pseudo-encoding, which is not implemented.
- Alt+Tab reaching the remote while *windowed*. It is available with
  Ctrl+Alt+K, but it is not the default there.
- Saving passwords. There is no keyring integration; the password is typed each
  time on purpose.
- A real drop-down of remembered hosts. Up/Down cycles them in the host field
  instead, with a hint line showing how many there are.

## Fullscreen and focus

By default an SDL fullscreen window minimises itself when it loses focus
(`SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS`), so that the desktop's video mode can be
restored. That exists for exclusive fullscreen, which changes the video mode.
This client uses desktop fullscreen, which does not, so all the default did was
send the window to the taskbar on every Alt+Tab; on KWin it also turned into a
minimise/restore fight. `set_hints` in `rust/src/app.rs` turns the hint off.

## Known fragility (Python client only)

This applies only to the legacy Python client. The Rust client computes the VNC
DES response with the `des` crate and has no dependency on `cryptography`.

asyncvnc implements VNC's DES challenge as single-key TripleDES, which
`cryptography` has deprecated and has said it will remove; one of its two
warnings claims removal in 48.0.0, while 50.x still ships it. Password
authentication breaks outright when it does go, so `requirements.txt` holds
`cryptography` below the next major. Both warnings are suppressed in
`vnc_client.py`, since a user of this client cannot act on them.

Our own `security.vnc_auth_response` already imports `TripleDES` from
`cryptography.hazmat.decrepit`, so the handshake here survives the move; only
asyncvnc's own auth path, which this client no longer calls, would break.

## How it works

The session runs on two threads: the SDL UI thread and a network thread.

The **UI thread** (`rust/src/session.rs`) owns the window, the toolbar, input,
the clipboard and auto refresh. It never spins: it sleeps in
`SDL_WaitEventTimeout` until the next thing it has to do, at most 100 ms away.
It draws only when a frame arrived or something else changed what the window
shows, and never while minimised. There is no vsync: under XWayland a hidden
window's present waits on a 1 Hz fallback timer, which would stall input on
this thread.

The **network thread** (`rust/src/net.rs`) runs a single-threaded (current
thread) tokio runtime. It owns the socket, the request pipeline and the
framebuffer's contents. The UI sends it commands, and it sends back events,
each followed by an SDL user event so the UI wakes at once. Its loop waits on
commands, socket reads and the pipeline's next deadline together.

Bytes from the socket go into an incremental parser
(`rust/src/protocol/parser.rs`), which returns a message only once all of it
has arrived and otherwise consumes nothing. So a message still in transit is
never half-read, and nothing ever has to time out part-way through a rectangle
— which would leave unread bytes in the socket and desynchronise the stream for
good.

| File (under `rust/src/`) | Responsibility |
|---|---|
| `main.rs`, `app.rs` | Entry point; the dialog loop, connection attempts, TLS trust policy, SDL settings |
| `cli.rs` | Arguments, target parsing, where the password comes from, one-line error explanations |
| `error.rs` | The client's error type |
| `session.rs` | The UI thread: window, input, clipboard and auto refresh |
| `net.rs` | The network thread: socket, parser, request pipeline, framebuffer contents |
| `protocol/parser.rs` | Server-to-client messages, parsed incrementally: updates, bell, clipboard, colour map |
| `protocol/framebuffer.rs` | The remote screen, and decoding Raw / ZLib / CopyRect rectangles |
| `protocol/pixel.rs` | The pixel format asked for at each depth, and decoding it |
| `protocol/pipeline.rs` | Request pipelining and colour-depth switching, as pure state with no I/O |
| `protocol/messages.rs` | Client-to-server message encoding |
| `security/mod.rs` | RFB security handshake: type selection, VNC-DES, ServerInit |
| `security/tls.rs` | VeNCrypt over rustls, certificate description and trust decisions |
| `input.rs` | SDL events → X11 keysyms and RFB `KeyEvent`/`PointerEvent`, held-key tracking, auto-refresh timing |
| `keysyms.rs`, `keysyms_table.rs` | Keysym lookups; the table is generated by `tools/gen_keysyms.py` |
| `clipboard.rs` | Keeping the desktop clipboard in step with the remote |
| `shortcuts.rs` | Handing the desktop's global shortcuts to the remote session, the fallback keyboard grab, crash guards |
| `store.rs` | `known_hosts`, `recent` and `layouts` on disk |
| `log.rs` | The per-session log, recorded without ever holding clipboard contents |
| `launcher.rs` | Desktop entry, icon artwork, install/uninstall |
| `ui/window.rs` | Session window: framebuffer texture, scaling, fullscreen, letterbox, window↔remote coordinate mapping |
| `ui/toolbar.rs` | Toolbar buttons, reveal behaviour, hit-testing |
| `ui/dialogs.rs` | Connect and certificate-trust dialogs: state machines, drawing |
| `ui/widgets.rs` | Text fields, buttons, tooltips — SDL has no widget toolkit |
| `ui/geometry.rs` | Window size, letterbox and multi-monitor layout arithmetic, with no SDL |
| `ui/icons.rs` | Toolbar and launcher icons, drawn from primitives with tiny-skia |
| `ui/text.rs` | Text rendering with the bundled DejaVu faces |

Outside `rust/src/`, `rust/tests/common/fake_server.rs` is a scripted RFB
server on a real socket that the integration tests run the client against, and
`tools/rfb_test_server.py` is a synthetic RFB server, VncAuth or VeNCrypt, for
trying the client by hand with no remote machine (it needs the Python virtual
environment).

**Message types follow RFC 6143 7.6.** Type 1 is SetColourMapEntries, type 2 is
Bell and carries no payload, type 3 is ServerCutText and carries a length and
text. asyncvnc, which the Python client started on, had 2 and 3 the other way
round and no type 1 at all, so one bell from the remote desynchronised the
stream permanently. The parser has a test for each of the three.

Connecting, the handshake and the wait for the *first* framebuffer update are
each bounded at fifteen seconds (`CONNECT_TIMEOUT` in `rust/src/net.rs`,
`FIRST_FRAME_TIMEOUT` in `rust/src/protocol/pipeline.rs`). Nothing has been
decoded at that point, so abandoning the connection is safe, and a silent
server becomes a message saying the colour depth may be unsupported rather
than a window that never paints. Later reads are deliberately unbounded; the parser makes a
timeout unnecessary.

Closing a VeNCrypt session sends a TLS close and waits at most two seconds for
the server (`CLOSE_TIMEOUT` in `rust/src/net.rs`), so Disconnect never looks
like a hang. If the server had stopped reading, the socket is dropped without
the close, since that would only block too.

The window keeps the remote screen in one GPU texture
(`rust/src/ui/window.rs`). Only the rectangles the server changed are uploaded,
and the GPU does the scaling with linear filtering. Below half size, linear
filtering samples rather than averages, so the frame is first halved by
render-to-texture passes until the remaining factor is 0.5 or more. The first
window size is fitted to the screen's bounds (`display_bounds`), not to
whatever window was open before, so the connect dialog cannot shrink it.

`rust/src/protocol/pipeline.rs` keeps two update requests in flight. The
opening request stands alone, because until the first frame arrives every
request is non-incremental and a second would fetch a whole extra screenful;
after that the queue is topped up as each update is applied.
`rust/src/protocol/pixel.rs` dictates the pixel format rather than adapting to
the server's, which is what makes a lower colour depth possible and leaves one
decode path instead of one per format a server might offer. Pointer motion is
coalesced to one message per frame to spare the uplink, but button transitions
are sent individually: coalescing them would let a fast click collapse into a
single mask that the remote never sees as a press.

## Tests

### Rust client

```sh
cd rust && cargo test -- --test-threads=1
```

`--test-threads=1` is required. SDL may be initialised on only one thread at a
time, and the window and application-flow tests run it on its dummy video
driver.

Unit tests sit next to the code in each module under `rust/src/`. They cover
the same ground as the Python suite below: keysym mapping, letterbox and
multi-monitor geometry, RFB message encoding and parsing, security-type and
sub-type policy, TLS trust decisions, VNC-DES, pixel decoding at every depth,
rectangle decoding, request pipelining and mid-session depth switching,
clipboard synchronisation and its echo suppression, the on-disk store, the
dialogs' state machines, the toolbar and the keyboard-handover policy.

The integration tests in `rust/tests/` run the client against
`rust/tests/common/fake_server.rs` over a real socket:

| Test file | What it checks |
|---|---|
| `handshake.rs` | The RFB handshake, including the VeNCrypt sub-negotiation |
| `tls.rs` | VeNCrypt X509 over real TLS, and the interactive trust decisions |
| `session_e2e.rs` | The network thread: authentication, request pipelining, injected input arriving as the right bytes, decoding at every depth and after a depth switch, CopyRect, bells, clipboard text and colour maps between updates |
| `app_flow.rs` | One connection attempt as the application makes it: what it says, logs and remembers |
| `window.rs` | The renderer and pointer mapping, on SDL's dummy driver |
| `crash_safety.rs` | The desktop-wide shortcut block is released however the process dies |

### Python client

```sh
.venv/bin/python -m pytest
```

Garbage collection is forced between tests. Without it a leaked socket raises
its ResourceWarning whenever the collector next runs, and with warnings
treated as errors that fails an unrelated test — which sent me hunting through
the launcher and toolbar suites twice before the real culprit turned up on the
TLS path.

Unit tests cover keysym mapping, letterbox geometry, RFB message encoding,
security-type and sub-type policy, TLS trust decisions, VNC-DES against pinned
known-answer vectors, pixel-format packing and decoding at every depth,
rectangle decoding including overlapping CopyRect, request pipelining, the
sequencing of a mid-session format change against updates in flight, server
message dispatch including bells and clipboard text between updates, clipboard
synchronisation including its echo suppression, encoding limits, typing the
clipboard as keystrokes, and the guarantee that no clipboard contents reach
the log,
target/password resolution, text-field editing and focus
order, both dialogs' state machines, the on-disk store including corrupt
files and an unwritable config directory, the toolbar's reveal behaviour,
hit-testing and viewport arithmetic, the keyboard-handover policy including
its manual override and its refusal to combine a grab with a shortcut block,
and the desktop entry, its artwork and its install/uninstall
round trip. `tests/test_handshake.py`
drives the real handshake against a scripted in-memory server, including the
VeNCrypt sub-negotiation up to the TLS upgrade.

`tests/test_end_to_end.py` runs the whole client against
`tools/rfb_test_server.py` over a real socket, headless via SDL's dummy driver,
for both plain VncAuth and VeNCrypt X509Vnc with real TLS. It checks that
authentication verifies server-side, that requests switch from full-frame to
incremental, that injected keys and clicks arrive as the right bytes, that the
framebuffer decodes with the correct channel order, and that a rejected
password is reported even when the server sends no reason string.

[asyncvnc]: https://github.com/barneygale/asyncvnc
