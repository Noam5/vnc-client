//! Icons drawn from primitives in a unit box with tiny-skia, antialiased at
//! the final size. Ported from `icons.py` and `launcher.py`.

use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, Path, PathBuilder,
    Pixmap, Point, Rect, SpreadMode, Stroke, Transform,
};

pub const DISCONNECT_RED: (u8, u8, u8) = (226, 110, 100);

type Rgb = (u8, u8, u8);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Icon {
    Fullscreen,
    Windowed,
    Keyboard,
    /// Colour depth in bits (32, 16 or anything else for the coarsest grid).
    Colours(u8),
    /// A screen choice: `single`, `left`, `right` or an exact geometry.
    Screen(String),
    Refresh,
    Paste,
    Disconnect,
    Launcher,
}

/// A transparent `size`-square pixmap with the icon on it.
pub fn render(icon: &Icon, size: u32, colour: Rgb) -> Pixmap {
    let mut pixmap = Pixmap::new(size.max(1), size.max(1)).expect("non-zero size");
    if *icon == Icon::Launcher {
        draw_launcher(&mut pixmap);
        return pixmap;
    }
    let mut pen = Pen { pixmap: &mut pixmap, colour, s: size.max(1) as f32 };
    match icon {
        Icon::Fullscreen => corners(&mut pen, false),
        Icon::Windowed => corners(&mut pen, true),
        Icon::Keyboard => keyboard(&mut pen),
        Icon::Colours(bits) => colours(&mut pen, *bits),
        Icon::Screen(choice) => screens(&mut pen, choice),
        Icon::Refresh => refresh(&mut pen),
        Icon::Paste => paste(&mut pen),
        Icon::Disconnect => disconnect(&mut pen),
        Icon::Launcher => unreachable!(),
    }
    pixmap
}

fn paint(c: Rgb) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(c.0, c.1, c.2, 255);
    p.anti_alias = true;
    p
}

fn rounded_rect(x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> Option<Path> {
    let r = r.min((x1 - x0) / 2.0).min((y1 - y0) / 2.0).max(0.0);
    if r <= 0.0 {
        return PathBuilder::from_rect(Rect::from_ltrb(x0, y0, x1, y1)?).into();
    }
    // Quarter circles as cubics.
    let k = 0.552_284_75 * r;
    let mut pb = PathBuilder::new();
    pb.move_to(x0 + r, y0);
    pb.line_to(x1 - r, y0);
    pb.cubic_to(x1 - r + k, y0, x1, y0 + r - k, x1, y0 + r);
    pb.line_to(x1, y1 - r);
    pb.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1);
    pb.line_to(x0 + r, y1);
    pb.cubic_to(x0 + r - k, y1, x0, y1 - r + k, x0, y1 - r);
    pb.line_to(x0, y0 + r);
    pb.cubic_to(x0, y0 + r - k, x0 + r - k, y0, x0 + r, y0);
    pb.close();
    pb.finish()
}

/// Draws in unit coordinates, (0, 0) top left to (1, 1) bottom right.
struct Pen<'a> {
    pixmap: &'a mut Pixmap,
    colour: Rgb,
    s: f32,
}

