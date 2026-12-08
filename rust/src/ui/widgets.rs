//! Minimal input widgets and the drawing helpers shared by the dialogs and the
//! toolbar. Ported from `widgets.py`.
//!
//! Editing state is free of SDL and of drawing so it can be tested without a
//! display. Drawing goes through the [`Painter`] trait, which Task 17
//! implements over an SDL canvas; tests use a recording painter.
//!
//! Clipboard: Python's `TextField` takes a clipboard callable. Here the field
//! never reads the clipboard itself. The caller sees Ctrl-V (a
//! `FieldEvent::Key { key: V, ctrl: true }`, which `handle` leaves unconsumed
//! and returns `false` for), reads the clipboard, and feeds the field a
//! `FieldEvent::Paste(text)` (an empty string when the clipboard is empty).
//! The field trims the pasted text, as Python does.

use sdl2::keyboard::Keycode;

use super::geometry::RectI;
use super::icons::Icon;
use super::text::Font;

pub type Rgb = (u8, u8, u8);

pub const MASK_CHAR: char = '•';

// Shared palette for anything drawn with these widgets.
pub const TEXT: Rgb = (222, 226, 234);
pub const BORDER: Rgb = (58, 63, 76);
pub const BUTTON: Rgb = (44, 48, 58);
pub const HOVER: Rgb = (58, 63, 76);
pub const PRIMARY: Rgb = (52, 104, 184);

/// Drawing primitives in window pixels.
pub trait Painter {
    fn fill_rect(&mut self, r: RectI, rgb: Rgb);
    fn fill_round_rect(&mut self, r: RectI, radius: i32, rgb: Rgb);
    fn outline_rect(&mut self, r: RectI, radius: i32, width: i32, rgb: Rgb);
    fn line(&mut self, from: (i32, i32), to: (i32, i32), rgb: Rgb);
    /// `at` is the top-left of the text box.
    fn draw_text(&mut self, font: &Font, text: &str, at: (i32, i32), rgb: Rgb);
    fn draw_icon(&mut self, icon: &Icon, r: RectI, rgb: Rgb);
}

/// An input event as a field sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldEvent {
    /// Text from a `TextInput` event.
    Text(String),
    Key { key: Keycode, ctrl: bool, shift: bool },
    /// Clipboard contents, supplied by the caller after a Ctrl-V.
    Paste(String),
}

/// A single-line editable string with a cursor (counted in characters).
/// `Debug` shows a masked field's length, never its value.
#[derive(Clone)]
pub struct TextField {
    pub label: String,
    pub value: String,
    pub masked: bool,
    pub numeric: bool,
    pub max_length: usize,
    pub rect: RectI,
    pub cursor: usize,
}

impl std::fmt::Debug for TextField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let value = if self.masked { format!("<{} chars>", self.len()) } else { format!("{:?}", self.value) };
        f.debug_struct("TextField")
            .field("label", &self.label)
            .field("value", &format_args!("{value}"))
            .field("masked", &self.masked)
            .field("numeric", &self.numeric)
            .field("max_length", &self.max_length)
            .field("rect", &self.rect)
            .field("cursor", &self.cursor)
            .finish()
    }
}

impl TextField {
    pub fn new(label: &str) -> TextField {
        TextField {
            label: label.to_string(),
            value: String::new(),
            masked: false,
            numeric: false,
            max_length: 255,
            rect: (0, 0, 0, 0),
            cursor: 0,
        }
    }

    pub fn with_value(mut self, value: &str) -> TextField {
        self.insert(value);
        self
    }

    pub fn masked(mut self, masked: bool) -> TextField {
        self.masked = masked;
        self
    }

    pub fn numeric(mut self, numeric: bool) -> TextField {
        self.numeric = numeric;
        self
    }

    pub fn with_max_length(mut self, max_length: usize) -> TextField {
        self.max_length = max_length;
        self
    }

    pub fn with_rect(mut self, rect: RectI) -> TextField {
        self.rect = rect;
        self
    }

    /// What to draw: the value, or bullets if this field is masked.
    pub fn display(&self) -> String {
        if self.masked {
            MASK_CHAR.to_string().repeat(self.len())
        } else {
            self.value.clone()
        }
    }

    fn len(&self) -> usize {
        self.value.chars().count()
    }

    fn byte_at(&self, chars: usize) -> usize {
        self.value.char_indices().nth(chars).map_or(self.value.len(), |(i, _)| i)
    }

