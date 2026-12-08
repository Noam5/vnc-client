//! The connect and certificate-trust dialogs, ported from `dialogs.py`.
//!
//! Each dialog is a state machine that turns [`DialogEvent`]s into an
//! [`Outcome`], kept separate from its drawing so it can be tested without a
//! display. [`run`] opens a fixed-size window of its own, waits on events
//! (never spinning), redraws only after an event, and releases both its
//! `EventPump` and its window before it returns: SDL allows one `EventPump`
//! at a time and the session makes its own.


use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use sdl2::event::{Event, WindowEvent};
use sdl2::keyboard::{Keycode, Mod};
use sdl2::{Sdl, VideoSubsystem};

use crate::cli::DEFAULT_PORT;
use crate::clipboard::{LocalClipboard, SdlClipboard};
use crate::input::button_number;
use crate::protocol::pixel::{depth_label, DEPTHS};
use crate::security::tls::CertInfo;
use crate::store::Store;

use super::geometry::{parse_screen, RectI, SCREENS, SCREEN_LABELS, SINGLE};
use super::text::{Face, Font};
use super::widgets::{
    draw_button, Button, FieldEvent, Form, Painter, Rgb, TextField, BORDER, TEXT,
};
use super::window::PaintCanvas;

pub const BG: Rgb = (24, 26, 32);
pub const FIELD_BG: Rgb = (16, 18, 23);
pub const BORDER_FOCUS: Rgb = (96, 148, 220);
pub const MUTED: Rgb = (138, 146, 162);
pub const ERROR: Rgb = (232, 118, 118);

pub const PAD: i32 = 24;
pub const LABEL_W: i32 = 86;
pub const FIELD_H: i32 = 32;
pub const ROW_GAP: i32 = 10;
pub const BUTTON_W: i32 = 112;
pub const BUTTON_H: i32 = 34;
pub const SEGMENT_GAP: i32 = 6;

/// How a dialog ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Connect,
    Quit,
    Once,
    Always,
    Reject,
}

/// An input event as a dialog sees it, free of SDL's event types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogEvent {
    Text(String),
    KeyDown { key: Keycode, ctrl: bool, shift: bool, alt: bool },
    MouseDown { button: u8, x: i32, y: i32 },
    MouseUp { button: u8, x: i32, y: i32 },
    Motion { x: i32, y: i32 },
    /// The window needs repainting; changes nothing.
    Expose,
    /// The window was closed.
    Quit,
}

/// Convert SDL events; events a dialog does not know (such as the session's
/// user events) are dropped.
pub fn dialog_events_from_sdl(events: Vec<Event>) -> Vec<DialogEvent> {
    let ctrl_mods = Mod::LCTRLMOD | Mod::RCTRLMOD;
    let shift_mods = Mod::LSHIFTMOD | Mod::RSHIFTMOD;
    let alt_mods = Mod::LALTMOD | Mod::RALTMOD;
    let mut out = Vec::new();
    for event in events {
        match event {
            Event::Quit { .. } => out.push(DialogEvent::Quit),
            Event::TextInput { text, .. } => out.push(DialogEvent::Text(text)),
            Event::KeyDown { keycode: Some(key), keymod, .. } => out.push(DialogEvent::KeyDown {
                key,
                ctrl: keymod.intersects(ctrl_mods),
                shift: keymod.intersects(shift_mods),
                alt: keymod.intersects(alt_mods),
            }),
            Event::MouseButtonDown { mouse_btn, x, y, .. } => {
                if let Some(button) = button_number(mouse_btn) {
                    out.push(DialogEvent::MouseDown { button, x, y });
                }
            }
            Event::MouseButtonUp { mouse_btn, x, y, .. } => {
                if let Some(button) = button_number(mouse_btn) {
                    out.push(DialogEvent::MouseUp { button, x, y });
                }
            }
            Event::MouseMotion { x, y, .. } => out.push(DialogEvent::Motion { x, y }),
            Event::Window { win_event, .. } => {
                if matches!(
                    win_event,
                    WindowEvent::Exposed | WindowEvent::Shown | WindowEvent::Restored
                ) {
                    out.push(DialogEvent::Expose);
                }
            }
            _ => {}
        }
    }
    out
}

/// The fonts the dialogs draw with.
pub struct Fonts {
    pub body: Font,
    pub bold: Font,
    pub mono: Font,
    pub small: Font,
}

impl Fonts {
    pub fn new() -> Fonts {
        Fonts {
            body: Font::new(Face::Regular, 15.0),
            bold: Font::new(Face::Bold, 15.0),
            mono: Font::new(Face::Mono, 13.0),
            small: Font::new(Face::Regular, 13.0),
        }
    }
}

impl Default for Fonts {
    fn default() -> Self {
        Fonts::new()
    }
}

/// A dialog that [`run`] can show.
pub trait Dialog {
    const SIZE: (u32, u32);
    /// `clipboard` is read only when the event is a Ctrl-V.
    fn handle(
        &mut self,
        ev: &DialogEvent,
        clipboard: &mut dyn FnMut() -> Option<String>,
    ) -> Option<Outcome>;
    fn draw(&self, p: &mut dyn Painter, fonts: &Fonts);
}

fn contains(r: RectI, x: i32, y: i32) -> bool {
    x >= r.0 && x < r.0 + r.2 && y >= r.1 && y < r.1 + r.3
}

fn line_height(font: &Font) -> i32 {
    font.measure("").1 as i32
}

