//! Translate local input events into RFB client-to-server messages.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use sdl2::event::{Event, WindowEvent};
use sdl2::keyboard::{Keycode, Mod};
use sdl2::mouse::MouseButton;

use crate::keysyms;
use crate::protocol::messages::{key_event, pointer_event};

/// Most wheel steps forwarded for a single wheel event.
pub const MAX_WHEEL_STEPS: i32 = 5;
/// How long after the last forwarded input to ask for the whole screen again.
pub const AUTO_REFRESH_DELAY: Duration = Duration::from_millis(500);
/// How often to ask for the whole screen regardless of input.
pub const PERIODIC_REFRESH: Duration = Duration::from_secs(5);

/// A local event, reduced to what the translator needs.
#[derive(Debug, Clone, PartialEq)]
pub enum InputEvent {
    Quit,
    Resized { w: i32, h: i32 },
    KeyDown { key: Keycode, ch: Option<char>, ctrl: bool, alt: bool },
    KeyUp { key: Keycode },
    Motion { x: i32, y: i32 },
    Button { button: u8, down: bool, x: i32, y: i32 },
    Wheel { y: i32 },
    PointerLeft,
    FocusLost,
    FocusGained,
}

/// Things the client does locally instead of forwarding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Fullscreen,
    Keyboard,
    Colours,
    Paste,
    Refresh,
    Screen,
    Disconnect,
}

/// The X11 button number for an SDL mouse button, as both the session and
/// the dialogs number them.
pub(crate) fn button_number(b: MouseButton) -> Option<u8> {
    match b {
        MouseButton::Left => Some(1),
        MouseButton::Middle => Some(2),
        MouseButton::Right => Some(3),
        MouseButton::X1 => Some(8),
        MouseButton::X2 => Some(9),
        _ => None,
    }
}

/// Convert SDL events. A `KeyDown` directly followed by a `TextInput` becomes
/// one `KeyDown` carrying the first character of that text.
pub fn from_sdl(events: Vec<Event>) -> Vec<InputEvent> {
    let ctrl_mods = Mod::LCTRLMOD | Mod::RCTRLMOD;
    let alt_mods = Mod::LALTMOD | Mod::RALTMOD;
    let mut out = Vec::new();
    let mut iter = events.into_iter().peekable();
    while let Some(event) = iter.next() {
        match event {
            Event::Quit { .. } => out.push(InputEvent::Quit),
            Event::KeyDown { keycode, keymod, .. } => {
                let mut ch = None;
                if let Some(Event::TextInput { .. }) = iter.peek() {
                    if let Some(Event::TextInput { text, .. }) = iter.next() {
                        ch = text.chars().next();
                    }
                }
                if let Some(key) = keycode {
                    out.push(InputEvent::KeyDown {
                        key,
                        ch,
                        ctrl: keymod.intersects(ctrl_mods),
                        alt: keymod.intersects(alt_mods),
                    });
                }
            }
            Event::KeyUp { keycode: Some(key), .. } => out.push(InputEvent::KeyUp { key }),
            Event::MouseMotion { x, y, .. } => out.push(InputEvent::Motion { x, y }),
            Event::MouseButtonDown { mouse_btn, x, y, .. } => {
                if let Some(button) = button_number(mouse_btn) {
                    out.push(InputEvent::Button { button, down: true, x, y });
                }
            }
            Event::MouseButtonUp { mouse_btn, x, y, .. } => {
                if let Some(button) = button_number(mouse_btn) {
                    out.push(InputEvent::Button { button, down: false, x, y });
                }
            }
            Event::MouseWheel { y, .. } => out.push(InputEvent::Wheel { y }),
            Event::Window { win_event, .. } => match win_event {
                WindowEvent::FocusLost => out.push(InputEvent::FocusLost),
                WindowEvent::FocusGained => out.push(InputEvent::FocusGained),
                WindowEvent::Leave => out.push(InputEvent::PointerLeft),
                WindowEvent::SizeChanged(w, h) => out.push(InputEvent::Resized { w, h }),
                _ => {}
            },
            _ => {}
        }
    }
    out
}

/// Keys with no printable character, mapped to the X11 keysym name.
fn special_table() -> Vec<(Keycode, &'static str)> {
    vec![
        (Keycode::RETURN, "Return"), (Keycode::KP_ENTER, "KP_Enter"),
        (Keycode::BACKSPACE, "BackSpace"), (Keycode::TAB, "Tab"),
        (Keycode::ESCAPE, "Escape"), (Keycode::DELETE, "Delete"),
        (Keycode::INSERT, "Insert"), (Keycode::HOME, "Home"), (Keycode::END, "End"),
        (Keycode::PAGEUP, "Prior"), (Keycode::PAGEDOWN, "Next"),
        (Keycode::LEFT, "Left"), (Keycode::RIGHT, "Right"),
        (Keycode::UP, "Up"), (Keycode::DOWN, "Down"),
        (Keycode::LSHIFT, "Shift_L"), (Keycode::RSHIFT, "Shift_R"),
        (Keycode::LCTRL, "Control_L"), (Keycode::RCTRL, "Control_R"),
        (Keycode::LALT, "Alt_L"), (Keycode::RALT, "Alt_R"),
        (Keycode::LGUI, "Super_L"), (Keycode::RGUI, "Super_R"),
        (Keycode::CAPSLOCK, "Caps_Lock"), (Keycode::NUMLOCKCLEAR, "Num_Lock"),
        (Keycode::SCROLLLOCK, "Scroll_Lock"), (Keycode::PRINTSCREEN, "Print"),
        (Keycode::PAUSE, "Pause"), (Keycode::MENU, "Menu"),
        (Keycode::KP_0, "KP_0"), (Keycode::KP_1, "KP_1"), (Keycode::KP_2, "KP_2"),
        (Keycode::KP_3, "KP_3"), (Keycode::KP_4, "KP_4"), (Keycode::KP_5, "KP_5"),
        (Keycode::KP_6, "KP_6"), (Keycode::KP_7, "KP_7"), (Keycode::KP_8, "KP_8"),
        (Keycode::KP_9, "KP_9"),
        (Keycode::KP_DIVIDE, "KP_Divide"), (Keycode::KP_MULTIPLY, "KP_Multiply"),
        (Keycode::KP_MINUS, "KP_Subtract"), (Keycode::KP_PLUS, "KP_Add"),
        (Keycode::KP_PERIOD, "KP_Decimal"),
        (Keycode::F1, "F1"), (Keycode::F2, "F2"), (Keycode::F3, "F3"),
        (Keycode::F4, "F4"), (Keycode::F5, "F5"), (Keycode::F6, "F6"),
        (Keycode::F7, "F7"), (Keycode::F8, "F8"), (Keycode::F9, "F9"),
        (Keycode::F10, "F10"), (Keycode::F11, "F11"), (Keycode::F12, "F12"),
    ]
}

fn special_keysym(key: Keycode) -> Option<u32> {
    special_table()
        .into_iter()
        .find(|(k, _)| *k == key)
        .and_then(|(_, name)| keysyms::for_name(name))
}

