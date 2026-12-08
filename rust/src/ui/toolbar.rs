//! A strip of icon buttons above the framebuffer. Ported from the `Toolbar`
//! class in `viewer.py`. Each button's label is its tooltip, shown while the
//! pointer rests on it.

use crate::input::Action;
use crate::protocol::pixel::depth_short;

use super::geometry::{screen_label, RectI};
use super::icons::{Icon, DISCONNECT_RED};
use super::text::Font;
use super::widgets::{draw_button, draw_tooltip, Button, Painter, BORDER, TEXT};

pub const HEIGHT: i32 = 30;
pub const REVEAL_BAND: i32 = 3;
pub const PAD: i32 = 6;
pub const GAP: i32 = 6;
pub const BUTTON_W: i32 = 30;
pub const BUTTON_H: i32 = HEIGHT - 10;
pub const BAR_BG: (u8, u8, u8) = (30, 33, 40);

pub const FULLSCREEN: usize = 0;
pub const KEYS: usize = 1;
pub const COLOURS: usize = 2;
pub const SCREEN: usize = 3;
pub const REFRESH: usize = 4;
pub const PASTE: usize = 5;
pub const DISCONNECT: usize = 6;

const ACTIONS: [Action; 7] = [
    Action::Fullscreen,
    Action::Keyboard,
    Action::Colours,
    Action::Screen,
    Action::Refresh,
    Action::Paste,
    Action::Disconnect,
];

#[derive(Debug)]
pub struct Toolbar {
    buttons: Vec<Button>,
    rect: RectI,
    fullscreen: bool,
    keys_remote: bool,
    revealed: bool,
    pointer: Option<(i32, i32)>,
}

impl Toolbar {
    pub const HEIGHT: i32 = HEIGHT;
    pub const REVEAL_BAND: i32 = REVEAL_BAND;

    pub fn new(width: i32) -> Toolbar {
        let b = |label: &str, icon: Icon| Button::new(label, (0, 0, 1, 1), Some(icon));
        let mut t = Toolbar {
            buttons: vec![
                b("Fullscreen", Icon::Fullscreen),
                b("Keys: local", Icon::Keyboard),
                b("Colour: full", Icon::Colours(32)),
                b("Screen: single", Icon::Screen("single".into())),
                b("Refresh screen", Icon::Refresh),
                b("Paste", Icon::Paste),
                b("Disconnect", Icon::Disconnect),
            ],
            rect: (0, 0, width, HEIGHT),
            fullscreen: false,
            keys_remote: false,
            revealed: false,
            pointer: None,
        };
        t.layout(width);
        t
    }

    /// The buttons in order: Fullscreen, Keys, Colour, Screen, Refresh, Paste,
    /// Disconnect.
    pub fn buttons(&self) -> &[Button] {
        &self.buttons
    }

    pub fn rect(&self) -> RectI {
        self.rect
    }

    pub fn layout(&mut self, width: i32) {
        self.rect = (0, 0, width, HEIGHT);
        let y = (HEIGHT - BUTTON_H) / 2;
        let mut x = PAD;
        for button in &mut self.buttons {
            button.rect = (x, y, BUTTON_W, BUTTON_H);
            x += BUTTON_W + GAP;
        }
    }

    pub fn set_fullscreen(&mut self, value: bool) {
        self.fullscreen = value;
        self.revealed = false;
        let b = &mut self.buttons[FULLSCREEN];
        b.label = if value { "Windowed" } else { "Fullscreen" }.into();
        b.icon = Some(if value { Icon::Windowed } else { Icon::Fullscreen });
    }

    /// Show whether keystrokes are going to the remote or staying local.
    pub fn set_keyboard(&mut self, grabbed: bool) {
        self.keys_remote = grabbed;
        self.buttons[KEYS].label = if grabbed { "Keys: remote" } else { "Keys: local" }.into();
    }

    /// Show the colour depth currently negotiated.
    pub fn set_colours(&mut self, bits: u8) {
        let b = &mut self.buttons[COLOURS];
        b.label = format!("Colour: {}", depth_short(bits));
        b.icon = Some(Icon::Colours(bits));
    }