fn draw_field(p: &mut dyn Painter, font: &Font, field: &TextField, focused: bool) {
    p.fill_round_rect(field.rect, 4, FIELD_BG);
    p.outline_rect(field.rect, 4, 1, if focused { BORDER_FOCUS } else { BORDER });
    let text = field.display();
    let x = field.rect.0 + 9;
    let y = field.rect.1 + field.rect.3 / 2 - line_height(font) / 2;
    p.draw_text(font, &text, (x, y), TEXT);
    if focused {
        let before: String = text.chars().take(field.cursor).collect();
        let caret = x + font.measure(&before).0 as i32;
        p.line((caret, field.rect.1 + 7), (caret, field.rect.1 + field.rect.3 - 7), BORDER_FOCUS);
    }
}

/// Asks for a host, port and password, and reports why a connect failed.
pub struct ConnectDialog {
    store: Store,
    pub error: Option<String>,
    recent: Vec<(String, u16)>,
    recent_index: usize,
    pub colours: u8,
    pub screen: String,
    form: Form,
    segments: Vec<(u8, Button)>,
    screen_segments: Vec<(&'static str, Button)>,
    pub segment_top: i32,
    pub screen_top: i32,
    pub error_y: i32,
    pub quit_button: Button,
    pub connect_button: Button,
}

impl ConnectDialog {
    pub const SIZE: (u32, u32) = (480, 372);

    pub fn new(
        store: &Store,
        mut host: String,
        mut port: u16,
        password: String,
        screen: Option<String>,
    ) -> ConnectDialog {
        let store = Store::new(Some(store.root().to_path_buf()));
        let recent = store.recent();
        if host.is_empty() {
            if let Some((h, p)) = recent.first() {
                host = h.clone();
                port = *p;
            }
        }
        // A host we have seen before comes back at the depth it was last used
        // with, and on the screen it was last streamed from.
        let colours = store.depth_for(&host, port).unwrap_or(DEPTHS[0]);
        let screen = screen.unwrap_or_else(|| remembered_screen(&store, &host, port));

        let mut form = Form::new(vec![
            TextField::new("Host").with_value(&host),
            TextField::new("Port").with_value(&port.to_string()).numeric(true).with_max_length(5),
            TextField::new("Password").with_value(&password).masked(true),
        ]);
        // A remembered host only needs its password.
        form.set_focus(if host.is_empty() { 0 } else { 2 });

        let width = Self::SIZE.0 as i32;
        let field_w = width - 2 * PAD - LABEL_W;
        let top = 62;
        for (index, field) in form.fields.iter_mut().enumerate() {
            field.rect = (PAD + LABEL_W, top + index as i32 * (FIELD_H + ROW_GAP), field_w, FIELD_H);
        }
        let last = form.fields[form.fields.len() - 1].rect;
        let segment_top = last.1 + last.3 + ROW_GAP;
        let n = DEPTHS.len() as i32;
        let segment_w = (field_w - SEGMENT_GAP * (n - 1)) / n;
        let segments = DEPTHS
            .iter()
            .enumerate()
            .map(|(i, &bits)| {
                let x = PAD + LABEL_W + i as i32 * (segment_w + SEGMENT_GAP);
                (bits, Button::new(depth_label(bits), (x, segment_top, segment_w, FIELD_H), None))
            })
            .collect();
        let screen_top = segment_top + FIELD_H + ROW_GAP;
        let n = SCREENS.len() as i32;
        let screen_w = (field_w - SEGMENT_GAP * (n - 1)) / n;
        let screen_segments = SCREENS
            .iter()
            .zip(SCREEN_LABELS)
            .enumerate()
            .map(|(i, (&choice, label))| {
                let x = PAD + LABEL_W + i as i32 * (screen_w + SEGMENT_GAP);
                (choice, Button::new(label, (x, screen_top, screen_w, FIELD_H), None))
            })
            .collect();
        let error_y = screen_top + FIELD_H + 12;
        let button_y = Self::SIZE.1 as i32 - PAD - BUTTON_H;
        let quit_button = Button::new("Quit", (width - PAD - BUTTON_W, button_y, BUTTON_W, BUTTON_H), None);
        let connect_button = Button::new(
            "Connect",
            (width - PAD - 2 * BUTTON_W - 10, button_y, BUTTON_W, BUTTON_H),
            None,
        );
        ConnectDialog {
            store,
            error: None,
            recent,
            recent_index: 0,
            colours,
            screen,
            form,
            segments,
            screen_segments,
            segment_top,
            screen_top,
            error_y,
            quit_button,
            connect_button,
        }
    }

    // --- state

    pub fn host_field(&self) -> &TextField {
        &self.form.fields[0]
    }
    pub fn port_field(&self) -> &TextField {
        &self.form.fields[1]
    }
    pub fn password_field(&self) -> &TextField {
        &self.form.fields[2]
    }
    pub fn host_field_mut(&mut self) -> &mut TextField {
        &mut self.form.fields[0]
    }
    pub fn port_field_mut(&mut self) -> &mut TextField {
        &mut self.form.fields[1]
    }
    pub fn password_field_mut(&mut self) -> &mut TextField {
        &mut self.form.fields[2]
    }
    pub fn set_focus(&mut self, index: usize) {
        self.form.set_focus(index);
    }

    fn port(&self) -> Option<u16> {
        let text = self.port_field().value.trim();
        if text.is_empty() {
            return Some(DEFAULT_PORT);
        }
        text.parse::<u32>().ok().filter(|p| (1..=65535).contains(p)).map(|p| p as u16)
    }

    /// Host, port, and password; blank meaning no password at all.
    pub fn credentials(&self) -> (String, u16, Option<String>) {
        let password = &self.password_field().value;
        (
            self.host_field().value.trim().to_string(),
            self.port().unwrap_or(DEFAULT_PORT),
            if password.is_empty() { None } else { Some(password.clone()) },
        )
    }

    pub fn set_error(&mut self, msg: &str) {
        self.error = Some(msg.to_string());
    }