/// RFB pointer-mask bit position for a mouse button, if we forward it.
fn button_bit(button: u8) -> Option<u8> {
    match button {
        1..=5 => Some(button - 1),
        _ => None,
    }
}

/// Keysyms for typing `text` a character at a time. Characters with no
/// keysym are skipped.
pub fn keysyms_for_text(text: &str) -> Vec<u32> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    text.chars()
        .filter_map(|c| match c {
            '\n' => keysyms::for_name("Return"),
            '\t' => keysyms::for_name("Tab"),
            _ => keysyms::for_char(c),
        })
        .collect()
}

fn resolve_keysym(key: Keycode, ch: Option<char>) -> Option<u32> {
    // A printable character carries the shift state: Shift+2 arrives as '@'.
    if let Some(c) = ch {
        if (0x20..0x7F).contains(&(c as u32)) {
            return keysyms::for_char(c);
        }
    }
    // Otherwise fall back to the key itself (Ctrl+C has no character).
    let code = key.into_i32();
    if (0x20..0x7F).contains(&code) {
        return keysyms::for_char(code as u8 as char);
    }
    special_keysym(key)
}

/// Remembers which keysym each held key was pressed with. `Debug` shows
/// only how many keys are held: which ones would spell out what is typed.
#[derive(Default)]
pub struct KeyTracker {
    held: Vec<(Keycode, u32)>,
}

impl std::fmt::Debug for KeyTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "KeyTracker {{ held: {} keys }}", self.held.len())
    }
}

impl KeyTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Keysym to send down, or None if the key has no mapping.
    pub fn press(&mut self, key: Keycode, ch: Option<char>) -> Option<u32> {
        let keysym = resolve_keysym(key, ch)?;
        match self.held.iter_mut().find(|(k, _)| *k == key) {
            Some(entry) => entry.1 = keysym,
            None => self.held.push((key, keysym)),
        }
        Some(keysym)
    }

    /// Keysym to send up, or None if we never sent it down.
    pub fn release(&mut self, key: Keycode) -> Option<u32> {
        let i = self.held.iter().position(|(k, _)| *k == key)?;
        Some(self.held.remove(i).1)
    }

    /// Every held keysym, clearing the record.
    pub fn release_all(&mut self) -> Vec<u32> {
        self.held.drain(..).map(|(_, s)| s).collect()
    }
}

/// What the translator needs from the window and its toolbar.
pub trait InputTarget {
    fn to_remote(&self, pos: (i32, i32)) -> Option<(u16, u16)>;
    /// [`InputTarget::to_remote`] for any position, moved onto the nearest
    /// pixel of the image first; `None` only when no image is showing.
    fn to_remote_clamped(&self, pos: (i32, i32)) -> Option<(u16, u16)>;
    fn toolbar_consumes(&self, pos: (i32, i32)) -> bool;
    fn toolbar_action_at(&self, pos: (i32, i32)) -> Option<Action>;
    fn toolbar_visible(&self) -> bool;
    fn toolbar_hovered(&self) -> Option<usize>;
    fn pointer_moved(&mut self, pos: (i32, i32));
    fn pointer_left(&mut self);
    fn resize(&mut self, w: i32, h: i32);
    fn set_focused(&mut self, focused: bool);
    fn act(&mut self, action: Action);
}

/// What a frame's worth of local events amounts to.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct InputBatch {
    pub payload: Vec<u8>,
    pub quit: bool,
    pub redraw: bool,
    /// Keys or clicks were forwarded, so the remote may be about to change.
    pub input: bool,
}

fn local_shortcut(key: Keycode, ctrl: bool, alt: bool) -> Option<Action> {
    if !(ctrl && alt) {
        return None;
    }
    match key {
        Keycode::F => Some(Action::Fullscreen),
        Keycode::K => Some(Action::Keyboard),
        Keycode::V => Some(Action::Paste),
        Keycode::R => Some(Action::Refresh),
        Keycode::S => Some(Action::Screen),
        _ => None,
    }
}

/// Turns local input events into RFB messages.
///
/// Pointer motion is coalesced to one message per frame; button transitions
/// are emitted individually so a fast click still reaches the remote.
/// `Debug` counts held keys rather than naming them (see [`KeyTracker`]).
#[derive(Debug, Default)]
pub struct InputTranslator {
    keys: KeyTracker,
    buttons: u8,
    pos: (i32, i32),
    /// Buttons whose press the toolbar took; the matching release is hidden too.
    swallowed: HashSet<u8>,
}

impl InputTranslator {
    pub fn new() -> Self {
        Self::default()
    }

    fn pointer(&self, target: &dyn InputTarget, pos: (i32, i32), buttons: Option<u8>) -> Vec<u8> {
        match target.to_remote(pos) {
            None => Vec::new(),
            Some((x, y)) => pointer_event(buttons.unwrap_or(self.buttons), x, y).to_vec(),
        }
    }

    /// The current button state at `pos`, or at the nearest image pixel when
    /// `pos` is off the image: a release the remote is owed must reach it
    /// wherever the pointer is, or the button sticks down there.
    fn pointer_clamped(&self, target: &dyn InputTarget, pos: (i32, i32)) -> Vec<u8> {
        match target.to_remote_clamped(pos) {
            None => Vec::new(),
            Some((x, y)) => pointer_event(self.buttons, x, y).to_vec(),
        }
    }