    /// Show which of the remote's screens the pointer is placed for.
    pub fn set_screen(&mut self, screen: &str) {
        let b = &mut self.buttons[SCREEN];
        b.label = format!("Screen: {}", screen_label(screen));
        b.icon = Some(Icon::Screen(screen.to_string()));
    }

    pub fn visible(&self) -> bool {
        if self.fullscreen {
            self.revealed
        } else {
            true
        }
    }

    /// Index into `buttons()` of the button under the pointer, whose tooltip
    /// is showing.
    pub fn hovered(&self) -> Option<usize> {
        let pos = self.pointer?;
        if !self.visible() {
            return None;
        }
        self.buttons.iter().position(|b| b.hit(pos))
    }

    pub fn pointer_moved(&mut self, pos: (i32, i32)) {
        self.pointer = Some(pos);
        if !self.fullscreen {
            return;
        }
        let y = pos.1;
        // Once up, the bar stays up anywhere over itself, so the pointer can
        // travel to a button without it vanishing on the way.
        self.revealed = if self.revealed { y < HEIGHT } else { y <= REVEAL_BAND };
    }

    /// The pointer has left the window, taking any tooltip with it.
    pub fn pointer_left(&mut self) {
        self.pointer = None;
    }

    /// True if this pointer event belongs to the bar, not the remote.
    pub fn consumes(&self, pos: (i32, i32)) -> bool {
        let (x, y, w, h) = self.rect;
        self.visible() && pos.0 >= x && pos.0 < x + w && pos.1 >= y && pos.1 < y + h
    }

    pub fn action_at(&self, pos: (i32, i32)) -> Option<Action> {
        if !self.visible() {
            return None;
        }
        self.buttons.iter().position(|b| b.hit(pos)).map(|i| ACTIONS[i])
    }