    pub fn insert(&mut self, text: &str) {
        let mut text: String = text.chars().filter(|c| !c.is_control()).collect();
        if self.numeric {
            text.retain(|c| c.is_ascii_digit());
        }
        let room = self.max_length.saturating_sub(self.len());
        let text: String = text.chars().take(room).collect();
        if text.is_empty() {
            return;
        }
        let at = self.byte_at(self.cursor);
        self.value.insert_str(at, &text);
        self.cursor += text.chars().count();
    }

    pub fn clear(&mut self) {
        self.value.clear();
        self.cursor = 0;
    }

    /// Apply an event; true if this field consumed it.
    pub fn handle(&mut self, ev: &FieldEvent) -> bool {
        match ev {
            FieldEvent::Text(t) => {
                self.insert(t);
                true
            }
            FieldEvent::Paste(t) => {
                self.insert(t.trim());
                true
            }
            FieldEvent::Key { key, ctrl, .. } => match *key {
                Keycode::U if *ctrl => {
                    self.clear();
                    true
                }
                // Left to the caller, who supplies the clipboard as Paste.
                Keycode::V if *ctrl => false,
                Keycode::Backspace => {
                    if self.cursor > 0 {
                        let at = self.byte_at(self.cursor - 1);
                        self.value.remove(at);
                        self.cursor -= 1;
                    }
                    true
                }
                Keycode::Delete => {
                    if self.cursor < self.len() {
                        let at = self.byte_at(self.cursor);
                        self.value.remove(at);
                    }
                    true
                }
                Keycode::Left => {
                    self.cursor = self.cursor.saturating_sub(1);
                    true
                }
                Keycode::Right => {
                    self.cursor = (self.cursor + 1).min(self.len());
                    true
                }
                Keycode::Home => {
                    self.cursor = 0;
                    true
                }
                Keycode::End => {
                    self.cursor = self.len();
                    true
                }
                _ => false,
            },
        }
    }
}

/// An ordered set of fields with one of them focused.
#[derive(Debug, Clone)]
pub struct Form {
    pub fields: Vec<TextField>,
    pub focus: usize,
}

impl Form {
    pub fn new(fields: Vec<TextField>) -> Form {
        Form { fields, focus: 0 }
    }

    pub fn focused(&self) -> &TextField {
        &self.fields[self.focus]
    }

    pub fn set_focus(&mut self, index: usize) {
        if index < self.fields.len() {
            self.focus = index;
        }
    }

    pub fn move_focus(&mut self, step: isize) {
        let n = self.fields.len() as isize;
        self.focus = (self.focus as isize + step).rem_euclid(n) as usize;
    }

    pub fn handle(&mut self, ev: &FieldEvent) -> bool {
        if let FieldEvent::Key { key: Keycode::Tab, shift, .. } = ev {
            self.move_focus(if *shift { -1 } else { 1 });
            return true;
        }
        self.fields[self.focus].handle(ev)
    }
}

/// A labelled rectangle that knows whether it was clicked. A button with an
/// icon draws that instead of its label, and the label becomes the tooltip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Button {
    pub label: String,
    pub rect: RectI,
    pub icon: Option<Icon>,
}

impl Button {
    pub fn new(label: &str, rect: RectI, icon: Option<Icon>) -> Button {
        Button { label: label.to_string(), rect, icon }
    }

    /// Edges are inclusive at the top-left only.
    pub fn hit(&self, pos: (i32, i32)) -> bool {
        let (x, y, w, h) = self.rect;
        pos.0 >= x && pos.0 < x + w && pos.1 >= y && pos.1 < y + h
    }
}

/// Draw a button; primary ones are filled rather than outlined.
pub fn draw_button(
    p: &mut dyn Painter,
    font: &Font,
    button: &Button,
    primary: bool,
    hover: bool,
    icon_colour: Rgb,
) {
    let fill = if primary {
        PRIMARY
    } else if hover {
        HOVER
    } else {
        BUTTON
    };
    p.fill_round_rect(button.rect, 4, fill);
    if !primary {
        p.outline_rect(button.rect, 4, 1, BORDER);
    }
    let (x, y, w, h) = button.rect;
    if let Some(icon) = &button.icon {
        p.draw_icon(icon, (x + 3, y + 2, w - 6, h - 4), icon_colour);
        return;
    }
    let (tw, th) = font.measure(&button.label);
    p.draw_text(font, &button.label, (x + (w - tw as i32) / 2, y + (h - th as i32) / 2), TEXT);
}