    pub fn translate(&mut self, events: &[InputEvent], target: &mut dyn InputTarget) -> InputBatch {
        let mut out: Vec<u8> = Vec::new();
        let mut quit = false;
        let mut redraw = false;
        let mut forwarded = false;
        let mut motion: Option<(i32, i32)> = None;

        for event in events {
            match *event {
                InputEvent::Quit => {
                    quit = true;
                    break;
                }
                InputEvent::Resized { w, h } => {
                    target.resize(w, h);
                    redraw = true;
                }
                InputEvent::KeyDown { key, ch, ctrl, alt } => {
                    if let Some(action) = local_shortcut(key, ctrl, alt) {
                        target.act(action);
                        redraw = true;
                        continue;
                    }
                    if let Some(keysym) = self.keys.press(key, ch) {
                        out.extend_from_slice(&key_event(keysym, true));
                        forwarded = true;
                    }
                }
                InputEvent::KeyUp { key } => {
                    if let Some(keysym) = self.keys.release(key) {
                        out.extend_from_slice(&key_event(keysym, false));
                        forwarded = true;
                    }
                }
                InputEvent::Motion { x, y } => {
                    let pos = (x, y);
                    self.pos = pos;
                    let was_visible = target.toolbar_visible();
                    let was_hovered = target.toolbar_hovered();
                    target.pointer_moved(pos);
                    // A changed hover changes which tooltip is showing.
                    if target.toolbar_visible() != was_visible
                        || target.toolbar_hovered() != was_hovered
                    {
                        redraw = true;
                    }
                    // Motion across the bar must not drag the remote cursor.
                    motion = if target.toolbar_consumes(pos) { None } else { Some(pos) };
                }
                InputEvent::Button { button, down, x, y } => {
                    let pos = (x, y);
                    self.pos = pos;
                    let held = button_bit(button).filter(|bit| self.buttons & (1 << bit) != 0);
                    if let (false, Some(bit)) = (down, held) {
                        // The remote saw this press: release it there, even
                        // over the toolbar, the letterbox or outside.
                        self.buttons &= !(1 << bit);
                        self.swallowed.remove(&button);
                        out.extend(self.pointer_clamped(target, pos));
                        motion = None;
                        forwarded = true;
                        continue;
                    }
                    if target.toolbar_consumes(pos) {
                        motion = None;
                        if down {
                            self.swallowed.insert(button);
                            match target.toolbar_action_at(pos) {
                                Some(Action::Disconnect) => {
                                    quit = true;
                                    break;
                                }
                                Some(action) => {
                                    target.act(action);
                                    redraw = true;
                                }
                                None => {}
                            }
                        } else {
                            self.swallowed.remove(&button);
                        }
                        continue;
                    }
                    if !down && self.swallowed.remove(&button) {
                        continue;
                    }
                    if let Some(bit) = button_bit(button) {
                        if down {
                            self.buttons |= 1 << bit;
                        } else {
                            self.buttons &= !(1 << bit);
                        }
                        out.extend(self.pointer(target, pos, None));
                        motion = None;
                        forwarded = true;
                    }
                }
                InputEvent::Wheel { y } => {
                    if target.toolbar_consumes(self.pos) {
                        continue;
                    }
                    let bit = if y > 0 { 3 } else { 4 };
                    for _ in 0..y.abs().min(MAX_WHEEL_STEPS) {
                        out.extend(self.pointer(target, self.pos, Some(self.buttons | (1 << bit))));
                        out.extend(self.pointer(target, self.pos, None));
                    }
                }
                InputEvent::PointerLeft => {
                    if target.toolbar_hovered().is_some() {
                        redraw = true;
                    }
                    target.pointer_left();
                }
                InputEvent::FocusLost => {
                    // Held modifiers would stick down on the remote, and the
                    // keyboard grab must go so it cannot steal keys.
                    target.set_focused(false);
                    for keysym in self.keys.release_all() {
                        out.extend_from_slice(&key_event(keysym, false));
                    }
                    if self.buttons != 0 {
                        self.buttons = 0;
                        out.extend(self.pointer_clamped(target, self.pos));
                    }
                }
                InputEvent::FocusGained => {
                    target.set_focused(true);
                    redraw = true;
                }
            }
        }

        if let Some(pos) = motion {
            out.extend(self.pointer(target, pos, None));
        }
        InputBatch { payload: out, quit, redraw, input: forwarded }
    }
}

/// Decides when a full refresh is owed: once input has settled, and, given an
/// `interval`, whenever that long has passed since the last one.
#[derive(Debug)]
pub struct AutoRefresh {
    delay: Duration,
    interval: Option<Duration>,
    last: Option<Instant>,
    refreshed: Instant,
}

impl AutoRefresh {
    pub fn new(delay: Duration, interval: Option<Duration>, now: Instant) -> Self {
        Self { delay, interval, last: None, refreshed: now }
    }

    pub fn note_input(&mut self, now: Instant) {
        self.last = Some(now);
    }

    /// When [`AutoRefresh::due`] will next turn true if no more input comes,
    /// so a caller can sleep until then. `None` means never.
    pub fn next_due(&self) -> Option<Instant> {
        let settled = self.last.map(|l| l + self.delay);
        let stale = self.interval.map(|i| self.refreshed + i);
        match (settled, stale) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// True once per burst of input, when it has been quiet long enough, or
    /// once the interval has passed since the last refresh of either kind.
    pub fn due(&mut self, now: Instant) -> bool {
        let settled = self.last.is_some_and(|l| now.duration_since(l) >= self.delay);
        let stale = self
            .interval
            .is_some_and(|i| now.duration_since(self.refreshed) >= i);
        if !(settled || stale) {
            return false;
        }
        self.last = None;
        self.refreshed = now;
        true
    }
}

/// Keysyms waiting to be typed into the remote, drained a few per frame.
/// `Debug` shows only how many: pasted text may be a password.
#[derive(Default)]
pub struct PendingText {
    queue: Vec<u32>,
}

impl std::fmt::Debug for PendingText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PendingText {{ queued: {} keys }}", self.queue.len())
    }
}

impl PendingText {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn request(&mut self, keysyms: Vec<u32>) {
        self.queue.extend(keysyms);
    }