impl Pen<'_> {
    const STROKE: f32 = 0.1;

    fn fill(&mut self, path: &Path, colour: Rgb) {
        self.pixmap.fill_path(path, &paint(colour), FillRule::Winding, Transform::identity(), None);
    }

    fn stroke(&mut self, path: &Path, width: f32, cap: LineCap) {
        let stroke = Stroke { width: width * self.s, line_cap: cap, line_join: LineJoin::Round, ..Stroke::default() };
        self.pixmap
            .stroke_path(path, &paint(self.colour), &stroke, Transform::identity(), None);
    }

    fn box_(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, colour: Option<Rgb>, radius: f32) {
        let s = self.s;
        // Swatches snap to whole pixels so neighbours leave no antialiased seam.
        let snap = |v: f32| if colour.is_some() { (v * s).round() } else { v * s };
        if let Some(p) = rounded_rect(snap(x0), snap(y0), snap(x1), snap(y1), radius * s) {
            self.fill(&p, colour.unwrap_or(self.colour));
        }
    }

    /// A border drawn inside the rectangle, like pygame's `width` argument.
    fn outline(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32) {
        let h = Self::STROKE / 2.0;
        let s = self.s;
        if let Some(p) = rounded_rect((x0 + h) * s, (y0 + h) * s, (x1 - h) * s, (y1 - h) * s, (radius - h) * s) {
            self.stroke(&p, Self::STROKE, LineCap::Butt);
        }
    }

    fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) {
        let mut pb = PathBuilder::new();
        pb.move_to(x0 * self.s, y0 * self.s);
        pb.line_to(x1 * self.s, y1 * self.s);
        if let Some(p) = pb.finish() {
            self.stroke(&p, Self::STROKE, LineCap::Round);
        }
    }

    fn polygon(&mut self, points: &[(f32, f32)]) {
        let mut pb = PathBuilder::new();
        for (i, &(x, y)) in points.iter().enumerate() {
            if i == 0 {
                pb.move_to(x * self.s, y * self.s);
            } else {
                pb.line_to(x * self.s, y * self.s);
            }
        }
        pb.close();
        if let Some(p) = pb.finish() {
            self.fill(&p, self.colour);
        }
    }

    /// A round-capped arc, counter-clockwise from start to end, 0 degrees = east.
    fn arc(&mut self, cx: f32, cy: f32, r: f32, start_deg: f32, end_deg: f32) {
        let steps = (((end_deg - start_deg).abs() / 360.0 * 2.0 * std::f32::consts::PI * r * self.s)
            .ceil() as usize)
            .max(8);
        let mut pb = PathBuilder::new();
        for i in 0..=steps {
            let a = (start_deg + (end_deg - start_deg) * i as f32 / steps as f32).to_radians();
            let (x, y) = ((cx + r * a.cos()) * self.s, (cy - r * a.sin()) * self.s);
            if i == 0 {
                pb.move_to(x, y);
            } else {
                pb.line_to(x, y);
            }
        }
        if let Some(p) = pb.finish() {
            self.stroke(&p, Self::STROKE, LineCap::Round);
        }
    }
}

/// Four L-shaped brackets, at the corners or pulled in towards the centre.
fn corners(pen: &mut Pen, inward: bool) {
    let (lo, hi, arm, w) = (0.1f32, 0.9f32, 0.3f32, Pen::STROKE);
    for sx in [0, 1] {
        for sy in [0, 1] {
            let (ex, ey, dx, dy) = if inward {
                (
                    if sx == 0 { 0.36 } else { 0.64 },
                    if sy == 0 { 0.36 } else { 0.64 },
                    if sx == 0 { -1.0 } else { 1.0 },
                    if sy == 0 { -1.0 } else { 1.0 },
                )
            } else {
                (
                    if sx == 0 { lo } else { hi },
                    if sy == 0 { lo } else { hi },
                    if sx == 0 { 1.0 } else { -1.0 },
                    if sy == 0 { 1.0 } else { -1.0 },
                )
            };
            let reach = if inward { 0.24 } else { arm };
            let (x_end, y_end) = (ex + dx * reach, ey + dy * reach);
            pen.box_(ex.min(x_end) - w / 2.0, ey - w / 2.0, ex.max(x_end) + w / 2.0, ey + w / 2.0, None, 0.0);
            pen.box_(ex - w / 2.0, ey.min(y_end) - w / 2.0, ex + w / 2.0, ey.max(y_end) + w / 2.0, None, 0.0);
        }
    }
}

fn keyboard(pen: &mut Pen) {
    pen.outline(0.02, 0.16, 0.98, 0.84, 0.1);
    let key = 0.13;
    for y in [0.29, 0.47] {
        for x in [0.17, 0.36, 0.55, 0.74] {
            pen.box_(x, y, x + 0.1, y + key, None, 0.0);
        }
    }
    pen.box_(0.28, 0.65, 0.72, 0.65 + 0.1, None, 0.0);
}