/// A small caption just below `anchor`, kept within `0..bounds_w`.
pub fn draw_tooltip(p: &mut dyn Painter, font: &Font, text: &str, anchor: RectI, bounds_w: i32) {
    let (tw, th) = font.measure(text);
    let (w, h) = (tw as i32 + 12, th as i32 + 6);
    let mut x = anchor.0;
    let y = anchor.1 + anchor.3 + 4;
    if x + w > bounds_w - 2 {
        x = bounds_w - 2 - w;
    }
    x = x.max(2);
    let box_ = (x, y, w, h);
    p.fill_round_rect(box_, 4, BUTTON);
    p.outline_rect(box_, 4, 1, BORDER);
    p.draw_text(font, text, (x + (w - tw as i32) / 2, y + (h - th as i32) / 2), TEXT);
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    pub enum Call {
        FillRect(RectI, Rgb),
        FillRound(RectI, i32, Rgb),
        Outline(RectI, i32, i32, Rgb),
        Line((i32, i32), (i32, i32), Rgb),
        Text(String, (i32, i32), Rgb),
        Icon(Icon, RectI, Rgb),
    }

    #[derive(Default)]
    pub struct RecordingPainter {
        pub calls: Vec<Call>,
    }

    impl Painter for RecordingPainter {
        fn fill_rect(&mut self, r: RectI, rgb: Rgb) {
            self.calls.push(Call::FillRect(r, rgb));
        }
        fn fill_round_rect(&mut self, r: RectI, radius: i32, rgb: Rgb) {
            self.calls.push(Call::FillRound(r, radius, rgb));
        }
        fn outline_rect(&mut self, r: RectI, radius: i32, width: i32, rgb: Rgb) {
            self.calls.push(Call::Outline(r, radius, width, rgb));
        }
        fn line(&mut self, from: (i32, i32), to: (i32, i32), rgb: Rgb) {
            self.calls.push(Call::Line(from, to, rgb));
        }
        fn draw_text(&mut self, _font: &Font, text: &str, at: (i32, i32), rgb: Rgb) {
            self.calls.push(Call::Text(text.to_string(), at, rgb));
        }
        fn draw_icon(&mut self, icon: &Icon, r: RectI, rgb: Rgb) {
            self.calls.push(Call::Icon(icon.clone(), r, rgb));
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn debug_output_never_shows_a_masked_value() {
        let field = TextField::new("Password").with_value("hunter2-secret").masked(true);
        let text = format!("{field:?}");
        assert!(!text.contains("hunter2-secret"), "{text}");
        assert!(text.contains("14 chars") && text.contains("Password"), "{text}");
        let form = Form::new(vec![TextField::new("Host").with_value("example.org"), field]);
        let text = format!("{form:?}");
        assert!(!text.contains("hunter2-secret"), "{text}");
        assert!(text.contains("example.org"), "an unmasked value may show: {text}");
    }

    use super::testing::*;
    use super::*;
    use crate::ui::text::Face;

    fn typed(t: &str) -> FieldEvent {
        FieldEvent::Text(t.to_string())
    }

    fn pressed(key: Keycode) -> FieldEvent {
        FieldEvent::Key { key, ctrl: false, shift: false }
    }

    fn ctrl(key: Keycode) -> FieldEvent {
        FieldEvent::Key { key, ctrl: true, shift: false }
    }

    fn field() -> TextField {
        TextField::new("Host")
    }

    #[test]
    fn typing_appends_characters() {
        let mut f = field();
        for c in "10.0".chars() {
            f.handle(&typed(&c.to_string()));
        }
        assert_eq!(f.value, "10.0");
    }

    #[test]
    fn a_multi_character_text_event_is_inserted_whole() {
        let mut f = field();
        f.handle(&typed("hello"));
        assert_eq!(f.value, "hello");
    }

    #[test]
    fn text_is_inserted_at_the_cursor_not_the_end() {
        let mut f = field().with_value("ac");
        f.handle(&pressed(Keycode::Left));
        f.handle(&typed("b"));
        assert_eq!(f.value, "abc");
    }

    #[test]
    fn backspace_deletes_before_the_cursor() {
        let mut f = field().with_value("abc");
        f.handle(&pressed(Keycode::Backspace));
        assert_eq!(f.value, "ab");
    }

    #[test]
    fn backspace_at_the_start_does_nothing() {
        let mut f = field().with_value("abc");
        f.handle(&pressed(Keycode::Home));
        f.handle(&pressed(Keycode::Backspace));
        assert_eq!(f.value, "abc");
    }

    #[test]
    fn delete_removes_the_character_under_the_cursor() {
        let mut f = field().with_value("abc");
        f.handle(&pressed(Keycode::Home));
        f.handle(&pressed(Keycode::Delete));
        assert_eq!(f.value, "bc");
    }

    #[test]
    fn cursor_movement_is_clamped_to_the_text() {
        let mut f = field().with_value("ab");
        for _ in 0..5 {
            f.handle(&pressed(Keycode::Right));
        }
        assert_eq!(f.cursor, 2);
        for _ in 0..5 {
            f.handle(&pressed(Keycode::Left));
        }
        assert_eq!(f.cursor, 0);
    }

    #[test]
    fn home_and_end_jump_to_the_ends() {
        let mut f = field().with_value("abcd");
        f.handle(&pressed(Keycode::Home));
        assert_eq!(f.cursor, 0);
        f.handle(&pressed(Keycode::End));
        assert_eq!(f.cursor, 4);
    }

    #[test]
    fn ctrl_u_clears_the_field() {
        let mut f = field().with_value("abcd");
        f.handle(&ctrl(Keycode::U));
        assert_eq!(f.value, "");
        assert_eq!(f.cursor, 0);
    }

    #[test]
    fn a_maximum_length_is_enforced() {
        let mut f = field().with_max_length(3);
        f.handle(&typed("abcdef"));
        assert_eq!(f.value, "abc");
    }

    #[test]
    fn a_numeric_field_ignores_non_digits() {
        let mut port = TextField::new("Port").numeric(true);
        port.handle(&typed("59a0b0"));
        assert_eq!(port.value, "5900");
    }

    #[test]
    fn paste_inserts_from_the_clipboard() {
        let mut f = field();
        f.handle(&FieldEvent::Paste("10.0.0.5".into()));
        assert_eq!(f.value, "10.0.0.5");
    }

    #[test]
    fn paste_with_nothing_on_the_clipboard_is_harmless() {
        let mut f = field();
        f.handle(&FieldEvent::Paste(String::new()));
        assert_eq!(f.value, "");
    }

    #[test]
    fn paste_strips_newlines_that_would_never_be_typed() {
        let mut f = field();
        f.handle(&FieldEvent::Paste("10.0.0.5\n".into()));
        assert_eq!(f.value, "10.0.0.5");
    }

    #[test]
    fn ctrl_v_is_left_to_the_caller_to_turn_into_a_paste() {
        let mut f = field();
        assert!(!f.handle(&ctrl(Keycode::V)));
    }

    #[test]
    fn editing_counts_characters_not_bytes() {
        let mut f = field().with_value("aéb");
        f.handle(&pressed(Keycode::Left));
        f.handle(&pressed(Keycode::Backspace));
        assert_eq!(f.value, "ab");
    }

    #[test]
    fn a_masked_field_hides_its_display_text_but_keeps_the_value() {
        let f = TextField::new("Password").with_value("hunter2").masked(true);
        assert_eq!(f.value, "hunter2");
        assert!(f.display().chars().all(|c| c == '•'));
        assert_eq!(f.display().chars().count(), 7);
    }

    #[test]
    fn an_unmasked_field_displays_what_was_typed() {
        assert_eq!(field().with_value("visible").display(), "visible");
    }

    #[test]
    fn tab_moves_focus_and_wraps() {
        let mut form = Form::new(vec![field(), field(), field()]);
        assert_eq!(form.focus, 0);
        form.handle(&pressed(Keycode::Tab));
        assert_eq!(form.focus, 1);
        form.handle(&pressed(Keycode::Tab));
        form.handle(&pressed(Keycode::Tab));
        assert_eq!(form.focus, 0);
    }

    #[test]
    fn shift_tab_moves_focus_backwards() {
        let mut form = Form::new(vec![field(), field()]);
        form.handle(&FieldEvent::Key { key: Keycode::Tab, ctrl: false, shift: true });
        assert_eq!(form.focus, 1);
    }

    #[test]
    fn typing_reaches_only_the_focused_field() {
        let mut form = Form::new(vec![field(), field()]);
        form.handle(&typed("a"));
        form.handle(&pressed(Keycode::Tab));
        form.handle(&typed("b"));
        assert_eq!((form.fields[0].value.as_str(), form.fields[1].value.as_str()), ("a", "b"));
    }

    #[test]
    fn focus_can_be_set_directly_for_clicks() {
        let mut form = Form::new(vec![field(), field()]);
        form.set_focus(1);
        form.handle(&typed("x"));
        assert_eq!(form.fields[1].value, "x");
    }

    #[test]
    fn a_click_inside_a_button_hits_it() {
        assert!(Button::new("Connect", (10, 20, 100, 30), None).hit((50, 30)));
    }

    #[test]
    fn a_click_outside_a_button_misses() {
        let b = Button::new("Connect", (10, 20, 100, 30), None);
        assert!(!b.hit((5, 30)));
        assert!(!b.hit((50, 60)));
    }

    #[test]
    fn button_edges_are_inclusive_at_the_top_left_only() {
        let b = Button::new("Connect", (10, 20, 100, 30), None);
        assert!(b.hit((10, 20)));
        assert!(!b.hit((110, 50)));
    }

    // Drawing helpers, asserted through the recording painter.

    fn font() -> Font {
        Font::new(Face::Regular, 13.0)
    }

    #[test]
    fn a_plain_button_is_filled_outlined_and_labelled_in_the_middle() {
        let f = font();
        let b = Button::new("Connect", (10, 20, 100, 30), None);
        let mut p = RecordingPainter::default();
        draw_button(&mut p, &f, &b, false, false, TEXT);
        let (tw, th) = f.measure("Connect");
        assert_eq!(
            p.calls,
            vec![
                Call::FillRound((10, 20, 100, 30), 4, BUTTON),
                Call::Outline((10, 20, 100, 30), 4, 1, BORDER),
                Call::Text(
                    "Connect".into(),
                    (10 + (100 - tw as i32) / 2, 20 + (30 - th as i32) / 2),
                    TEXT
                ),
            ]
        );
    }

    #[test]
    fn hover_and_primary_change_the_fill_and_primary_has_no_outline() {
        let f = font();
        let b = Button::new("x", (0, 0, 50, 20), None);
        let mut p = RecordingPainter::default();
        draw_button(&mut p, &f, &b, false, true, TEXT);
        assert_eq!(p.calls[0], Call::FillRound((0, 0, 50, 20), 4, HOVER));
        let mut p = RecordingPainter::default();
        draw_button(&mut p, &f, &b, true, true, TEXT);
        assert_eq!(p.calls[0], Call::FillRound((0, 0, 50, 20), 4, PRIMARY));
        assert!(!p.calls.iter().any(|c| matches!(c, Call::Outline(..))));
    }

    #[test]
    fn an_icon_button_draws_its_icon_inset_instead_of_its_label() {
        let f = font();
        let b = Button::new("Paste", (10, 5, 30, 20), Some(Icon::Paste));
        let mut p = RecordingPainter::default();
        draw_button(&mut p, &f, &b, false, false, (1, 2, 3));
        assert_eq!(p.calls.last(), Some(&Call::Icon(Icon::Paste, (13, 7, 24, 16), (1, 2, 3))));
        assert!(!p.calls.iter().any(|c| matches!(c, Call::Text(..))));
    }

    #[test]
    fn a_tooltip_sits_below_the_anchor() {
        let f = font();
        let mut p = RecordingPainter::default();
        draw_tooltip(&mut p, &f, "Paste", (100, 5, 30, 20), 800);
        let (tw, th) = f.measure("Paste");
        assert_eq!(p.calls[0], Call::FillRound((100, 29, tw as i32 + 12, th as i32 + 6), 4, BUTTON));
    }

    #[test]
    fn a_tooltip_is_kept_on_screen() {
        let f = font();
        let (tw, _) = f.measure("Disconnect");
        let w = tw as i32 + 12;
        let mut p = RecordingPainter::default();
        draw_tooltip(&mut p, &f, "Disconnect", (290, 5, 30, 20), 320);
        match &p.calls[0] {
            Call::FillRound((x, _, bw, _), ..) => assert_eq!((*x, *bw), (320 - 2 - w, w)),
            c => panic!("{c:?}"),
        }
        let mut p = RecordingPainter::default();
        draw_tooltip(&mut p, &f, "Disconnect", (-20, 5, 30, 20), 320);
        match &p.calls[0] {
            Call::FillRound((x, ..), ..) => assert_eq!(*x, 2),
            c => panic!("{c:?}"),
        }
    }
}