    pub fn take(&mut self, n: usize) -> Vec<u32> {
        let n = n.min(self.queue.len());
        self.queue.drain(..n).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XK_A_LOWER: u32 = 0x61;
    const XK_A_UPPER: u32 = 0x41;
    const XK_CONTROL_L: u32 = 0xFFE3;
    const LEFT: u8 = 1;
    const MIDDLE: u8 = 2;
    const RIGHT: u8 = 3;
    const BAR: i32 = 36;
    const Y: i32 = BAR + 30;

    fn kd(key: Keycode, ch: Option<char>) -> InputEvent {
        InputEvent::KeyDown { key, ch, ctrl: false, alt: false }
    }
    fn kd_ca(key: Keycode, ch: Option<char>) -> InputEvent {
        InputEvent::KeyDown { key, ch, ctrl: true, alt: true }
    }
    fn ku(key: Keycode) -> InputEvent {
        InputEvent::KeyUp { key }
    }
    fn mv(x: i32, y: i32) -> InputEvent {
        InputEvent::Motion { x, y }
    }
    fn btn(button: u8, down: bool, pos: (i32, i32)) -> InputEvent {
        InputEvent::Button { button, down, x: pos.0, y: pos.1 }
    }
    fn down_key(k: u32) -> Vec<u8> {
        key_event(k, true).to_vec()
    }
    fn up_key(k: u32) -> Vec<u8> {
        key_event(k, false).to_vec()
    }
    fn ptr(mask: u8, x: u16, y: u16) -> Vec<u8> {
        pointer_event(mask, x, y).to_vec()
    }

    /// Keysyms for "secret" ('s' is 115, 'e' 101, ...) must not appear.
    fn shows_no_keysyms(text: &str) {
        for keysym in keysyms_for_text("secret") {
            assert!(!text.contains(&keysym.to_string()), "keysym {keysym} in {text}");
        }
    }

    #[test]
    fn debug_output_never_shows_queued_keysyms() {
        let mut pending = PendingText::new();
        pending.request(keysyms_for_text("secret"));
        let text = format!("{pending:?}");
        shows_no_keysyms(&text);
        assert!(text.contains("6 keys"), "{text}");
    }

    #[test]
    fn debug_output_never_shows_held_keysyms() {
        let (mut t, mut w) = translator(false);
        let keys = [(Keycode::S, 's'), (Keycode::E, 'e'), (Keycode::C, 'c'), (Keycode::R, 'r'), (Keycode::T, 't')];
        let events: Vec<InputEvent> = keys.iter().map(|&(k, c)| kd(k, Some(c))).collect();
        run(&mut t, &mut w, &events);
        let text = format!("{t:?}");
        shows_no_keysyms(&text);
        assert!(text.contains("5 keys"), "{text}");
        let mut tracker = KeyTracker::new();
        tracker.press(Keycode::S, Some('s'));
        shows_no_keysyms(&format!("{tracker:?}"));
    }

    const BUTTONS: [Action; 7] = [
        Action::Fullscreen, Action::Keyboard, Action::Colours, Action::Paste,
        Action::Refresh, Action::Screen, Action::Disconnect,
    ];

    /// Maps window to remote 1:1; negative coordinates are the letterbox.
    /// The toolbar is a 36px strip of seven 36px buttons starting at x=10.
    struct FakeTarget {
        fullscreen: bool,
        visible: bool,
        hovered: Option<usize>,
        resized: Option<(i32, i32)>,
        acts: Vec<Action>,
        focus_changes: Vec<bool>,
    }

    impl FakeTarget {
        fn new(fullscreen: bool) -> Self {
            Self {
                fullscreen,
                visible: !fullscreen,
                hovered: None,
                resized: None,
                acts: Vec::new(),
                focus_changes: Vec::new(),
            }
        }
        fn center(action: Action) -> (i32, i32) {
            let i = BUTTONS.iter().position(|a| *a == action).unwrap() as i32;
            (10 + i * 40 + 18, BAR / 2)
        }
        fn button_at(&self, pos: (i32, i32)) -> Option<usize> {
            if !self.visible || pos.1 < 0 || pos.1 >= BAR {
                return None;
            }
            let rel = pos.0 - 10;
            (rel >= 0 && rel % 40 < 36 && rel / 40 < 7).then(|| (rel / 40) as usize)
        }
        fn count(&self, a: Action) -> usize {
            self.acts.iter().filter(|x| **x == a).count()
        }
    }

    impl InputTarget for FakeTarget {
        fn to_remote(&self, pos: (i32, i32)) -> Option<(u16, u16)> {
            (pos.0 >= 0 && pos.1 >= 0).then(|| (pos.0 as u16, pos.1 as u16))
        }
        fn to_remote_clamped(&self, pos: (i32, i32)) -> Option<(u16, u16)> {
            Some((pos.0.max(0) as u16, pos.1.max(0) as u16))
        }
        fn toolbar_consumes(&self, pos: (i32, i32)) -> bool {
            self.visible && pos.1 < BAR
        }
        fn toolbar_action_at(&self, pos: (i32, i32)) -> Option<Action> {
            self.button_at(pos).map(|i| BUTTONS[i])
        }
        fn toolbar_visible(&self) -> bool {
            self.visible
        }
        fn toolbar_hovered(&self) -> Option<usize> {
            self.hovered
        }
        fn pointer_moved(&mut self, pos: (i32, i32)) {
            if self.fullscreen {
                if pos.1 <= 0 {
                    self.visible = true;
                } else if pos.1 >= BAR {
                    self.visible = false;
                }
            }
            self.hovered = self.button_at(pos);
        }
        fn pointer_left(&mut self) {
            self.hovered = None;
        }
        fn resize(&mut self, w: i32, h: i32) {
            self.resized = Some((w, h));
        }
        fn set_focused(&mut self, focused: bool) {
            self.focus_changes.push(focused);
        }
        fn act(&mut self, action: Action) {
            self.acts.push(action);
            if action == Action::Fullscreen {
                self.fullscreen = !self.fullscreen;
                self.visible = !self.fullscreen;
            }
        }
    }

    fn translator(fullscreen: bool) -> (InputTranslator, FakeTarget) {
        (InputTranslator::new(), FakeTarget::new(fullscreen))
    }

    fn run(t: &mut InputTranslator, w: &mut FakeTarget, events: &[InputEvent]) -> InputBatch {
        t.translate(events, w)
    }

    // --- test_input_map.py ---------------------------------------------------

    #[test]
    fn plain_letter_maps_to_its_keysym() {
        assert_eq!(KeyTracker::new().press(Keycode::A, Some('a')), Some(XK_A_LOWER));
    }

    #[test]
    fn shifted_letter_sends_the_uppercase_keysym() {
        assert_eq!(KeyTracker::new().press(Keycode::A, Some('A')), Some(XK_A_UPPER));
    }

    #[test]
    fn shifted_digit_sends_the_symbol_not_the_digit() {
        assert_eq!(KeyTracker::new().press(Keycode::Num2, Some('@')), Some(0x40));
    }

    #[test]
    fn control_combination_maps_to_the_base_letter() {
        assert_eq!(KeyTracker::new().press(Keycode::C, Some('\x03')), Some(0x63));
        assert_eq!(KeyTracker::new().press(Keycode::C, None), Some(0x63));
    }

    #[test]
    fn named_key_with_no_printable_character_uses_the_special_table() {
        let mut t = KeyTracker::new();
        assert_eq!(t.press(Keycode::RETURN, Some('\r')), Some(0xFF0D));
        assert_eq!(t.press(Keycode::BACKSPACE, Some('\x08')), Some(0xFF08));
        assert_eq!(t.press(Keycode::LEFT, None), Some(0xFF51));
        assert_eq!(t.press(Keycode::F1, None), Some(0xFFBE));
        assert_eq!(t.press(Keycode::LCTRL, None), Some(XK_CONTROL_L));
    }

    #[test]
    fn every_special_table_name_resolves() {
        for (key, name) in special_table() {
            assert!(keysyms::for_name(name).is_some(), "{name}");
            assert!(special_keysym(key).is_some(), "{name}");
        }
    }

    #[test]
    fn release_returns_the_keysym_that_was_pressed() {
        let mut t = KeyTracker::new();
        t.press(Keycode::A, Some('A'));
        assert_eq!(t.release(Keycode::A), Some(XK_A_UPPER));
    }

    #[test]
    fn releasing_a_key_that_was_never_pressed_sends_nothing() {
        assert_eq!(KeyTracker::new().release(Keycode::A), None);
    }

    #[test]
    fn a_key_cannot_be_released_twice() {
        let mut t = KeyTracker::new();
        t.press(Keycode::A, Some('a'));
        t.release(Keycode::A);
        assert_eq!(t.release(Keycode::A), None);
    }

    #[test]
    fn release_all_frees_every_held_key_and_forgets_them() {
        let mut t = KeyTracker::new();
        t.press(Keycode::LCTRL, None);
        t.press(Keycode::A, Some('a'));
        let mut all = t.release_all();
        all.sort();
        assert_eq!(all, vec![XK_A_LOWER, XK_CONTROL_L]);
        assert!(t.release_all().is_empty());
    }

    #[test]
    fn unmappable_key_is_ignored() {
        assert_eq!(KeyTracker::new().press(Keycode::MODE, None), None);
    }

    #[test]
    fn mouse_buttons_map_to_their_rfb_bit_positions() {
        assert_eq!(button_bit(1), Some(0));
        assert_eq!(button_bit(2), Some(1));
        assert_eq!(button_bit(3), Some(2));
        assert_eq!(button_bit(4), Some(3));
        assert_eq!(button_bit(5), Some(4));
    }

    #[test]
    fn unknown_mouse_button_has_no_bit() {
        assert_eq!(button_bit(9), None);
    }

    #[test]
    fn plain_text_becomes_one_keysym_per_character() {
        assert_eq!(keysyms_for_text("ab"), vec![0x61, 0x62]);
    }

    #[test]
    fn capitals_and_symbols_use_their_own_keysyms() {
        assert_eq!(keysyms_for_text("A@"), vec![0x41, 0x40]);
    }

    #[test]
    fn newlines_become_return_and_tabs_become_tab() {
        assert_eq!(
            keysyms_for_text("a\nb\tc"),
            vec![0x61, 0xFF0D, 0x62, 0xFF09, 0x63]
        );
    }

    #[test]
    fn carriage_returns_do_not_produce_a_second_return() {
        assert_eq!(keysyms_for_text("a\r\nb"), vec![0x61, 0xFF0D, 0x62]);
    }

    #[test]
    fn accented_latin_characters_survive() {
        assert_eq!(keysyms_for_text("café").len(), 4);
    }

    #[test]
    fn characters_with_no_keysym_are_skipped_not_fatal() {
        assert_eq!(keysyms_for_text("a\u{1F600}b"), vec![0x61, 0x62]);
    }

    #[test]
    fn empty_text_produces_nothing() {
        assert!(keysyms_for_text("").is_empty());
    }

    #[test]
    fn paste_skips_characters_without_keysyms() {
        assert_eq!(keysyms_for_text("a😀\r\nb"), vec![97, 65293, 98]);
    }

    // --- from_sdl ------------------------------------------------------------

    fn sdl_keydown(key: Keycode, keymod: Mod) -> Event {
        Event::KeyDown {
            timestamp: 0,
            window_id: 0,
            keycode: Some(key),
            scancode: None,
            keymod,
            repeat: false,
        }
    }

    fn sdl_text(s: &str) -> Event {
        Event::TextInput { timestamp: 0, window_id: 0, text: s.to_string() }
    }

    #[test]
    fn from_sdl_pairs_keydown_with_textinput() {
        let out = from_sdl(vec![
            sdl_keydown(Keycode::Num2, Mod::LSHIFTMOD),
            sdl_text("@"),
        ]);
        assert_eq!(
            out,
            vec![InputEvent::KeyDown { key: Keycode::Num2, ch: Some('@'), ctrl: false, alt: false }]
        );
    }

    #[test]
    fn from_sdl_reads_ctrl_and_alt_from_either_side() {
        let out = from_sdl(vec![sdl_keydown(Keycode::F, Mod::RCTRLMOD | Mod::LALTMOD)]);
        assert_eq!(
            out,
            vec![InputEvent::KeyDown { key: Keycode::F, ch: None, ctrl: true, alt: true }]
        );
    }

    #[test]
    fn from_sdl_drops_a_stray_textinput() {
        assert!(from_sdl(vec![sdl_text("x")]).is_empty());
    }

    #[test]
    fn from_sdl_maps_mouse_and_window_events() {
        let win = |e| Event::Window { timestamp: 0, window_id: 0, win_event: e };
        let out = from_sdl(vec![
            Event::MouseButtonDown {
                timestamp: 0, window_id: 0, which: 0, mouse_btn: MouseButton::Right,
                clicks: 1, x: 3, y: 4,
            },
            Event::MouseButtonUp {
                timestamp: 0, window_id: 0, which: 0, mouse_btn: MouseButton::X1,
                clicks: 1, x: 3, y: 4,
            },
            win(WindowEvent::FocusLost),
            win(WindowEvent::FocusGained),
            win(WindowEvent::Leave),
            win(WindowEvent::SizeChanged(640, 480)),
            win(WindowEvent::Resized(640, 480)),
            win(WindowEvent::Exposed),
        ]);
        assert_eq!(
            out,
            vec![
                InputEvent::Button { button: 3, down: true, x: 3, y: 4 },
                InputEvent::Button { button: 8, down: false, x: 3, y: 4 },
                InputEvent::FocusLost,
                InputEvent::FocusGained,
                InputEvent::PointerLeft,
                InputEvent::Resized { w: 640, h: 480 },
            ]
        );
    }

    #[test]
    fn ctrl_c_without_textinput_sends_c() {
        let (mut t, mut w) = translator(false);
        let events = [InputEvent::KeyDown { key: Keycode::C, ch: None, ctrl: true, alt: false }];
        assert_eq!(run(&mut t, &mut w, &events).payload, down_key(99));
    }

    // --- test_input_session.py: translator -----------------------------------

    #[test]
    fn key_press_sends_a_down_event() {
        let (mut t, mut w) = translator(false);
        let b = run(&mut t, &mut w, &[kd(Keycode::A, Some('a'))]);
        assert_eq!(b.payload, down_key(XK_A_LOWER));
    }

    #[test]
    fn key_release_sends_up_for_the_keysym_that_went_down() {
        let (mut t, mut w) = translator(false);
        run(&mut t, &mut w, &[kd(Keycode::A, Some('A'))]);
        let b = run(&mut t, &mut w, &[ku(Keycode::A)]);
        assert_eq!(b.payload, up_key(XK_A_UPPER));
    }

    #[test]
    fn unmappable_key_sends_nothing() {
        let (mut t, mut w) = translator(false);
        assert!(run(&mut t, &mut w, &[kd(Keycode::MODE, None)]).payload.is_empty());
    }

    #[test]
    fn quit_event_is_reported() {
        let (mut t, mut w) = translator(false);
        assert!(run(&mut t, &mut w, &[InputEvent::Quit]).quit);
    }

    #[test]
    fn resize_resizes_the_window_and_asks_for_a_redraw() {
        let (mut t, mut w) = translator(false);
        let b = run(&mut t, &mut w, &[InputEvent::Resized { w: 800, h: 600 }]);
        assert_eq!(w.resized, Some((800, 600)));
        assert!(b.redraw);
    }

    #[test]
    fn motion_is_coalesced_to_the_final_position() {
        let (mut t, mut w) = translator(false);
        let b = run(&mut t, &mut w, &[mv(1, Y + 1), mv(2, Y + 2), mv(3, Y + 3)]);
        assert_eq!(b.payload, ptr(0, 3, (Y + 3) as u16));
    }

    #[test]
    fn a_click_within_one_batch_still_sends_press_and_release() {
        let (mut t, mut w) = translator(false);
        let b = run(&mut t, &mut w, &[btn(LEFT, true, (10, Y)), btn(LEFT, false, (10, Y))]);
        let mut expected = ptr(0b1, 10, Y as u16);
        expected.extend(ptr(0, 10, Y as u16));
        assert_eq!(b.payload, expected);
    }

    #[test]
    fn drag_carries_the_held_button_through_the_motion() {
        let (mut t, mut w) = translator(false);
        let b = run(&mut t, &mut w, &[btn(LEFT, true, (5, Y)), mv(9, Y + 9)]);
        let mut expected = ptr(0b1, 5, Y as u16);
        expected.extend(ptr(0b1, 9, (Y + 9) as u16));
        assert_eq!(b.payload, expected);
    }

    #[test]
    fn button_state_survives_across_batches() {
        let (mut t, mut w) = translator(false);
        run(&mut t, &mut w, &[btn(RIGHT, true, (0, Y))]);
        let b = run(&mut t, &mut w, &[mv(4, Y + 4)]);
        assert_eq!(b.payload, ptr(0b100, 4, (Y + 4) as u16));
    }

    #[test]
    fn middle_button_uses_its_own_bit() {
        let (mut t, mut w) = translator(false);
        let b = run(&mut t, &mut w, &[btn(MIDDLE, true, (1, Y))]);
        assert_eq!(b.payload, ptr(0b10, 1, Y as u16));
    }

    #[test]
    fn wheel_sends_a_press_and_release_at_the_last_known_position() {
        let (mut t, mut w) = translator(false);
        run(&mut t, &mut w, &[mv(7, Y + 8)]);
        let b = run(&mut t, &mut w, &[InputEvent::Wheel { y: 1 }]);
        let mut expected = ptr(0b1000, 7, (Y + 8) as u16);
        expected.extend(ptr(0, 7, (Y + 8) as u16));
        assert_eq!(b.payload, expected);
    }

    #[test]
    fn wheel_down_uses_the_other_button() {
        let (mut t, mut w) = translator(false);
        run(&mut t, &mut w, &[mv(0, Y)]);
        let b = run(&mut t, &mut w, &[InputEvent::Wheel { y: -1 }]);
        let mut expected = ptr(0b10000, 0, Y as u16);
        expected.extend(ptr(0, 0, Y as u16));
        assert_eq!(b.payload, expected);
    }

    #[test]
    fn wheel_repeats_are_capped() {
        let (mut t, mut w) = translator(false);
        run(&mut t, &mut w, &[mv(0, Y)]);
        let b = run(&mut t, &mut w, &[InputEvent::Wheel { y: 99 }]);
        assert_eq!(b.payload.len(), 2 * 6 * 5);
    }

    #[test]
    fn pointer_outside_the_image_sends_nothing() {
        let (mut t, mut w) = translator(false);
        assert!(run(&mut t, &mut w, &[mv(-5, Y)]).payload.is_empty());
    }

    #[test]
    fn losing_focus_releases_every_held_key() {
        let (mut t, mut w) = translator(false);
        run(&mut t, &mut w, &[kd(Keycode::LCTRL, None), kd(Keycode::A, Some('a'))]);
        let b = run(&mut t, &mut w, &[InputEvent::FocusLost]);
        let has = |needle: Vec<u8>| b.payload.windows(8).any(|c| c == &needle[..]);
        assert!(has(up_key(XK_CONTROL_L)));
        assert!(has(up_key(XK_A_LOWER)));
    }

    #[test]
    fn losing_focus_also_releases_held_buttons() {
        let (mut t, mut w) = translator(false);
        run(&mut t, &mut w, &[btn(LEFT, true, (3, Y))]);
        let b = run(&mut t, &mut w, &[InputEvent::FocusLost]);
        assert!(b.payload.ends_with(&ptr(0, 3, Y as u16)));
    }

    #[test]
    fn clicking_fullscreen_toggles_and_forwards_nothing() {
        let (mut t, mut w) = translator(false);
        let at = FakeTarget::center(Action::Fullscreen);
        let b = run(&mut t, &mut w, &[btn(LEFT, true, at), btn(LEFT, false, at)]);
        assert_eq!(w.count(Action::Fullscreen), 1);
        assert!(b.payload.is_empty(), "a toolbar click must not reach the remote");
        assert!(b.redraw);
    }

    #[test]
    fn clicking_disconnect_ends_the_session() {
        let (mut t, mut w) = translator(false);
        let b = run(&mut t, &mut w, &[btn(LEFT, true, FakeTarget::center(Action::Disconnect))]);
        assert!(b.quit);
        assert!(b.payload.is_empty());
    }

    #[test]
    fn clicking_empty_toolbar_space_does_nothing_at_all() {
        let (mut t, mut w) = translator(false);
        let b = run(&mut t, &mut w, &[btn(LEFT, true, (400, 5))]);
        assert!(w.acts.is_empty());
        assert!(b.payload.is_empty());
    }

    #[test]
    fn motion_across_the_toolbar_is_not_forwarded() {
        let (mut t, mut w) = translator(false);
        assert!(run(&mut t, &mut w, &[mv(400, 5)]).payload.is_empty());
    }

    #[test]
    fn moving_onto_a_button_redraws_for_its_tooltip() {
        let (mut t, mut w) = translator(false);
        let on = FakeTarget::center(Action::Paste);
        assert!(run(&mut t, &mut w, &[mv(on.0, on.1)]).redraw);
        // Still on the same button: the tooltip is already up.
        assert!(!run(&mut t, &mut w, &[mv(on.0 + 1, on.1)]).redraw);
        assert!(run(&mut t, &mut w, &[mv(400, BAR + 1)]).redraw);
    }

    #[test]
    fn the_pointer_leaving_the_window_takes_the_tooltip_down() {
        let (mut t, mut w) = translator(false);
        let on = FakeTarget::center(Action::Paste);
        run(&mut t, &mut w, &[mv(on.0, on.1)]);
        assert!(run(&mut t, &mut w, &[InputEvent::PointerLeft]).redraw);
        assert_eq!(w.hovered, None);
    }

    #[test]
    fn motion_below_the_toolbar_is_forwarded() {
        let (mut t, mut w) = translator(false);
        let b = run(&mut t, &mut w, &[mv(400, BAR + 1)]);
        assert_eq!(b.payload, ptr(0, 400, (BAR + 1) as u16));
    }

    #[test]
    fn a_hidden_toolbar_forwards_the_whole_window() {
        let (mut t, mut w) = translator(true);
        let b = run(&mut t, &mut w, &[mv(400, 5)]);
        assert_eq!(b.payload, ptr(0, 400, 5));
    }

    #[test]
    fn reaching_the_top_edge_in_fullscreen_reveals_the_bar_and_redraws() {
        let (mut t, mut w) = translator(true);
        let b = run(&mut t, &mut w, &[mv(400, 0)]);
        assert!(w.visible);
        assert!(b.redraw);
    }

    #[test]
    fn revealing_the_bar_swallows_the_motion_that_revealed_it() {
        let (mut t, mut w) = translator(true);
        assert!(run(&mut t, &mut w, &[mv(400, 0)]).payload.is_empty());
    }

    #[test]
    fn a_wheel_over_the_toolbar_is_not_forwarded() {
        let (mut t, mut w) = translator(false);
        run(&mut t, &mut w, &[mv(400, 5)]);
        assert!(run(&mut t, &mut w, &[InputEvent::Wheel { y: 1 }]).payload.is_empty());
    }

    fn click_button_acts(action: Action) {
        let (mut t, mut w) = translator(false);
        let b = run(&mut t, &mut w, &[btn(LEFT, true, FakeTarget::center(action))]);
        assert_eq!(w.count(action), 1);
        assert!(b.payload.is_empty(), "a toolbar click must not reach the remote");
        assert!(b.redraw);
    }

    #[test]
    fn clicking_the_colour_button_cycles_the_depth() {
        click_button_acts(Action::Colours);
    }

    #[test]
    fn clicking_the_screen_button_cycles_the_screen() {
        click_button_acts(Action::Screen);
    }

    #[test]
    fn clicking_paste_types_the_clipboard() {
        click_button_acts(Action::Paste);
    }

    #[test]
    fn clicking_refresh_refreshes_the_screen() {
        click_button_acts(Action::Refresh);
    }

    #[test]
    fn clicking_the_keys_button_toggles_the_grab() {
        click_button_acts(Action::Keyboard);
    }

    fn shortcut_case(key: Keycode, action: Action) {
        let (mut t, mut w) = translator(false);
        let b = run(&mut t, &mut w, &[kd_ca(key, None)]);
        assert_eq!(w.count(action), 1);
        assert!(b.payload.is_empty());
        assert!(b.redraw);
        assert!(!b.input);
    }

    #[test]
    fn ctrl_alt_s_cycles_the_screen_without_sending_an_s() {
        shortcut_case(Keycode::S, Action::Screen);
    }

    #[test]
    fn ctrl_alt_f_toggles_fullscreen_without_reaching_the_remote() {
        shortcut_case(Keycode::F, Action::Fullscreen);
    }

    #[test]
    fn ctrl_alt_v_types_the_clipboard_without_sending_a_v() {
        shortcut_case(Keycode::V, Action::Paste);
    }

    #[test]
    fn ctrl_alt_r_refreshes_the_screen_without_sending_an_r() {
        shortcut_case(Keycode::R, Action::Refresh);
    }

    #[test]
    fn ctrl_alt_k_toggles_the_keyboard_grab_without_reaching_the_remote() {
        shortcut_case(Keycode::K, Action::Keyboard);
    }

    #[test]
    fn releasing_the_shortcut_key_sends_nothing_either() {
        let (mut t, mut w) = translator(false);
        run(&mut t, &mut w, &[kd_ca(Keycode::F, None)]);
        assert!(run(&mut t, &mut w, &[ku(Keycode::F)]).payload.is_empty());
    }

    #[test]
    fn plain_f_still_reaches_the_remote() {
        let (mut t, mut w) = translator(false);
        let b = run(&mut t, &mut w, &[kd(Keycode::F, Some('f'))]);
        assert!(w.acts.is_empty());
        assert_eq!(b.payload, down_key(0x66));
    }

    #[test]
    fn plain_v_still_reaches_the_remote() {
        let (mut t, mut w) = translator(false);
        let b = run(&mut t, &mut w, &[kd(Keycode::V, Some('v'))]);
        assert!(w.acts.is_empty());
        assert_eq!(b.payload, down_key(0x76));
    }

    #[test]
    fn plain_k_still_reaches_the_remote() {
        let (mut t, mut w) = translator(false);
        let b = run(&mut t, &mut w, &[kd(Keycode::K, Some('k'))]);
        assert!(w.acts.is_empty());
        assert_eq!(b.payload, down_key(0x6B));
    }

    #[test]
    fn ctrl_f_alone_is_not_the_shortcut() {
        let (mut t, mut w) = translator(false);
        let ev = InputEvent::KeyDown { key: Keycode::F, ch: Some('\x06'), ctrl: true, alt: false };
        let b = run(&mut t, &mut w, &[ev]);
        assert!(w.acts.is_empty());
        assert_eq!(b.payload, down_key(0x66));
    }

    #[test]
    fn a_release_whose_press_the_toolbar_took_is_also_swallowed() {
        let (mut t, mut w) = translator(false);
        run(&mut t, &mut w, &[btn(LEFT, true, FakeTarget::center(Action::Fullscreen))]);
        assert!(!w.visible, "entering fullscreen hides the bar");
        let b = run(&mut t, &mut w, &[btn(LEFT, false, (400, Y))]);
        assert!(b.payload.is_empty());
    }

    // --- a press the remote has is always released -------------------------

    #[test]
    fn a_remote_press_released_over_the_toolbar_is_still_released() {
        let (mut t, mut w) = translator(false);
        run(&mut t, &mut w, &[btn(LEFT, true, (50, Y))]);
        let b = run(&mut t, &mut w, &[btn(LEFT, false, (50, 10))]);
        assert_eq!(b.payload, ptr(0, 50, 10));
        assert!(b.input);
        // And the button is up: motion afterwards carries no mask.
        assert_eq!(run(&mut t, &mut w, &[mv(60, Y)]).payload, ptr(0, 60, Y as u16));
    }

    #[test]
    fn a_remote_press_released_over_the_toolbar_does_not_click_it() {
        let (mut t, mut w) = translator(false);
        run(&mut t, &mut w, &[btn(LEFT, true, (50, Y))]);
        let b = run(&mut t, &mut w, &[btn(LEFT, false, FakeTarget::center(Action::Disconnect))]);
        assert!(!b.quit);
        assert!(w.acts.is_empty());
    }

    #[test]
    fn a_remote_press_released_over_the_letterbox_is_released_at_the_image_edge() {
        let (mut t, mut w) = translator(false);
        run(&mut t, &mut w, &[btn(RIGHT, true, (50, Y))]);
        let b = run(&mut t, &mut w, &[btn(RIGHT, false, (-20, Y))]);
        assert_eq!(b.payload, ptr(0, 0, Y as u16));
    }

    #[test]
    fn a_remote_press_released_outside_the_window_is_released_at_the_image_edge() {
        let (mut t, mut w) = translator(true);
        run(&mut t, &mut w, &[btn(LEFT, true, (50, Y))]);
        let b = run(&mut t, &mut w, &[btn(LEFT, false, (-5, -7))]);
        assert_eq!(b.payload, ptr(0, 0, 0));
    }

    #[test]
    fn only_the_released_button_is_cleared() {
        let (mut t, mut w) = translator(false);
        run(&mut t, &mut w, &[btn(LEFT, true, (50, Y)), btn(MIDDLE, true, (50, Y))]);
        let b = run(&mut t, &mut w, &[btn(LEFT, false, (-20, Y))]);
        assert_eq!(b.payload, ptr(2, 0, Y as u16));
    }

    #[test]
    fn losing_focus_over_the_letterbox_still_releases_held_buttons() {
        let (mut t, mut w) = translator(false);
        run(&mut t, &mut w, &[btn(LEFT, true, (50, Y)), mv(-20, Y)]);
        let b = run(&mut t, &mut w, &[InputEvent::FocusLost]);
        assert_eq!(b.payload, ptr(0, 0, Y as u16));
    }

    #[test]
    fn f11_is_forwarded_to_the_remote() {
        let (mut t, mut w) = translator(false);
        let b = run(&mut t, &mut w, &[kd(Keycode::F11, None)]);
        assert!(w.acts.is_empty());
        assert_eq!(b.payload, down_key(0xFFC8));
    }

    #[test]
    fn losing_focus_tells_the_window_as_well_as_releasing_keys() {
        let (mut t, mut w) = translator(false);
        run(&mut t, &mut w, &[kd(Keycode::LCTRL, None)]);
        let b = run(&mut t, &mut w, &[InputEvent::FocusLost]);
        assert_eq!(w.focus_changes, vec![false]);
        assert!(b.payload.windows(8).any(|c| c == &up_key(XK_CONTROL_L)[..]));
    }

    #[test]
    fn regaining_focus_tells_the_window() {
        let (mut t, mut w) = translator(false);
        run(&mut t, &mut w, &[InputEvent::FocusLost]);
        run(&mut t, &mut w, &[InputEvent::FocusGained]);
        assert_eq!(w.focus_changes, vec![false, true]);
    }

    #[test]
    fn alt_tab_is_forwarded_verbatim_when_it_reaches_us() {
        let (mut t, mut w) = translator(false);
        let tab = InputEvent::KeyDown { key: Keycode::TAB, ch: Some('\t'), ctrl: false, alt: true };
        let b = run(&mut t, &mut w, &[kd(Keycode::LALT, None), tab]);
        let mut expected = down_key(0xFFE9);
        expected.extend(down_key(0xFF09));
        assert_eq!(b.payload, expected);
    }

    #[test]
    fn a_forwarded_key_counts_as_input() {
        let (mut t, mut w) = translator(false);
        assert!(run(&mut t, &mut w, &[kd(Keycode::A, Some('a'))]).input);
    }

    #[test]
    fn a_click_on_the_remote_counts_as_input() {
        let (mut t, mut w) = translator(false);
        assert!(run(&mut t, &mut w, &[btn(LEFT, true, (400, Y))]).input);
    }

    #[test]
    fn pointer_motion_alone_is_not_input() {
        let (mut t, mut w) = translator(false);
        assert!(!run(&mut t, &mut w, &[mv(400, Y)]).input);
    }

    #[test]
    fn a_toolbar_click_is_not_input() {
        let (mut t, mut w) = translator(false);
        let b = run(&mut t, &mut w, &[btn(LEFT, true, FakeTarget::center(Action::Paste))]);
        assert!(!b.input);
    }

    // --- PendingText ---------------------------------------------------------

    #[test]
    fn queued_keysyms_come_back_in_order() {
        let mut q = PendingText::new();
        q.request(vec![1, 2, 3]);
        assert_eq!(q.take(2), vec![1, 2]);
        assert_eq!(q.take(2), vec![3]);
        assert!(q.take(2).is_empty());
    }

    #[test]
    fn an_empty_queue_is_empty() {
        let mut q = PendingText::new();
        assert!(q.is_empty());
        q.request(vec![1]);
        assert!(!q.is_empty());
    }

    #[test]
    fn requests_accumulate_rather_than_replacing() {
        let mut q = PendingText::new();
        q.request(vec![1]);
        q.request(vec![2]);
        assert_eq!(q.take(9), vec![1, 2]);
    }

    // --- AutoRefresh ---------------------------------------------------------

    fn secs(s: f64) -> Duration {
        Duration::from_secs_f64(s)
    }

    #[test]
    fn the_refresh_comes_once_input_has_settled() {
        let t0 = Instant::now();
        let mut auto = AutoRefresh::new(secs(0.5), None, t0);
        auto.note_input(t0);
        assert!(!auto.due(t0 + secs(0.4)));
        assert!(auto.due(t0 + secs(0.5)));
    }

    #[test]
    fn one_burst_of_input_earns_one_refresh() {
        let t0 = Instant::now();
        let mut auto = AutoRefresh::new(secs(0.5), None, t0);
        auto.note_input(t0);
        assert!(auto.due(t0 + secs(1.0)));
        assert!(!auto.due(t0 + secs(5.0)));
    }

    #[test]
    fn more_input_puts_the_refresh_off() {
        let t0 = Instant::now();
        let mut auto = AutoRefresh::new(secs(0.5), None, t0);
        auto.note_input(t0);
        auto.note_input(t0 + secs(0.4));
        assert!(!auto.due(t0 + secs(0.8)));
        assert!(auto.due(t0 + secs(0.9)));
    }

    #[test]
    fn no_input_means_no_refresh() {
        let t0 = Instant::now();
        let mut auto = AutoRefresh::new(secs(0.5), None, t0);
        assert!(!auto.due(t0 + secs(100.0)));
    }

    #[test]
    fn a_periodic_refresh_comes_with_no_input_at_all() {
        let t0 = Instant::now();
        let mut auto = AutoRefresh::new(secs(0.5), Some(secs(5.0)), t0);
        assert!(!auto.due(t0 + secs(4.9)));
        assert!(auto.due(t0 + secs(5.0)));
    }

    #[test]
    fn the_periodic_refresh_comes_once_per_interval() {
        let t0 = Instant::now();
        let mut auto = AutoRefresh::new(secs(0.5), Some(secs(5.0)), t0);
        assert!(auto.due(t0 + secs(5.0)));
        assert!(!auto.due(t0 + secs(9.9)));
        assert!(auto.due(t0 + secs(10.0)));
    }

    #[test]
    fn a_refresh_after_input_puts_the_periodic_one_off() {
        let t0 = Instant::now();
        let mut auto = AutoRefresh::new(secs(0.5), Some(secs(5.0)), t0);
        auto.note_input(t0 + secs(4.0));
        assert!(auto.due(t0 + secs(4.5)));
        assert!(!auto.due(t0 + secs(5.0)));
        assert!(auto.due(t0 + secs(9.5)));
    }

    #[test]
    fn the_session_refreshes_periodically_by_default() {
        let t0 = Instant::now();
        let mut auto = AutoRefresh::new(AUTO_REFRESH_DELAY, Some(PERIODIC_REFRESH), t0);
        assert!(auto.due(t0 + PERIODIC_REFRESH));
    }

    #[test]
    fn next_due_is_when_due_first_turns_true() {
        let t0 = Instant::now();
        let mut auto = AutoRefresh::new(secs(0.5), Some(secs(5.0)), t0);
        assert_eq!(auto.next_due(), Some(t0 + secs(5.0)));
        auto.note_input(t0 + secs(1.0));
        assert_eq!(auto.next_due(), Some(t0 + secs(1.5)));
        assert!(auto.due(t0 + secs(1.5)));
        assert_eq!(auto.next_due(), Some(t0 + secs(6.5)));

        let mut quiet = AutoRefresh::new(secs(0.5), None, t0);
        assert_eq!(quiet.next_due(), None);
        quiet.note_input(t0);
        assert_eq!(quiet.next_due(), Some(t0 + secs(0.5)));
    }
}