/// Python's `colorsys.hsv_to_rgb`.
fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (f32, f32, f32) {
    let i = (h * 6.0).floor();
    let f = h * 6.0 - i;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    match (i as i32).rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    }
}

fn colours(pen: &mut Pen, bits: u8) {
    let cells: u32 = match bits {
        32 => 4,
        16 => 3,
        _ => 2,
    };
    let (lo, hi) = (0.08f32, 0.92f32);
    let step = (hi - lo) / cells as f32;
    for row in 0..cells {
        for col in 0..cells {
            let hue = (row * cells + col) as f32 / (cells * cells) as f32;
            let (r, g, b) = hsv_to_rgb(hue, 0.6, 0.92);
            let (x, y) = (lo + col as f32 * step, lo + row as f32 * step);
            let c = ((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8);
            pen.box_(x, y, x + step, y + step, Some(c), 0.0);
        }
    }
    pen.outline(lo, lo, hi, hi, 0.0);
}

fn monitor(pen: &mut Pen, x0: f32, x1: f32, streamed: bool) {
    pen.outline(x0, 0.12, x1, 0.68, 0.05);
    if streamed {
        pen.box_(x0, 0.12, x1, 0.68, None, 0.05);
    }
    let mid = (x0 + x1) / 2.0;
    pen.box_(mid - 0.05, 0.68, mid + 0.05, 0.82, None, 0.0);
    pen.box_(mid - 0.16, 0.8, mid + 0.16, 0.9, None, 0.0);
}

fn screens(pen: &mut Pen, choice: &str) {
    if choice == "single" {
        monitor(pen, 0.06, 0.94, false);
        return;
    }
    monitor(pen, 0.0, 0.46, choice == "left");
    monitor(pen, 0.54, 1.0, choice == "right");
}

fn paste(pen: &mut Pen) {
    pen.outline(0.16, 0.12, 0.84, 0.96, 0.08);
    pen.box_(0.34, 0.02, 0.66, 0.24, None, 0.05);
    for y in [0.46f32, 0.62, 0.78] {
        pen.box_(0.32, y - 0.04, if y < 0.7 { 0.68 } else { 0.56 }, y + 0.04, None, 0.0);
    }
}

fn refresh(pen: &mut Pen) {
    // A ring with a gap at the top right and an arrowhead pointing into it.
    let (cx, cy, r, end) = (0.5f32, 0.5f32, 0.36f32, 330.0f32);
    pen.arc(cx, cy, r, 60.0, end);
    let a = end.to_radians();
    let (x, y) = (cx + r * a.cos(), cy - r * a.sin());
    let (dx, dy) = (-a.sin(), -a.cos());
    let head = 0.17;
    pen.polygon(&[
        (x + dx * head, y + dy * head),
        (x - dy * head, y + dx * head),
        (x + dy * head, y - dx * head),
    ]);
}

fn disconnect(pen: &mut Pen) {
    // The power symbol: a ring broken at the top, with a bar through the gap.
    pen.arc(0.5, 0.55, 0.37, 120.0, 420.0);
    pen.line(0.5, 0.06, 0.5, 0.48);
}

// --- launcher ----------------------------------------------------------------

const CANVAS: u32 = 1024;
const BEZEL: Rgb = (27, 30, 38);
const BEZEL_EDGE: Rgb = (58, 63, 76);
const SCREEN_TOP: Rgb = (66, 138, 224);
const SCREEN_BOTTOM: Rgb = (30, 86, 160);
const CURSOR: Rgb = (240, 244, 250);
const CURSOR_EDGE: Rgb = (18, 22, 30);

const BODY: (i32, i32, i32, i32) = (56, 88, 968, 712);
const SCREEN: (i32, i32, i32, i32) = (112, 144, 912, 656);
const NECK: (i32, i32, i32, i32) = (448, 700, 576, 840);
const BASE: (i32, i32, i32, i32) = (312, 836, 712, 904);
const CURSOR_TIP: (f32, f32) = (600.0, 300.0);
const CURSOR_HEIGHT: f32 = 300.0;
const CURSOR_SHAPE: [(f32, f32); 7] = [
    (0.00, 0.00),
    (0.00, 1.00),
    (0.27, 0.73),
    (0.45, 1.20),
    (0.62, 1.13),
    (0.45, 0.66),
    (0.78, 0.66),
];

fn cursor_polygon() -> Vec<(f32, f32)> {
    CURSOR_SHAPE
        .iter()
        .map(|&(x, y)| (CURSOR_TIP.0 + x * CURSOR_HEIGHT, CURSOR_TIP.1 + y * CURSOR_HEIGHT))
        .collect()
}

fn draw_launcher(pixmap: &mut Pixmap) {
    let k = pixmap.width() as f32 / CANVAS as f32;
    let t = Transform::from_scale(k, k);
    let rr = |b: (i32, i32, i32, i32), r: f32| {
        rounded_rect(b.0 as f32, b.1 as f32, b.2 as f32, b.3 as f32, r).expect("valid rect")
    };
    let fill = |pm: &mut Pixmap, p: &Path, c: Rgb| pm.fill_path(p, &paint(c), FillRule::Winding, t, None);
    // Stand first, so the monitor body covers where the neck meets it.
    fill(pixmap, &rr(NECK, 0.0), BEZEL);
    fill(pixmap, &rr(BASE, 30.0), BEZEL);
    let body = rr(BODY, 80.0);
    fill(pixmap, &body, BEZEL);
    let edge = Stroke { width: 10.0, ..Stroke::default() };
    pixmap.stroke_path(&body, &paint(BEZEL_EDGE), &edge, t, None);

    let mut screen = Paint::default();
    screen.anti_alias = true;
    screen.shader = LinearGradient::new(
        Point::from_xy(0.0, SCREEN.1 as f32),
        Point::from_xy(0.0, SCREEN.3 as f32),
        vec![
            GradientStop::new(0.0, Color::from_rgba8(SCREEN_TOP.0, SCREEN_TOP.1, SCREEN_TOP.2, 255)),
            GradientStop::new(1.0, Color::from_rgba8(SCREEN_BOTTOM.0, SCREEN_BOTTOM.1, SCREEN_BOTTOM.2, 255)),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    )
    .expect("gradient");
    pixmap.fill_path(&rr(SCREEN, 40.0), &screen, FillRule::Winding, t, None);

    let mut pb = PathBuilder::new();
    for (i, (x, y)) in cursor_polygon().into_iter().enumerate() {
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    pb.close();
    let cursor = pb.finish().expect("cursor path");
    fill(pixmap, &cursor, CURSOR);
    let outline = Stroke { width: 14.0, line_join: LineJoin::Round, ..Stroke::default() };
    pixmap.stroke_path(&cursor, &paint(CURSOR_EDGE), &outline, t, None);
}

fn hex(c: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2)
}

/// The launcher artwork as a scalable icon, identical to `launcher.icon_svg()`.
pub fn launcher_svg() -> String {
    let points = cursor_polygon()
        .iter()
        .map(|(x, y)| format!("{:.0},{:.0}", x, y))
        .collect::<Vec<_>>()
        .join(" ");
    let (nx, ny, nw, nh) = (NECK.0, NECK.1, NECK.2 - NECK.0, NECK.3 - NECK.1);
    let (bx, by, bw, bh) = (BASE.0, BASE.1, BASE.2 - BASE.0, BASE.3 - BASE.1);
    let (ox, oy, ow, oh) = (BODY.0, BODY.1, BODY.2 - BODY.0, BODY.3 - BODY.1);
    let (sx, sy, sw, sh) = (SCREEN.0, SCREEN.1, SCREEN.2 - SCREEN.0, SCREEN.3 - SCREEN.1);
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {CANVAS} {CANVAS}">
  <defs>
    <linearGradient id="screen" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0" stop-color="{top}"/>
      <stop offset="1" stop-color="{bottom}"/>
    </linearGradient>
  </defs>
  <rect x="{nx}" y="{ny}" width="{nw}"
        height="{nh}" fill="{bezel}"/>
  <rect x="{bx}" y="{by}" width="{bw}"
        height="{bh}" rx="30" fill="{bezel}"/>
  <rect x="{ox}" y="{oy}" width="{ow}"
        height="{oh}" rx="80" fill="{bezel}"
        stroke="{edge}" stroke-width="10"/>
  <rect x="{sx}" y="{sy}" width="{sw}"
        height="{sh}" rx="40" fill="url(#screen)"/>
  <polygon points="{points}" fill="{cursor}" stroke="{cursor_edge}"
           stroke-width="14" stroke-linejoin="round"/>
</svg>
"##,
        top = hex(SCREEN_TOP),
        bottom = hex(SCREEN_BOTTOM),
        bezel = hex(BEZEL),
        edge = hex(BEZEL_EDGE),
        cursor = hex(CURSOR),
        cursor_edge = hex(CURSOR_EDGE),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_icons() -> Vec<Icon> {
        let mut v = vec![
            Icon::Fullscreen,
            Icon::Windowed,
            Icon::Keyboard,
            Icon::Refresh,
            Icon::Paste,
            Icon::Disconnect,
            Icon::Launcher,
        ];
        v.extend([32u8, 16, 8].map(Icon::Colours));
        v.extend(["single", "left", "right", "4480x1440+0+0"].map(|s| Icon::Screen(s.to_string())));
        v
    }

    fn alpha(p: &tiny_skia::Pixmap, x: u32, y: u32) -> u8 {
        p.pixel(x, y).unwrap().alpha()
    }

    #[test]
    fn each_icon_renders_something() {
        for icon in all_icons() {
            for size in [16, 20, 512] {
                let p = render(&icon, size, (255, 255, 255));
                assert_eq!((p.width(), p.height()), (size, size));
                assert!(p.pixels().iter().any(|px| px.alpha() > 0), "{icon:?} blank at {size}");
            }
        }
    }

    #[test]
    fn icons_leave_their_background_transparent() {
        let p = render(&Icon::Fullscreen, 16, (255, 255, 255));
        assert_eq!(alpha(&p, 8, 8), 0, "the centre of the brackets is empty");
    }

    #[test]
    fn the_depths_draw_differently() {
        let d = |b| render(&Icon::Colours(b), 16, (0, 0, 0)).data().to_vec();
        assert_ne!(d(32), d(8));
        assert_ne!(d(32), d(16));
        assert_ne!(d(16), d(8));
    }

    #[test]
    fn colour_argument_tints_the_icon() {
        let a = render(&Icon::Paste, 32, (255, 0, 0));
        let b = render(&Icon::Paste, 32, (0, 0, 255));
        assert_ne!(a.data(), b.data());
    }

    #[test]
    fn streamed_screen_is_filled() {
        // The monitor interior is solid for the streamed side only.
        let left = render(&Icon::Screen("left".into()), 64, (255, 255, 255));
        let right = render(&Icon::Screen("right".into()), 64, (255, 255, 255));
        assert_eq!(alpha(&left, 14, 25), 255);
        assert_eq!(alpha(&right, 14, 25), 0);
        assert_eq!(alpha(&right, 50, 25), 255);
    }

    #[test]
    fn launcher_svg_is_well_formed_enough() {
        let svg = launcher_svg();
        assert!(svg.contains("<svg") && svg.contains("</svg>"));
        let mut depth = 0i32;
        for c in svg.chars() {
            match c {
                '<' => depth += 1,
                '>' => depth -= 1,
                _ => {}
            }
            assert!((0..=1).contains(&depth), "unbalanced angle brackets");
        }
        assert_eq!(depth, 0);
        assert!(svg.contains(r#"points="600,300 600,600"#));
    }

    #[test]
    fn disconnect_red_matches_python() {
        assert_eq!(DISCONNECT_RED, (226, 110, 100));
    }
}
