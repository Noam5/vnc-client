//! Window geometry and screen layouts: pure arithmetic, no SDL.
//! Ported from `viewer.py`, using the same integer arithmetic.

use std::fmt;

/// A rectangle as (x, y, width, height) in window pixels.
pub type RectI = (i32, i32, i32, i32);

/// Smallest window worth opening.
pub const MIN_SIZE: (i32, i32) = (320, 240);
/// How much of the screen to leave for panels and window decoration.
pub const SCREEN_MARGIN: (i32, i32) = (80, 120);

pub const SINGLE: &str = "single";
pub const LEFT: &str = "left";
pub const RIGHT: &str = "right";
pub const SCREENS: [&str; 3] = [SINGLE, LEFT, RIGHT];
pub const SCREEN_LABELS: [&str; 3] = ["Single", "Left of 2", "Right of 2"];

/// A screen choice: single, left, right, or a normalised `WxH+X+Y` geometry.
pub type Screen = String;

/// The largest centred rect of the remote's aspect ratio fitting the window.
pub fn fit_rect(rw: u16, rh: u16, ww: i32, wh: i32) -> RectI {
    if rw == 0 || rh == 0 || ww <= 0 || wh <= 0 {
        return (0, 0, 0, 0);
    }
    let (rw, rh) = (f64::from(rw), f64::from(rh));
    let scale = (f64::from(ww) / rw).min(f64::from(wh) / rh);
    let w = (rw * scale) as i32;
    let h = (rh * scale) as i32;
    ((ww - w).div_euclid(2), (wh - h).div_euclid(2), w, h)
}

/// Window size that shows the remote 1:1 where the screen allows it. `chrome`
/// is the toolbar height, added on top of the image.
pub fn initial_size(rw: u16, rh: u16, dw: i32, dh: i32, chrome: i32) -> (u32, u32) {
    let max_w = MIN_SIZE.0.max(dw.saturating_sub(SCREEN_MARGIN.0));
    let max_h = MIN_SIZE.1.max(dh.saturating_sub(SCREEN_MARGIN.1));
    let w = i32::from(rw).min(max_w);
    let h = i32::from(rh).saturating_add(chrome).min(max_h);
    (w.max(0) as u32, h.max(0) as u32)
}

/// `fit_rect`, but into the window below `top_inset` pixels of chrome.
pub fn viewport_rect(rw: u16, rh: u16, ww: i32, wh: i32, top_inset: i32) -> RectI {
    let available = wh.saturating_sub(top_inset);
    if ww <= 0 || available <= 0 {
        return (0, 0, 0, 0);
    }
    let (x, y, w, h) = fit_rect(rw, rh, ww, available);
    (x, y + top_inset, w, h)
}

/// Map a window position to a framebuffer pixel, or None if outside the image.
pub fn to_remote(pos: (i32, i32), rect: RectI, rw: u16, rh: u16) -> Option<(u16, u16)> {
    let (px, py) = pos;
    let (x, y, w, h) = rect;
    if w <= 0 || h <= 0 || rw == 0 || rh == 0 {
        return None;
    }
    if !(x <= px && px < x + w && y <= py && py < y + h) {
        return None;
    }
    let map = |p: i32, o: i32, r: u16, s: i32| -> u16 {
        let v = i64::from(p - o) * i64::from(r) / i64::from(s);
        v.min(i64::from(r) - 1) as u16
    };
    Some((map(px, x, rw, w), map(py, y, rh, h)))
}

/// [`to_remote`] for a position anywhere, even outside the window: it is
/// first moved to the nearest pixel of the image. `None` only when there is
/// no image at all. For releasing a button the remote saw pressed, wherever
/// the pointer has gone since.
pub fn to_remote_clamped(pos: (i32, i32), rect: RectI, rw: u16, rh: u16) -> Option<(u16, u16)> {
    let (x, y, w, h) = rect;
    if w <= 0 || h <= 0 {
        return None;
    }
    let clamp = |p: i32, o: i32, s: i32| p.clamp(o, o.saturating_add(s - 1));
    to_remote((clamp(pos.0, x, w), clamp(pos.1, y, h)), rect, rw, rh)
}

/// The remote's whole desktop, when the framebuffer shows only one screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesktopLayout {
    pub width: u32,
    pub height: u32,
    pub x: u32,
    pub y: u32,
}