    /// The clickable segment for a colour depth.
    pub fn segment_for(&self, bits: u8) -> Option<&Button> {
        self.segments.iter().find(|(b, _)| *b == bits).map(|(_, s)| s)
    }

    /// The clickable segment for a screen choice.
    pub fn screen_segment_for(&self, choice: &str) -> Option<&Button> {
        self.screen_segments.iter().find(|(c, _)| *c == choice).map(|(_, s)| s)
    }

    fn submit(&mut self) -> Option<Outcome> {
        if self.host_field().value.trim().is_empty() {
            self.error = Some("Enter a host to connect to".into());
            return None;
        }
        if self.port().is_none() {
            self.error = Some("Port must be between 1 and 65535".into());
            return None;
        }
        self.error = None;
        Some(Outcome::Connect)
    }

    fn cycle_recent(&mut self, step: isize) {
        if self.recent.is_empty() {
            return;
        }
        let n = self.recent.len() as isize;
        self.recent_index = (self.recent_index as isize + step).rem_euclid(n) as usize;
        let (host, port) = self.recent[self.recent_index].clone();
        self.host_field_mut().clear();
        self.host_field_mut().insert(&host);
        self.port_field_mut().clear();
        self.port_field_mut().insert(&port.to_string());
        self.colours = self.store.depth_for(&host, port).unwrap_or(DEPTHS[0]);
        self.screen = remembered_screen(&self.store, &host, port);
    }

    pub fn handle(
        &mut self,
        ev: &DialogEvent,
        clipboard: &mut dyn FnMut() -> Option<String>,
    ) -> Option<Outcome> {
        match ev {
            DialogEvent::Quit => return Some(Outcome::Quit),
            DialogEvent::MouseDown { button: 1, x, y } => {
                let pos = (*x, *y);
                if self.connect_button.hit(pos) {
                    return self.submit();
                }
                if self.quit_button.hit(pos) {
                    return Some(Outcome::Quit);
                }
                if let Some((bits, _)) = self.segments.iter().find(|(_, s)| s.hit(pos)) {
                    self.colours = *bits;
                    return None;
                }
                if let Some((choice, _)) = self.screen_segments.iter().find(|(_, s)| s.hit(pos)) {
                    self.screen = (*choice).to_string();
                    return None;
                }
                if let Some(index) = self.form.fields.iter().position(|f| contains(f.rect, *x, *y)) {
                    self.form.set_focus(index);
                }
                return None;
            }
            DialogEvent::KeyDown { key, ctrl, shift, .. } => {
                match *key {
                    Keycode::Escape => return Some(Outcome::Quit),
                    Keycode::Return | Keycode::KpEnter => return self.submit(),
                    Keycode::Down | Keycode::Up if self.form.focus == 0 => {
                        self.cycle_recent(if *key == Keycode::Down { 1 } else { -1 });
                        return None;
                    }
                    _ => {}
                }
                let field_event = if *ctrl && *key == Keycode::V {
                    FieldEvent::Paste(clipboard().unwrap_or_default())
                } else {
                    FieldEvent::Key { key: *key, ctrl: *ctrl, shift: *shift }
                };
                if self.form.handle(&field_event) {
                    self.error = None;
                }
            }
            DialogEvent::Text(text) => {
                if self.form.handle(&FieldEvent::Text(text.clone())) {
                    self.error = None;
                }
            }
            _ => {}
        }
        None
    }

    pub fn draw(&self, p: &mut dyn Painter, fonts: &Fonts) {
        p.fill_rect((0, 0, Self::SIZE.0 as i32, Self::SIZE.1 as i32), BG);
        p.draw_text(&fonts.bold, "Connect to a VNC server", (PAD, PAD), TEXT);

        let body_h = line_height(&fonts.body);
        for (index, field) in self.form.fields.iter().enumerate() {
            let y = field.rect.1 + field.rect.3 / 2 - body_h / 2;
            p.draw_text(&fonts.body, &field.label, (PAD, y), MUTED);
            draw_field(p, &fonts.body, field, self.form.focus == index);
        }

        p.draw_text(&fonts.body, "Colour", (PAD, self.segment_top + (FIELD_H - body_h) / 2), MUTED);
        for (bits, segment) in &self.segments {
            draw_button(p, &fonts.small, segment, *bits == self.colours, false, TEXT);
        }
        p.draw_text(&fonts.body, "Screen", (PAD, self.screen_top + (FIELD_H - body_h) / 2), MUTED);
        for (choice, segment) in &self.screen_segments {
            draw_button(p, &fonts.small, segment, *choice == self.screen, false, TEXT);
        }

        if let Some(error) = &self.error {
            p.draw_text(&fonts.small, error, (PAD, self.error_y), ERROR);
        } else if !self.recent.is_empty() {
            let plural = if self.recent.len() > 1 { "s" } else { "" };
            let hint = format!("Up/Down cycles {} recent host{plural}", self.recent.len());
            p.draw_text(&fonts.small, &hint, (PAD, self.error_y), MUTED);
        }

        draw_button(p, &fonts.body, &self.connect_button, true, false, TEXT);
        draw_button(p, &fonts.body, &self.quit_button, false, false, TEXT);
    }
}

fn remembered_screen(store: &Store, host: &str, port: u16) -> String {
    let spec = store.layout_for(host, port).unwrap_or_else(|| SINGLE.to_string());
    parse_screen(&spec).unwrap_or_else(|_| SINGLE.to_string())
}

impl Dialog for ConnectDialog {
    const SIZE: (u32, u32) = ConnectDialog::SIZE;
    fn handle(
        &mut self,
        ev: &DialogEvent,
        clipboard: &mut dyn FnMut() -> Option<String>,
    ) -> Option<Outcome> {
        ConnectDialog::handle(self, ev, clipboard)
    }
    fn draw(&self, p: &mut dyn Painter, fonts: &Fonts) {
        ConnectDialog::draw(self, p, fonts)
    }
}

// --- dates

/// Proleptic Gregorian (year, month, day) of a day count since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// The UTC calendar date as `YYYY-MM-DD`.
pub fn format_date(t: SystemTime) -> String {
    let secs = match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64) - i64::from(e.duration().subsec_nanos() > 0),
    };
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