    pub fn draw(&self, p: &mut dyn Painter, font: &Font) {
        let (x, y, w, h) = self.rect;
        p.fill_rect(self.rect, BAR_BG);
        p.line((x, y + h - 1), (x + w, y + h - 1), BORDER);
        let hovered = self.hovered();
        for (i, button) in self.buttons.iter().enumerate() {
            draw_button(
                p,
                font,
                button,
                // Lit while keystrokes go to the remote, as a toggle that is on.
                i == KEYS && self.keys_remote,
                Some(i) == hovered,
                if i == DISCONNECT { DISCONNECT_RED } else { TEXT },
            );
        }
        if let Some(i) = hovered {
            draw_tooltip(p, font, &self.buttons[i].label, self.buttons[i].rect, w);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::text::Face;
    use crate::ui::widgets::testing::{Call, RecordingPainter};
    use crate::ui::widgets::PRIMARY;

    fn bar(width: i32, fullscreen: bool) -> Toolbar {
        let mut t = Toolbar::new(width);
        t.set_fullscreen(fullscreen);
        t
    }

    fn windowed() -> Toolbar {
        bar(800, false)
    }

    fn centre(r: RectI) -> (i32, i32) {
        (r.0 + r.2 / 2, r.1 + r.3 / 2)
    }

    fn contains(outer: RectI, inner: RectI) -> bool {
        inner.0 >= outer.0
            && inner.1 >= outer.1
            && inner.0 + inner.2 <= outer.0 + outer.2
            && inner.1 + inner.3 <= outer.1 + outer.3
    }

    fn button_rect(t: &Toolbar, i: usize) -> RectI {
        t.buttons()[i].rect
    }

    // --- visibility ---

    #[test]
    fn windowed_mode_always_shows_the_bar() {
        let mut t = bar(800, false);
        assert!(t.visible());
        t.pointer_moved((400, 500));
        assert!(t.visible());
    }

    #[test]
    fn fullscreen_starts_with_the_bar_hidden() {
        assert!(!bar(800, true).visible());
    }

    #[test]
    fn touching_the_top_edge_reveals_the_bar_in_fullscreen() {
        let mut t = bar(800, true);
        t.pointer_moved((400, 0));
        assert!(t.visible());
    }

    #[test]
    fn the_reveal_band_is_only_a_few_pixels() {
        let mut t = bar(800, true);
        t.pointer_moved((400, REVEAL_BAND));
        assert!(t.visible());
        let mut t = bar(800, true);
        t.pointer_moved((400, REVEAL_BAND + 1));
        assert!(!t.visible(), "must touch the very top to reveal");
    }

    #[test]
    fn a_revealed_bar_stays_up_while_the_pointer_is_over_it() {
        let mut t = bar(800, true);
        t.pointer_moved((400, 0));
        t.pointer_moved((400, HEIGHT - 1));
        assert!(t.visible());
    }

    #[test]
    fn moving_off_the_bar_hides_it_again() {
        let mut t = bar(800, true);
        t.pointer_moved((400, 0));
        t.pointer_moved((400, HEIGHT + 10));
        assert!(!t.visible());
    }

    #[test]
    fn entering_fullscreen_hides_a_bar_that_was_showing() {
        let mut t = bar(800, false);
        assert!(t.visible());
        t.set_fullscreen(true);
        assert!(!t.visible());
    }

    #[test]
    fn leaving_fullscreen_brings_the_bar_back() {
        let mut t = bar(800, true);
        t.set_fullscreen(false);
        assert!(t.visible());
    }

    // --- labels and hit-testing ---

    #[test]
    fn the_button_label_names_the_mode_it_switches_to() {
        assert_eq!(bar(800, false).buttons()[FULLSCREEN].label, "Fullscreen");
        assert_eq!(bar(800, true).buttons()[FULLSCREEN].label, "Windowed");
    }

    #[test]
    fn a_visible_bar_consumes_pointer_events_over_itself() {
        let t = windowed();
        assert!(t.consumes((400, 5)));
        assert!(!t.consumes((400, HEIGHT + 5)));
    }

    #[test]
    fn a_hidden_bar_consumes_nothing() {
        assert!(!bar(800, true).consumes((400, 1)));
    }

    #[test]
    fn clicking_the_buttons_reports_the_action() {
        let t = windowed();
        assert_eq!(t.action_at(centre(button_rect(&t, FULLSCREEN))), Some(Action::Fullscreen));
        assert_eq!(t.action_at(centre(button_rect(&t, DISCONNECT))), Some(Action::Disconnect));
    }

    #[test]
    fn clicking_empty_bar_space_is_not_an_action() {
        let t = windowed();
        let last = button_rect(&t, DISCONNECT);
        let empty = (last.0 + last.2 + 20, 5);
        assert!(t.consumes(empty), "pick a point still inside the bar");
        assert_eq!(t.action_at(empty), None);
    }

    #[test]
    fn a_hidden_bar_reports_no_action() {
        let t = bar(800, true);
        assert_eq!(t.action_at(centre(button_rect(&t, FULLSCREEN))), None);
    }

    #[test]
    fn the_buttons_stay_inside_the_bar_when_it_is_relaid_out() {
        let mut t = bar(1920, false);
        t.layout(640);
        for b in t.buttons() {
            assert!(contains(t.rect(), b.rect), "{}", b.label);
        }
    }

    // --- keyboard button ---

    #[test]
    fn the_keyboard_button_reports_where_keys_are_going() {
        let mut t = windowed();
        t.set_keyboard(false);
        assert_eq!(t.buttons()[KEYS].label, "Keys: local");
        t.set_keyboard(true);
        assert_eq!(t.buttons()[KEYS].label, "Keys: remote");
    }

    #[test]
    fn clicking_the_keyboard_button_reports_its_action() {
        let t = windowed();
        assert_eq!(t.action_at(centre(button_rect(&t, KEYS))), Some(Action::Keyboard));
    }

    #[test]
    fn a_hidden_bar_reports_no_keyboard_action() {
        let t = bar(800, true);
        assert_eq!(t.action_at(centre(button_rect(&t, KEYS))), None);
    }

    #[test]
    fn every_button_fits_inside_the_bar() {
        for width in [320, 480, 640, 1920] {
            let mut t = bar(width, false);
            t.layout(width);
            for b in t.buttons() {
                assert!(contains(t.rect(), b.rect), "{} at {width}", b.label);
            }
        }
    }

    #[test]
    fn the_buttons_never_overlap_each_other() {
        for width in [320, 480, 1920] {
            let mut t = bar(width, false);
            t.layout(width);
            let mut rects: Vec<RectI> = t.buttons().iter().map(|b| b.rect).collect();
            rects.sort_by_key(|r| r.0);
            for pair in rects.windows(2) {
                assert!(pair[0].0 + pair[0].2 <= pair[1].0, "overlap at width {width}");
            }
        }
    }

    // --- colour depth button ---

    #[test]
    fn the_colour_button_shows_the_current_depth() {
        let mut t = windowed();
        for (bits, expected) in [(32, "full"), (16, "16"), (8, "256")] {
            t.set_colours(bits);
            assert!(t.buttons()[COLOURS].label.contains(expected));
        }
        t.set_colours(16);
        assert_eq!(t.buttons()[COLOURS].label, "Colour: 16");
    }

    #[test]
    fn clicking_the_colour_button_reports_its_action() {
        let t = windowed();
        assert_eq!(t.action_at(centre(button_rect(&t, COLOURS))), Some(Action::Colours));
    }

    #[test]
    fn icon_buttons_keep_their_size_even_in_the_smallest_window() {
        let mut narrow = bar(320, false);
        narrow.layout(320);
        let mut wide = bar(1920, false);
        wide.layout(1920);
        let sizes = |t: &Toolbar| t.buttons().iter().map(|b| (b.rect.2, b.rect.3)).collect::<Vec<_>>();
        assert_eq!(sizes(&narrow), sizes(&wide));
        for b in narrow.buttons() {
            assert!(contains(narrow.rect(), b.rect), "{}", b.label);
        }
    }

    // --- screen button ---

    #[test]
    fn the_screen_button_reports_its_action() {
        let t = windowed();
        assert_eq!(t.action_at(centre(button_rect(&t, SCREEN))), Some(Action::Screen));
    }

    #[test]
    fn the_screen_button_names_the_choice() {
        let mut t = windowed();
        for (choice, expected) in [("single", "single"), ("left", "left"), ("right", "right")] {
            t.set_screen(choice);
            assert!(t.buttons()[SCREEN].label.to_lowercase().contains(expected));
        }
    }

    #[test]
    fn the_screen_icon_follows_the_choice() {
        let mut t = windowed();
        let mut icons = Vec::new();
        for choice in ["single", "left", "right", "4480x1440+0+0"] {
            t.set_screen(choice);
            let icon = t.buttons()[SCREEN].icon.clone();
            assert_eq!(icon, Some(Icon::Screen(choice.to_string())));
            if !icons.contains(&icon) {
                icons.push(icon);
            }
        }
        assert_eq!(icons.len(), 4);
    }

    // --- refresh and paste buttons ---

    #[test]
    fn the_refresh_button_reports_its_action() {
        let t = windowed();
        assert_eq!(t.action_at(centre(button_rect(&t, REFRESH))), Some(Action::Refresh));
    }

    #[test]
    fn the_paste_button_reports_its_action() {
        let t = windowed();
        assert_eq!(t.action_at(centre(button_rect(&t, PASTE))), Some(Action::Paste));
    }

    #[test]
    fn the_toolbar_carries_seven_buttons() {
        assert_eq!(windowed().buttons().len(), 7);
    }

    #[test]
    fn seven_buttons_still_fit_and_do_not_overlap() {
        for width in [320, 640, 1920] {
            let mut t = bar(width, false);
            t.layout(width);
            let mut rects: Vec<RectI> = t.buttons().iter().map(|b| b.rect).collect();
            for b in t.buttons() {
                assert!(contains(t.rect(), b.rect), "{} at {width}", b.label);
            }
            rects.sort_by_key(|r| r.0);
            for pair in rects.windows(2) {
                assert!(pair[0].0 + pair[0].2 <= pair[1].0, "{width}");
            }
        }
    }

    // --- icons and tooltips ---

    #[test]
    fn every_button_is_an_icon() {
        for b in windowed().buttons() {
            assert!(b.icon.is_some(), "{}", b.label);
        }
    }

    #[test]
    fn the_fullscreen_icon_follows_the_mode() {
        assert_eq!(bar(800, false).buttons()[FULLSCREEN].icon, Some(Icon::Fullscreen));
        assert_eq!(bar(800, true).buttons()[FULLSCREEN].icon, Some(Icon::Windowed));
    }

    #[test]
    fn the_colour_icon_follows_the_depth() {
        let mut t = windowed();
        let mut icons = Vec::new();
        for bits in [32, 16, 8] {
            t.set_colours(bits);
            let icon = t.buttons()[COLOURS].icon.clone();
            if !icons.contains(&icon) {
                icons.push(icon);
            }
        }
        assert_eq!(icons.len(), 3);
    }

    #[test]
    fn resting_on_a_button_hovers_it() {
        let mut t = windowed();
        t.pointer_moved(centre(button_rect(&t, PASTE)));
        assert_eq!(t.hovered(), Some(PASTE));
    }

    #[test]
    fn nothing_is_hovered_off_the_buttons() {
        let mut t = windowed();
        t.pointer_moved((400, HEIGHT + 50));
        assert_eq!(t.hovered(), None);
    }

    #[test]
    fn leaving_the_window_drops_the_hover() {
        let mut t = windowed();
        t.pointer_moved(centre(button_rect(&t, PASTE)));
        t.pointer_left();
        assert_eq!(t.hovered(), None);
    }

    #[test]
    fn a_hidden_bar_hovers_nothing() {
        let mut t = bar(800, true);
        t.pointer_moved((centre(button_rect(&t, PASTE)).0, HEIGHT + 50));
        assert_eq!(t.hovered(), None);
    }

    #[test]
    fn the_bar_draws_its_icons_and_tooltip() {
        let font = Font::new(Face::Regular, 13.0);
        let mut t = bar(320, false);
        t.set_keyboard(true);
        t.pointer_moved(centre(button_rect(&t, DISCONNECT)));
        let mut p = RecordingPainter::default();
        t.draw(&mut p, &font);

        assert_eq!(p.calls[0], Call::FillRect((0, 0, 320, 30), BAR_BG));
        assert_eq!(p.calls[1], Call::Line((0, 29), (320, 29), BORDER));
        let icons: Vec<_> = p.calls.iter().filter(|c| matches!(c, Call::Icon(..))).collect();
        assert_eq!(icons.len(), 7);
        // Disconnect's icon is red, the others TEXT.
        assert!(matches!(icons[6], Call::Icon(Icon::Disconnect, _, c) if *c == DISCONNECT_RED));
        assert!(matches!(icons[0], Call::Icon(_, _, c) if *c == TEXT));
        // Keys is lit while keystrokes go to the remote.
        assert!(p.calls.contains(&Call::FillRound(button_rect(&t, KEYS), 4, PRIMARY)));
        // The tooltip (starting 4px under the button) reaches below the bar.
        assert!(p.calls.iter().any(|c| matches!(c, Call::FillRound((_, y, _, h), ..) if *y + *h > HEIGHT)));
        assert!(p.calls.iter().any(|c| matches!(c, Call::Text(s, (_, y), _) if s == "Disconnect" && *y >= HEIGHT)));
    }

    #[test]
    fn no_tooltip_is_drawn_with_nothing_hovered() {
        let font = Font::new(Face::Regular, 13.0);
        let t = windowed();
        let mut p = RecordingPainter::default();
        t.draw(&mut p, &font);
        assert!(!p.calls.iter().any(|c| matches!(c, Call::Text(..))));
    }
}