impl DesktopLayout {
    pub fn new(width: u32, height: u32, x: u32, y: u32) -> Self {
        Self { width, height, x, y }
    }

    /// Read an X geometry, `WxH` or `WxH+X+Y`.
    pub fn parse(spec: &str) -> Result<Self, String> {
        let bad = || format!("expected WIDTHxHEIGHT+X+Y, got '{spec}'");
        let s = spec.trim();
        let (size, offset) = match s.split_once('+') {
            Some((size, rest)) => (size, Some(rest)),
            None => (s, None),
        };
        let (w, h) = size.split_once('x').ok_or_else(bad)?;
        let num = |t: &str| -> Result<u32, String> {
            if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
                return Err(bad());
            }
            t.parse::<u32>().map_err(|_| bad())
        };
        let (width, height) = (num(w)?, num(h)?);
        let (x, y) = match offset {
            None => (0, 0),
            Some(rest) => {
                let (x, y) = rest.split_once('+').ok_or_else(bad)?;
                (num(x)?, num(y)?)
            }
        };
        if width == 0 || height == 0 {
            return Err(format!("desktop size must be positive, got '{spec}'"));
        }
        Ok(Self { width, height, x, y })
    }

    /// The coordinate to send so the server lands on this screen pixel.
    pub fn place(&self, pos: (u16, u16), rw: u16, rh: u16) -> (u16, u16) {
        let map = |off: u32, p: u16, r: u16, size: u32| -> u16 {
            if size == 0 || r == 0 {
                return 0;
            }
            let v = (u64::from(off) + u64::from(p)) * u64::from(r) / u64::from(size);
            v.min(u64::from(r) - 1) as u16
        };
        (map(self.x, pos.0, rw, self.width), map(self.y, pos.1, rh, self.height))
    }
}

impl fmt::Display for DesktopLayout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}+{}+{}", self.width, self.height, self.x, self.y)
    }
}

/// A normalised screen choice: single, left, right, or a `WxH+X+Y` geometry.
pub fn parse_screen(spec: &str) -> Result<Screen, String> {
    let choice = spec.trim().to_lowercase();
    if SCREENS.contains(&choice.as_str()) {
        return Ok(choice);
    }
    DesktopLayout::parse(&choice).map(|l| l.to_string())
}

/// The choice after this one, for a button that cycles through them.
pub fn next_screen(screen: &str) -> Screen {
    match SCREENS.iter().position(|s| *s == screen) {
        Some(i) => SCREENS[(i + 1) % SCREENS.len()].to_string(),
        None => SINGLE.to_string(),
    }
}

pub fn screen_label(screen: &str) -> String {
    match SCREENS.iter().position(|s| *s == screen) {
        Some(i) => SCREEN_LABELS[i],
        None => screen,
    }
    .to_lowercase()
}