// --- trust dialog

/// Shows an unrecognised certificate and asks what to do about it.
pub struct TrustDialog {
    pub info: CertInfo,
    pub target: String,
    pub once_button: Button,
    pub always_button: Button,
    pub cancel_button: Button,
}

impl TrustDialog {
    pub const SIZE: (u32, u32) = (560, 300);

    pub fn new(info: CertInfo, target: String) -> TrustDialog {
        let (width, height) = (Self::SIZE.0 as i32, Self::SIZE.1 as i32);
        let y = height - PAD - BUTTON_H;
        TrustDialog {
            info,
            target,
            cancel_button: Button::new("Cancel", (width - PAD - BUTTON_W, y, BUTTON_W, BUTTON_H), None),
            always_button: Button::new(
                "Trust always",
                (width - PAD - 2 * BUTTON_W - 10, y, BUTTON_W, BUTTON_H),
                None,
            ),
            once_button: Button::new(
                "Trust once",
                (width - PAD - 3 * BUTTON_W - 20, y, BUTTON_W, BUTTON_H),
                None,
            ),
        }
    }

    /// (label, value) pairs; an empty label means a full-width line. Pairs
    /// rather than padded strings so the values can be drawn in a real column.
    pub fn rows(&self) -> Vec<(String, String)> {
        let info = &self.info;
        let grouped = info.grouped_fingerprint();
        let first: String = grouped.chars().take(47).collect();
        let second: String = grouped.chars().skip(48).collect();
        let row = |l: &str, v: String| (l.to_string(), v);
        vec![
            row("", format!("{} presented a certificate this client", self.target)),
            row("", "has not seen before.".into()),
            row("", String::new()),
            row("Subject", info.subject.clone()),
            row(
                "Issuer",
                format!("{}{}", info.issuer, if info.self_signed { "   (self-signed)" } else { "" }),
            ),
            row(
                "Valid",
                format!(
                    "{} to {}{}",
                    format_date(info.not_before),
                    format_date(info.not_after),
                    if info.expired() { "   EXPIRED" } else { "" }
                ),
            ),
            row("", String::new()),
            row("", "SHA-256 fingerprint".into()),
            row("", first),
            row("", second),
        ]
    }

    /// The same content as flat text.
    pub fn lines(&self) -> Vec<String> {
        self.rows()
            .into_iter()
            .map(|(label, value)| {
                if label.is_empty() {
                    value
                } else {
                    format!("{label}   {value}").trim().to_string()
                }
            })
            .collect()
    }

    pub fn handle(&mut self, ev: &DialogEvent) -> Option<Outcome> {
        match ev {
            DialogEvent::Quit => Some(Outcome::Reject),
            DialogEvent::MouseDown { button: 1, x, y } => {
                let pos = (*x, *y);
                if self.once_button.hit(pos) {
                    Some(Outcome::Once)
                } else if self.always_button.hit(pos) {
                    Some(Outcome::Always)
                } else if self.cancel_button.hit(pos) {
                    Some(Outcome::Reject)
                } else {
                    None
                }
            }
            DialogEvent::KeyDown { key: Keycode::Escape, .. } => Some(Outcome::Reject),
            // Enter deliberately trusts only for this session: persisting a
            // certificate should take a real decision, not a reflex.
            DialogEvent::KeyDown { key: Keycode::Return | Keycode::KpEnter, .. } => Some(Outcome::Once),
            _ => None,
        }
    }

    pub fn draw(&self, p: &mut dyn Painter, fonts: &Fonts) {
        p.fill_rect((0, 0, Self::SIZE.0 as i32, Self::SIZE.1 as i32), BG);
        p.draw_text(&fonts.bold, "Unrecognised certificate", (PAD, PAD), TEXT);
        let mut y = PAD + 34;
        let value_x = PAD + 76;
        for (label, value) in self.rows() {
            if label.is_empty() && value.is_empty() {
                y += 8;
                continue;
            }
            let fingerprint_line = value.matches(':').count() > 4;
            let font = if fingerprint_line { &fonts.mono } else { &fonts.small };
            if !label.is_empty() {
                p.draw_text(&fonts.small, &label, (PAD, y), MUTED);
            }
            let colour = if fingerprint_line { TEXT } else { MUTED };
            p.draw_text(font, &value, (if label.is_empty() { PAD } else { value_x }, y), colour);
            y += line_height(font) + 3;
        }
        draw_button(p, &fonts.body, &self.once_button, true, false, TEXT);
        draw_button(p, &fonts.body, &self.always_button, false, false, TEXT);
        draw_button(p, &fonts.body, &self.cancel_button, false, false, TEXT);
    }
}

impl Dialog for TrustDialog {
    const SIZE: (u32, u32) = TrustDialog::SIZE;
    fn handle(
        &mut self,
        ev: &DialogEvent,
        _clipboard: &mut dyn FnMut() -> Option<String>,
    ) -> Option<Outcome> {
        TrustDialog::handle(self, ev)
    }
    fn draw(&self, p: &mut dyn Painter, fonts: &Fonts) {
        TrustDialog::draw(self, p, fonts)
    }
}

// --- the window loop

