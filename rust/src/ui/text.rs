//! Text rendering with the bundled DejaVu faces.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

/// The bundled typefaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Face {
    Regular,
    Bold,
    Mono,
}

fn parsed(face: Face) -> &'static fontdue::Font {
    static REGULAR: OnceLock<fontdue::Font> = OnceLock::new();
    static BOLD: OnceLock<fontdue::Font> = OnceLock::new();
    static MONO: OnceLock<fontdue::Font> = OnceLock::new();
    let (cell, bytes): (&OnceLock<fontdue::Font>, &[u8]) = match face {
        Face::Regular => (&REGULAR, include_bytes!("../../assets/DejaVuSans.ttf")),
        Face::Bold => (&BOLD, include_bytes!("../../assets/DejaVuSans-Bold.ttf")),
        Face::Mono => (&MONO, include_bytes!("../../assets/DejaVuSansMono.ttf")),
    };
    cell.get_or_init(|| {
        fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default())
            .expect("bundled font parses")
    })
}

struct Glyph {
    advance: f32,
    xmin: i32,
    ymin: i32,
    width: usize,
    height: usize,
    coverage: Vec<u8>,
}

/// The widest text [`Font::render`] draws, in pixels; the rest is clipped.
/// Far wider than any window, and small enough that the buffer size cannot
/// overflow whatever a server puts in a string.
pub const MAX_RENDER_WIDTH: u32 = 16_384;

/// A face at a pixel size, with a cache of rasterised glyphs.
pub struct Font {
    font: &'static fontdue::Font,
    size: f32,
    ascent: f32,
    line_height: u32,
    cache: RefCell<HashMap<char, std::rc::Rc<Glyph>>>,
}

impl Font {
    pub fn new(face: Face, size_px: f32) -> Font {
        let font = parsed(face);
        let lm = font
            .horizontal_line_metrics(size_px)
            .expect("bundled fonts have horizontal metrics");
        Font {
            font,
            size: size_px,
            ascent: lm.ascent.round(),
            line_height: (lm.ascent - lm.descent).ceil() as u32,
            cache: RefCell::new(HashMap::new()),
        }
    }

    fn glyph(&self, c: char) -> std::rc::Rc<Glyph> {
        self.cache
            .borrow_mut()
            .entry(c)
            .or_insert_with(|| {
                let (m, coverage) = self.font.rasterize(c, self.size);
                std::rc::Rc::new(Glyph {
                    advance: m.advance_width,
                    xmin: m.xmin,
                    ymin: m.ymin,
                    width: m.width,
                    height: m.height,
                    coverage,
                })
            })
            .clone()
    }

    /// Identifies the face and size, for caches of rendered text. The faces
    /// are `'static`, so their address is a stable identity.
    pub(crate) fn cache_key(&self) -> (usize, u32) {
        (std::ptr::from_ref(self.font) as usize, self.size.to_bits())
    }

    /// Width (sum of advances) and line height, as pygame's `size()` reports.
    /// A width past `u32::MAX` saturates (float to integer `as` does).
    pub fn measure(&self, s: &str) -> (u32, u32) {
        let w: f32 = s.chars().map(|c| self.glyph(c).advance).sum();
        (w.ceil() as u32, self.line_height)
    }

    /// RGBA with `colour` in RGB and glyph coverage in alpha; the baseline is
    /// at the ascent. Text wider than [`MAX_RENDER_WIDTH`] is clipped to it.
    pub fn render(&self, s: &str, colour: (u8, u8, u8)) -> (u32, u32, Vec<u8>) {
        let (w, h) = self.measure(s);
        let w = w.min(MAX_RENDER_WIDTH);
        let Some(size) = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4)) else {
            return (0, 0, Vec::new());
        };
        let mut buf = vec![0u8; size];
        let mut pen = 0.0f32;
        for c in s.chars() {
            if pen >= w as f32 {
                break; // everything further is clipped
            }
            let g = self.glyph(c);
            let x0 = (pen + g.xmin as f32).round() as i32;
            let y0 = self.ascent as i32 - g.ymin - g.height as i32;
            for gy in 0..g.height {
                for gx in 0..g.width {
                    let (x, y) = (x0 + gx as i32, y0 + gy as i32);
                    if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
                        continue;
                    }
                    let cov = g.coverage[gy * g.width + gx];
                    let i = (y as usize * w as usize + x as usize) * 4;
                    buf[i] = colour.0;
                    buf[i + 1] = colour.1;
                    buf[i + 2] = colour.2;
                    buf[i + 3] = buf[i + 3].max(cov);
                }
            }
            pen += g.advance;
        }
        (w, h, buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measure_connect_is_toolbar_sized() {
        let f = Font::new(Face::Regular, 13.0);
        let (w, h) = f.measure("Connect");
        assert!(w > 0);
        assert!((10..=20).contains(&h), "height {h}");
    }

    #[test]
    fn empty_string_renders_without_panicking() {
        let f = Font::new(Face::Regular, 13.0);
        let (w, _h, buf) = f.render("", (255, 255, 255));
        assert!(w <= 1);
        assert_eq!(buf.len() as u32 % 4, 0);
        assert_eq!(f.measure("").0, 0);
    }

    #[test]
    fn render_has_colour_and_coverage() {
        let f = Font::new(Face::Bold, 15.0);
        let (w, h, buf) = f.render("Hi", (10, 20, 30));
        assert_eq!(buf.len() as u32, w * h * 4);
        assert!(buf.chunks(4).any(|p| p[3] > 0));
        assert!(buf.chunks(4).filter(|p| p[3] > 0).all(|p| p[..3] == [10, 20, 30]));
    }

    #[test]
    fn text_too_wide_for_a_buffer_is_clipped_not_overflowed() {
        // 400px glyphs: 20 000 of them are wider than w * h * 4 fits in u32.
        let f = Font::new(Face::Mono, 400.0);
        let text = "M".repeat(20_000);
        let (w, h) = f.measure(&text);
        assert!(u64::from(w) * u64::from(h) * 4 > u64::from(u32::MAX), "{w}x{h}");
        let (w, h, buf) = f.render(&text, (1, 2, 3));
        assert!(w < 100_000, "not clipped: {w}");
        assert_eq!(buf.len(), w as usize * h as usize * 4);
        assert!(buf.chunks(4).any(|p| p[3] > 0));
    }

    #[test]
    fn wider_text_measures_wider_and_mono_is_fixed_pitch() {
        let f = Font::new(Face::Regular, 15.0);
        assert!(f.measure("Connect to").0 > f.measure("Connect").0);
        let m = Font::new(Face::Mono, 13.0);
        assert_eq!(m.measure("iiii").0, m.measure("MMMM").0);
    }
}