/// The desktop a screen choice implies for this framebuffer, if not single.
pub fn screen_layout(screen: &str, rw: u16, rh: u16) -> Option<DesktopLayout> {
    let (rw, rh) = (u32::from(rw), u32::from(rh));
    match screen {
        LEFT => Some(DesktopLayout::new(2 * rw, rh, 0, 0)),
        RIGHT => Some(DesktopLayout::new(2 * rw, rh, rw, 0)),
        SINGLE => None,
        other => DesktopLayout::parse(other).ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dl(w: u32, h: u32, x: u32, y: u32) -> DesktopLayout {
        DesktopLayout::new(w, h, x, y)
    }

    #[test]
    fn exact_size_match_fills_window() {
        assert_eq!(fit_rect(1920, 1080, 1920, 1080), (0, 0, 1920, 1080));
    }
    #[test]
    fn scales_down_preserving_aspect() {
        assert_eq!(fit_rect(1920, 1080, 960, 540), (0, 0, 960, 540));
    }
    #[test]
    fn scales_up_to_fill_larger_window() {
        assert_eq!(fit_rect(640, 480, 1280, 960), (0, 0, 1280, 960));
    }
    #[test]
    fn window_wider_than_remote_letterboxes_horizontally() {
        assert_eq!(fit_rect(1000, 1000, 800, 400), (200, 0, 400, 400));
    }
    #[test]
    fn window_taller_than_remote_letterboxes_vertically() {
        assert_eq!(fit_rect(1000, 1000, 400, 800), (0, 200, 400, 400));
    }
    #[test]
    fn odd_leftover_pixel_does_not_overflow_the_window() {
        let (x, y, w, h) = fit_rect(1000, 1000, 801, 400);
        assert!(x + w <= 801 && y + h <= 400);
    }
    #[test]
    fn fit_rect_truncates_like_python() {
        // Values produced by Python's int(remote * min(w/rw, h/rh)).
        assert_eq!(fit_rect(1366, 768, 1000, 700), (0, 69, 1000, 562));
        assert_eq!(fit_rect(7, 3, 100, 100), (0, 29, 100, 42));
    }
    #[test]
    fn fit_rect_degenerate_inputs_do_not_panic() {
        assert_eq!(fit_rect(0, 1080, 800, 600), (0, 0, 0, 0));
        assert_eq!(fit_rect(1920, 0, 800, 600), (0, 0, 0, 0));
        assert_eq!(fit_rect(1920, 1080, 0, 600), (0, 0, 0, 0));
        assert_eq!(fit_rect(1920, 1080, 800, 0), (0, 0, 0, 0));
    }
    #[test]
    fn initial_size_clamps_to_screen() {
        assert_eq!(initial_size(1920, 1080, 1920, 1080, 30), (1840, 960));
        assert_eq!(initial_size(640, 480, 1920, 1080, 30), (640, 510));
        assert_eq!(initial_size(640, 480, 100, 100, 0), (320, 240));
    }
    #[test]
    fn top_left_of_image_maps_to_remote_origin() {
        assert_eq!(to_remote((200, 0), (200, 0, 400, 400), 1000, 1000), Some((0, 0)));
    }
    #[test]
    fn centre_of_image_maps_to_centre_of_remote() {
        assert_eq!(to_remote((400, 200), (200, 0, 400, 400), 1000, 1000), Some((500, 500)));
    }
    #[test]
    fn bottom_right_pixel_stays_inside_the_framebuffer() {
        assert_eq!(to_remote((599, 399), (200, 0, 400, 400), 1000, 1000), Some((997, 997)));
    }
    #[test]
    fn click_in_letterbox_bar_maps_to_nothing() {
        let rect = (200, 0, 400, 400);
        assert_eq!(to_remote((50, 200), rect, 1000, 1000), None);
        assert_eq!(to_remote((700, 200), rect, 1000, 1000), None);
    }
    #[test]
    fn a_clamped_position_is_moved_onto_the_nearest_image_pixel() {
        let rect = (200, 30, 400, 400);
        assert_eq!(to_remote_clamped((400, 230), rect, 1000, 1000), to_remote((400, 230), rect, 1000, 1000));
        assert_eq!(to_remote_clamped((50, 230), rect, 1000, 1000), Some((0, 500)));
        assert_eq!(to_remote_clamped((700, 230), rect, 1000, 1000), Some((997, 500)));
        assert_eq!(to_remote_clamped((400, 5), rect, 1000, 1000), Some((500, 0)));
        assert_eq!(to_remote_clamped((-9999, 9999), rect, 1000, 1000), Some((0, 997)));
        assert_eq!(to_remote_clamped((i32::MAX, i32::MIN), rect, 1000, 1000), Some((997, 0)));
        assert_eq!(to_remote_clamped((5, 5), (0, 0, 0, 0), 1920, 1080), None);
    }
    #[test]
    fn zero_and_tiny_windows_map_nothing() {
        assert_eq!(viewport_rect(1920, 1080, 800, 0, 30), (0, 0, 0, 0));
        assert_eq!(viewport_rect(1920, 1080, 800, 20, 30), (0, 0, 0, 0));
        assert_eq!(to_remote((5, 5), (0, 0, 0, 0), 1920, 1080), None);
    }
    #[test]
    fn viewport_rect_offsets_below_inset() {
        assert_eq!(viewport_rect(1000, 1000, 800, 430, 30), (200, 30, 400, 400));
    }
    #[test]
    fn layout_parses_size_and_offset() {
        assert_eq!(DesktopLayout::parse("3840x1080+1920+0"), Ok(dl(3840, 1080, 1920, 0)));
    }
    #[test]
    fn layout_offset_defaults_to_the_origin() {
        assert_eq!(DesktopLayout::parse("3840x1080"), Ok(dl(3840, 1080, 0, 0)));
    }
    #[test]
    fn layout_round_trips_through_its_text_form() {
        let layout = dl(3840, 1200, 0, 120);
        assert_eq!(DesktopLayout::parse(&layout.to_string()), Ok(layout));
    }
    #[test]
    fn malformed_layouts_are_rejected() {
        for spec in ["", "3840", "3840x", "0x1080", "3840x1080+5", "ax1080",
                     "99999999999x1080", "1x1+-1+0", "1x1+1+0+0"] {
            assert!(DesktopLayout::parse(spec).is_err(), "{spec:?}");
        }
    }
    #[test]
    fn layout_error_messages_match_python() {
        assert_eq!(DesktopLayout::parse("abc").unwrap_err(), "expected WIDTHxHEIGHT+X+Y, got 'abc'");
        assert_eq!(DesktopLayout::parse("0x5").unwrap_err(), "desktop size must be positive, got '0x5'");
    }
    #[test]
    fn left_screen_of_a_double_width_desktop_halves_x_only() {
        let layout = dl(3840, 1080, 0, 0);
        assert_eq!(layout.place((960, 540), 1920, 1080), (480, 540));
        assert_eq!(layout.place((0, 0), 1920, 1080), (0, 0));
    }
    #[test]
    fn right_screen_of_a_double_width_desktop_is_offset_into_the_right_half() {
        let layout = dl(3840, 1080, 1920, 0);
        assert_eq!(layout.place((0, 0), 1920, 1080), (960, 0));
        assert_eq!(layout.place((1919, 1079), 1920, 1080), (1919, 1079));
    }
    #[test]
    fn a_taller_neighbour_scales_y_as_well() {
        let layout = dl(3840, 1200, 0, 0);
        assert_eq!(layout.place((0, 1079), 1920, 1080), (0, (1079 * 1080 / 1200) as u16));
    }
    #[test]
    fn a_layout_matching_the_framebuffer_changes_nothing() {
        assert_eq!(dl(1920, 1080, 0, 0).place((1234, 567), 1920, 1080), (1234, 567));
    }
    #[test]
    fn place_guards_zero_sizes() {
        assert_eq!(dl(0, 0, 0, 0).place((5, 5), 100, 100), (0, 0));
        assert_eq!(dl(10, 10, 0, 0).place((5, 5), 0, 0), (0, 0));
    }
    #[test]
    fn a_single_screen_needs_no_correction() {
        assert_eq!(screen_layout(SINGLE, 1920, 1080), None);
    }
    #[test]
    fn left_of_two_assumes_a_matching_neighbour_on_the_right() {
        assert_eq!(screen_layout(LEFT, 1920, 1080), Some(dl(3840, 1080, 0, 0)));
    }
    #[test]
    fn right_of_two_assumes_a_matching_neighbour_on_the_left() {
        assert_eq!(screen_layout(RIGHT, 1920, 1080), Some(dl(3840, 1080, 1920, 0)));
    }
    #[test]
    fn an_exact_geometry_is_used_as_given() {
        assert_eq!(screen_layout("4480x1440+0+0", 1920, 1080), Some(dl(4480, 1440, 0, 0)));
    }
    #[test]
    fn screen_choices_are_normalised() {
        assert_eq!(parse_screen(" Left "), Ok(LEFT.to_string()));
        assert_eq!(parse_screen("4480x1440"), Ok("4480x1440+0+0".to_string()));
    }
    #[test]
    fn an_unknown_screen_choice_is_rejected() {
        assert!(parse_screen("middle").is_err());
    }
    #[test]
    fn the_screen_choices_cycle_single_left_right() {
        let got: Vec<_> = [SINGLE, LEFT, RIGHT].iter().map(|c| next_screen(c)).collect();
        assert_eq!(got, [LEFT, RIGHT, SINGLE]);
    }
    #[test]
    fn cycling_from_an_exact_geometry_starts_over_at_single() {
        assert_eq!(next_screen("4480x1440+0+0"), SINGLE);
    }
    #[test]
    fn screen_labels_are_lowercased() {
        assert_eq!(screen_label(LEFT), "left of 2");
        assert_eq!(screen_label(SINGLE), "single");
        assert_eq!(screen_label("4480x1440+0+0"), "4480x1440+0+0");
    }
}