/// How long to wait for an event before looking again.
const WAIT_MS: u32 = 100;

/// Show a dialog in a window of its own and block until it produces an
/// outcome. Closing the window gives whatever the dialog answers to
/// [`DialogEvent::Quit`] (`Quit` for the connect dialog, `Reject` for the
/// trust prompt); if no window can be opened, the same answer. The window and
/// the `EventPump` are gone when this returns.
pub fn run<D: Dialog>(sdl: &Sdl, video: &VideoSubsystem, dialog: &mut D, title: &str) -> Outcome {
    let mut no_clipboard = || None;
    match show(sdl, video, dialog, title) {
        Ok(outcome) => outcome,
        Err(message) => {
            eprintln!("cannot show dialog: {message}");
            dialog.handle(&DialogEvent::Quit, &mut no_clipboard).unwrap_or(Outcome::Quit)
        }
    }
}

fn show<D: Dialog>(
    sdl: &Sdl,
    video: &VideoSubsystem,
    dialog: &mut D,
    title: &str,
) -> Result<Outcome, String> {
    let (w, h) = D::SIZE;
    let window = video.window(title, w, h).position_centered().build().map_err(|e| e.to_string())?;
    let mut canvas = PaintCanvas::new(window, false)?;
    let mut pump = sdl.event_pump()?;
    let fonts = Fonts::new();
    let mut clipboard = SdlClipboard::new(video.clipboard());
    let mut read = || clipboard.read();
    // Text input is one switch for the whole process: leave it as found, so
    // a session that had it on (for shifted characters) still has it.
    let text_input = video.text_input();
    let was_active = text_input.is_active();
    text_input.start();

    let redraw = |canvas: &mut PaintCanvas, dialog: &D| {
        canvas.clear(BG);
        dialog.draw(&mut canvas.painter(), &fonts);
        canvas.present();
    };
    redraw(&mut canvas, dialog);
    let outcome = 'outer: loop {
        let Some(first) = pump.wait_event_timeout(WAIT_MS) else { continue };
        let events: Vec<Event> = std::iter::once(first).chain(pump.poll_iter()).collect();
        for ev in dialog_events_from_sdl(events) {
            if let Some(outcome) = dialog.handle(&ev, &mut read) {
                break 'outer outcome;
            }
        }
        redraw(&mut canvas, dialog);
    };
    if !was_active {
        text_input.stop();
    }
    // `pump` and `canvas` (with its window) drop here, before the caller can
    // make another pump.
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::tls::CertInfo;
    use crate::store::Store;
    use crate::ui::geometry::{LEFT, RIGHT, SCREENS, SINGLE};
    use crate::protocol::pixel::DEPTHS;
    use sdl2::keyboard::Keycode;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Dir {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let p = std::env::temp_dir().join(format!("vnc-dialog-test-{}-{}", std::process::id(), n));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Dir(p)
        }
        fn store(&self) -> Store {
            Store::new(Some(self.0.clone()))
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn pressed(key: Keycode) -> DialogEvent {
        DialogEvent::KeyDown { key, ctrl: false, shift: false, alt: false }
    }
    fn typed(t: &str) -> DialogEvent {
        DialogEvent::Text(t.to_string())
    }
    fn clicked(pos: (i32, i32)) -> DialogEvent {
        DialogEvent::MouseDown { button: 1, x: pos.0, y: pos.1 }
    }
    fn centre(r: (i32, i32, i32, i32)) -> (i32, i32) {
        (r.0 + r.2 / 2, r.1 + r.3 / 2)
    }
    fn no_clip() -> Option<String> {
        None
    }
    fn send(d: &mut ConnectDialog, ev: DialogEvent) -> Option<Outcome> {
        d.handle(&ev, &mut no_clip)
    }
    fn dialog(dir: &Dir, host: &str, port: u16, password: &str, screen: Option<&str>) -> ConnectDialog {
        ConnectDialog::new(&dir.store(), host.into(), port, password.into(), screen.map(String::from))
    }
    fn plain(dir: &Dir) -> ConnectDialog {
        dialog(dir, "", 5900, "", None)
    }
    fn contains(bounds: (i32, i32, i32, i32), r: (i32, i32, i32, i32)) -> bool {
        r.0 >= bounds.0 && r.1 >= bounds.1 && r.0 + r.2 <= bounds.0 + bounds.2 && r.1 + r.3 <= bounds.1 + bounds.3
    }
    fn bounds() -> (i32, i32, i32, i32) {
        (0, 0, ConnectDialog::SIZE.0 as i32, ConnectDialog::SIZE.1 as i32)
    }

    // --- submitting and cancelling

    #[test]
    fn enter_submits() {
        let dir = Dir::new();
        let mut d = dialog(&dir, "10.0.0.5", 5900, "pw", None);
        assert_eq!(send(&mut d, pressed(Keycode::Return)), Some(Outcome::Connect));
    }

    #[test]
    fn escape_quits() {
        let dir = Dir::new();
        assert_eq!(send(&mut plain(&dir), pressed(Keycode::Escape)), Some(Outcome::Quit));
    }

    #[test]
    fn closing_the_window_quits() {
        let dir = Dir::new();
        assert_eq!(send(&mut plain(&dir), DialogEvent::Quit), Some(Outcome::Quit));
    }

    #[test]
    fn clicking_connect_submits() {
        let dir = Dir::new();
        let mut d = dialog(&dir, "10.0.0.5", 5900, "", None);
        let at = centre(d.connect_button.rect);
        assert_eq!(send(&mut d, clicked(at)), Some(Outcome::Connect));
    }

    #[test]
    fn clicking_quit_quits() {
        let dir = Dir::new();
        let mut d = plain(&dir);
        let at = centre(d.quit_button.rect);
        assert_eq!(send(&mut d, clicked(at)), Some(Outcome::Quit));
    }

    #[test]
    fn typing_does_not_submit() {
        let dir = Dir::new();
        assert_eq!(send(&mut plain(&dir), typed("1")), None);
    }

    // --- gathering what was entered

    #[test]
    fn credentials_come_back_from_the_fields() {
        let dir = Dir::new();
        let mut d = dialog(&dir, "10.0.0.5", 5901, "hunter2", None);
        send(&mut d, pressed(Keycode::Return));
        assert_eq!(d.credentials(), ("10.0.0.5".to_string(), 5901, Some("hunter2".to_string())));
    }

    #[test]
    fn typing_into_the_focused_field_changes_it() {
        let dir = Dir::new();
        let mut d = plain(&dir);
        send(&mut d, typed("10.0.0.5"));
        assert_eq!(d.credentials().0, "10.0.0.5");
    }

    #[test]
    fn password_is_masked_on_screen() {
        let dir = Dir::new();
        let d = dialog(&dir, "", 5900, "secret", None);
        assert!(d.password_field().display().chars().all(|c| c == '•'));
        assert!(!d.password_field().display().is_empty());
    }

    #[test]
    fn a_blank_password_means_none_not_empty() {
        let dir = Dir::new();
        let mut d = dialog(&dir, "10.0.0.5", 5900, "", None);
        send(&mut d, pressed(Keycode::Return));
        assert_eq!(d.credentials().2, None);
    }

    #[test]
    fn an_emptied_port_falls_back_to_the_default() {
        let dir = Dir::new();
        let mut d = dialog(&dir, "10.0.0.5", 5901, "", None);
        d.port_field_mut().clear();
        send(&mut d, pressed(Keycode::Return));
        assert_eq!(d.credentials().1, 5900);
    }

    // --- validation

    #[test]
    fn a_blank_host_does_not_submit_and_explains_why() {
        let dir = Dir::new();
        let mut d = plain(&dir);
        assert_eq!(send(&mut d, pressed(Keycode::Return)), None);
        assert!(d.error.as_deref().unwrap().to_lowercase().contains("host"));
    }

    #[test]
    fn an_out_of_range_port_does_not_submit() {
        let dir = Dir::new();
        let mut d = dialog(&dir, "10.0.0.5", 5900, "", None);
        d.port_field_mut().clear();
        d.port_field_mut().insert("99999");
        assert_eq!(send(&mut d, pressed(Keycode::Return)), None);
        assert!(d.error.as_deref().unwrap().to_lowercase().contains("port"));
    }

    #[test]
    fn typing_clears_a_previous_error() {
        let dir = Dir::new();
        let mut d = plain(&dir);
        send(&mut d, pressed(Keycode::Return));
        assert!(d.error.is_some());
        send(&mut d, typed("1"));
        assert_eq!(d.error, None);
    }

    #[test]
    fn a_connection_failure_can_be_shown_and_keeps_the_host() {
        let dir = Dir::new();
        let mut d = dialog(&dir, "10.0.0.5", 5900, "wrong", None);
        d.set_error("Authentication rejected");
        assert_eq!(d.error.as_deref(), Some("Authentication rejected"));
        assert_eq!(d.credentials().0, "10.0.0.5");
    }

    // --- focus and clicking

    #[test]
    fn clicking_a_field_focuses_it() {
        let dir = Dir::new();
        let mut d = plain(&dir);
        let at = centre(d.password_field().rect);
        send(&mut d, clicked(at));
        send(&mut d, typed("x"));
        assert_eq!(d.password_field().value, "x");
    }

    #[test]
    fn the_host_field_is_focused_initially() {
        let dir = Dir::new();
        let mut d = plain(&dir);
        send(&mut d, typed("h"));
        assert_eq!(d.host_field().value, "h");
    }

    #[test]
    fn the_password_is_focused_when_the_host_is_already_known() {
        let dir = Dir::new();
        let mut d = dialog(&dir, "10.0.0.5", 5900, "", None);
        send(&mut d, typed("p"));
        assert_eq!(d.password_field().value, "p");
        assert_eq!(d.host_field().value, "10.0.0.5");
    }

    // --- recent hosts

    #[test]
    fn the_most_recent_host_prefills_the_field() {
        let dir = Dir::new();
        dir.store().remember("10.0.0.9", 5902, None);
        let d = plain(&dir);
        assert_eq!(d.credentials().0, "10.0.0.9");
        assert_eq!(d.credentials().1, 5902);
    }

    #[test]
    fn an_explicit_host_beats_the_remembered_one() {
        let dir = Dir::new();
        dir.store().remember("10.0.0.9", 5902, None);
        let d = dialog(&dir, "10.0.0.5", 5900, "", None);
        assert_eq!(d.credentials().0, "10.0.0.5");
    }

    #[test]
    fn down_and_up_cycle_through_remembered_hosts() {
        let dir = Dir::new();
        dir.store().remember("first", 5900, None);
        dir.store().remember("second", 5901, None);
        let mut d = plain(&dir);
        d.set_focus(0);
        send(&mut d, pressed(Keycode::Down));
        assert_eq!(d.credentials().0, "first");
        assert_eq!(d.credentials().1, 5900);
        send(&mut d, pressed(Keycode::Up));
        assert_eq!(d.credentials().0, "second");
        assert_eq!(d.credentials().1, 5901);
    }

    #[test]
    fn cycling_with_nothing_remembered_is_harmless() {
        let dir = Dir::new();
        let mut d = plain(&dir);
        d.set_focus(0);
        send(&mut d, pressed(Keycode::Down));
        assert_eq!(d.credentials().0, "");
    }

    // --- trust dialog

    fn info() -> CertInfo {
        let now = SystemTime::now();
        CertInfo {
            fingerprint: "ab".repeat(32),
            subject: "CN=some-host".into(),
            issuer: "CN=some-host".into(),
            self_signed: true,
            not_before: now - Duration::from_secs(86400),
            not_after: now + Duration::from_secs(365 * 86400),
        }
    }
    fn trust() -> TrustDialog {
        TrustDialog::new(info(), "10.0.0.5".into())
    }

    #[test]
    fn trust_once_is_reported() {
        let mut d = trust();
        let at = centre(d.once_button.rect);
        assert_eq!(d.handle(&clicked(at)), Some(Outcome::Once));
    }

    #[test]
    fn trust_always_is_reported() {
        let mut d = trust();
        let at = centre(d.always_button.rect);
        assert_eq!(d.handle(&clicked(at)), Some(Outcome::Always));
    }

    #[test]
    fn cancelling_is_reported() {
        let mut d = trust();
        let at = centre(d.cancel_button.rect);
        assert_eq!(d.handle(&clicked(at)), Some(Outcome::Reject));
    }

    #[test]
    fn escape_cancels_the_trust_prompt() {
        assert_eq!(trust().handle(&pressed(Keycode::Escape)), Some(Outcome::Reject));
    }

    #[test]
    fn closing_the_trust_window_cancels() {
        assert_eq!(trust().handle(&DialogEvent::Quit), Some(Outcome::Reject));
    }

    #[test]
    fn enter_trusts_only_for_this_session() {
        assert_eq!(trust().handle(&pressed(Keycode::Return)), Some(Outcome::Once));
    }

    #[test]
    fn the_fingerprint_is_shown_grouped_for_reading() {
        assert!(trust().lines().iter().any(|l| l.contains(':') && l.contains("ab:ab")));
    }

    #[test]
    fn a_self_signed_certificate_says_so() {
        assert!(trust().lines().iter().any(|l| l.to_lowercase().contains("self-signed")));
    }

    // --- colour depth

    #[test]
    fn full_colour_is_selected_by_default() {
        let dir = Dir::new();
        assert_eq!(plain(&dir).colours, 32);
    }

    #[test]
    fn clicking_a_segment_selects_that_depth() {
        let dir = Dir::new();
        let mut d = plain(&dir);
        for bits in [16, 8, 32] {
            let at = centre(d.segment_for(bits).unwrap().rect);
            send(&mut d, clicked(at));
            assert_eq!(d.colours, bits);
        }
    }

    #[test]
    fn every_offered_depth_has_a_segment() {
        let dir = Dir::new();
        let d = plain(&dir);
        for bits in DEPTHS {
            assert!(d.segment_for(bits).is_some());
        }
    }

    #[test]
    fn the_segments_sit_inside_the_dialog() {
        let dir = Dir::new();
        let d = plain(&dir);
        for bits in DEPTHS {
            assert!(contains(bounds(), d.segment_for(bits).unwrap().rect));
        }
    }

    #[test]
    fn the_segments_do_not_overlap() {
        let dir = Dir::new();
        let d = plain(&dir);
        let mut rects: Vec<_> = DEPTHS.iter().map(|b| d.segment_for(*b).unwrap().rect).collect();
        rects.sort_by_key(|r| r.0);
        for pair in rects.windows(2) {
            assert!(pair[0].0 + pair[0].2 <= pair[1].0);
        }
    }

    #[test]
    fn selecting_a_depth_is_not_a_submit() {
        let dir = Dir::new();
        let mut d = dialog(&dir, "10.0.0.5", 5900, "", None);
        let at = centre(d.segment_for(8).unwrap().rect);
        assert_eq!(send(&mut d, clicked(at)), None);
    }

    #[test]
    fn the_depth_last_used_with_a_host_is_preselected() {
        let dir = Dir::new();
        dir.store().remember("10.0.0.9", 5902, Some(8));
        assert_eq!(plain(&dir).colours, 8);
    }

    #[test]
    fn a_host_with_no_remembered_depth_gets_full_colour() {
        let dir = Dir::new();
        dir.store().remember("10.0.0.9", 5902, None);
        assert_eq!(plain(&dir).colours, 32);
    }

    #[test]
    fn a_hand_edited_depth_the_client_cannot_use_gets_full_colour() {
        let dir = Dir::new();
        std::fs::write(dir.0.join("recent"), "10.0.0.9:5902 24\n").unwrap();
        assert_eq!(plain(&dir).colours, 32);
    }

    #[test]
    fn cycling_recent_hosts_brings_each_ones_depth() {
        let dir = Dir::new();
        dir.store().remember("slow", 5900, Some(8));
        dir.store().remember("fast", 5901, Some(32));
        let mut d = plain(&dir);
        assert_eq!(d.colours, 32);
        d.set_focus(0);
        send(&mut d, pressed(Keycode::Down));
        assert_eq!(d.credentials().0, "slow");
        assert_eq!(d.colours, 8);
    }

    // --- which remote screen is streamed

    #[test]
    fn a_single_screen_is_selected_by_default() {
        let dir = Dir::new();
        assert_eq!(dialog(&dir, "10.0.0.5", 5900, "", None).screen, SINGLE);
    }

    #[test]
    fn clicking_a_screen_segment_selects_it() {
        let dir = Dir::new();
        let mut d = dialog(&dir, "10.0.0.5", 5900, "", None);
        let at = centre(d.screen_segment_for(LEFT).unwrap().rect);
        assert_eq!(send(&mut d, clicked(at)), None);
        assert_eq!(d.screen, LEFT);
    }

    #[test]
    fn the_screen_remembered_for_a_host_is_preselected() {
        let dir = Dir::new();
        dir.store().remember("10.0.0.9", 5902, None);
        dir.store().remember_layout("10.0.0.9", 5902, Some(RIGHT));
        assert_eq!(plain(&dir).screen, RIGHT);
    }

    #[test]
    fn an_explicit_screen_beats_the_remembered_one() {
        let dir = Dir::new();
        dir.store().remember_layout("10.0.0.5", 5900, Some(LEFT));
        assert_eq!(dialog(&dir, "10.0.0.5", 5900, "", Some(RIGHT)).screen, RIGHT);
    }

    #[test]
    fn a_corrupt_remembered_screen_falls_back_to_single() {
        let dir = Dir::new();
        dir.store().remember_layout("10.0.0.5", 5900, Some("garbage"));
        assert_eq!(dialog(&dir, "10.0.0.5", 5900, "", None).screen, SINGLE);
    }

    #[test]
    fn a_remembered_geometry_is_kept_as_it_is() {
        let dir = Dir::new();
        dir.store().remember_layout("10.0.0.5", 5900, Some("4480x1440+0+0"));
        assert_eq!(dialog(&dir, "10.0.0.5", 5900, "", None).screen, "4480x1440+0+0");
    }

    #[test]
    fn cycling_recent_hosts_brings_each_ones_screen() {
        let dir = Dir::new();
        dir.store().remember("dual", 5900, None);
        dir.store().remember_layout("dual", 5900, Some(LEFT));
        dir.store().remember("single", 5901, None);
        let mut d = plain(&dir);
        assert_eq!(d.screen, SINGLE);
        d.set_focus(0);
        send(&mut d, pressed(Keycode::Down));
        assert_eq!(d.screen, LEFT);
        send(&mut d, pressed(Keycode::Up));
        assert_eq!(d.screen, SINGLE);
    }

    #[test]
    fn the_screen_row_sits_below_the_colour_row_inside_the_dialog() {
        let dir = Dir::new();
        let d = plain(&dir);
        let colour_bottom = {
            let r = d.segment_for(32).unwrap().rect;
            r.1 + r.3
        };
        let rects: Vec<_> = SCREENS.iter().map(|c| d.screen_segment_for(c).unwrap().rect).collect();
        for r in &rects {
            assert!(contains(bounds(), *r));
            assert!(r.1 > colour_bottom);
            assert!(r.1 + r.3 < d.error_y);
            assert!(d.error_y < d.connect_button.rect.1);
        }
        for pair in rects.windows(2) {
            assert!(pair[0].0 + pair[0].2 <= pair[1].0);
        }
    }

    // --- additions beyond the Python suite

    #[test]
    fn ctrl_v_pastes_the_clipboard_into_the_focused_field() {
        let dir = Dir::new();
        let mut d = plain(&dir);
        let ev = DialogEvent::KeyDown { key: Keycode::V, ctrl: true, shift: false, alt: false };
        let mut clip = || Some("  10.1.2.3 \n".to_string());
        assert_eq!(d.handle(&ev, &mut clip), None);
        assert_eq!(d.host_field().value, "10.1.2.3");
    }

    #[test]
    fn ctrl_v_with_an_empty_clipboard_changes_nothing() {
        let dir = Dir::new();
        let mut d = dialog(&dir, "h", 5900, "", None);
        d.set_focus(0);
        let ev = DialogEvent::KeyDown { key: Keycode::V, ctrl: true, shift: false, alt: false };
        send(&mut d, ev);
        assert_eq!(d.host_field().value, "h");
    }

    #[test]
    fn an_expired_certificate_says_so() {
        let mut i = info();
        i.not_after = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let d = TrustDialog::new(i, "h".into());
        assert!(d.lines().iter().any(|l| l.contains("EXPIRED") && l.contains("2001-09-09")));
    }

    #[test]
    fn dates_are_formatted_as_utc_calendar_days() {
        let at = |s: u64| format_date(UNIX_EPOCH + Duration::from_secs(s));
        assert_eq!(at(0), "1970-01-01");
        assert_eq!(at(86399), "1970-01-01");
        assert_eq!(at(951_782_400), "2000-02-29");
        assert_eq!(at(1_000_000_000), "2001-09-09");
        assert_eq!(at(1_700_000_000), "2023-11-14");
        assert_eq!(at(4_102_444_800), "2100-01-01");
        assert_eq!(format_date(UNIX_EPOCH - Duration::from_secs(1)), "1969-12-31");
        assert_eq!(format_date(UNIX_EPOCH - Duration::from_secs(86400 * 365)), "1969-01-01");
    }

    #[test]
    fn sdl_events_convert_to_dialog_events() {
        use sdl2::event::Event;
        use sdl2::keyboard::{Mod, Scancode};
        use sdl2::mouse::MouseButton;
        let events = vec![
            Event::TextInput { timestamp: 0, window_id: 1, text: "a".into() },
            Event::KeyDown {
                timestamp: 0,
                window_id: 1,
                keycode: Some(Keycode::V),
                scancode: Some(Scancode::V),
                keymod: Mod::LCTRLMOD,
                repeat: false,
            },
            Event::MouseButtonDown {
                timestamp: 0,
                window_id: 1,
                which: 0,
                mouse_btn: MouseButton::Left,
                clicks: 1,
                x: 3,
                y: 4,
            },
            Event::Quit { timestamp: 0 },
        ];
        assert_eq!(
            dialog_events_from_sdl(events),
            vec![
                DialogEvent::Text("a".into()),
                DialogEvent::KeyDown { key: Keycode::V, ctrl: true, shift: false, alt: false },
                DialogEvent::MouseDown { button: 1, x: 3, y: 4 },
                DialogEvent::Quit,
            ]
        );
    }
}
