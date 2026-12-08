//! The remote screen, and the rectangles that change it.

use flate2::{Decompress, FlushDecompress};

use super::pixel::{Converter, PixelFormat};
use super::{ProtocolError, Rect};

/// The payload of one rectangle, already split off the wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RectBody {
    Raw(Vec<u8>),
    Zlib(Vec<u8>),
    CopyRect { src_x: u16, src_y: u16 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RectUpdate {
    pub rect: Rect,
    pub body: RectBody,
}

pub struct Framebuffer {
    width: u16,
    height: u16,
    format: PixelFormat,
    converter: Converter,
    pixels: Vec<u32>,
    has_data: bool,
    dirty: Vec<Rect>,
    inflater: Decompress,
    scratch: Vec<u8>,
}

impl Framebuffer {
    pub fn new(width: u16, height: u16, pf: PixelFormat) -> Framebuffer {
        Framebuffer {
            width,
            height,
            converter: Converter::new(&pf),
            format: pf,
            pixels: vec![0; usize::from(width) * usize::from(height)],
            has_data: false,
            dirty: Vec::new(),
            inflater: Decompress::new(true),
            scratch: Vec::new(),
        }
    }

    pub fn width(&self) -> u16 {
        self.width
    }

    pub fn height(&self) -> u16 {
        self.height
    }

    pub fn format(&self) -> &PixelFormat {
        &self.format
    }

    pub fn has_data(&self) -> bool {
        self.has_data
    }

    /// Row-major XRGB8888, stride = width.
    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    /// Everything on screen was encoded in the old format, so drop it.
    pub fn set_format(&mut self, pf: PixelFormat) {
        self.converter = Converter::new(&pf);
        self.format = pf;
        self.pixels.fill(0);
        self.has_data = false;
        self.dirty.clear();
        self.dirty.push(Rect { x: 0, y: 0, w: self.width, h: self.height });
    }

    pub fn take_dirty(&mut self) -> Vec<Rect> {
        std::mem::take(&mut self.dirty)
    }

    /// Apply rectangles in order, stopping at the first error. Rectangles
    /// already applied stay applied.
    pub fn apply(&mut self, updates: &[RectUpdate]) -> Result<(), ProtocolError> {
        for update in updates {
            self.apply_one(update)?;
        }
        Ok(())
    }

    fn in_bounds(&self, x: u16, y: u16, w: u16, h: u16) -> bool {
        u32::from(x) + u32::from(w) <= u32::from(self.width)
            && u32::from(y) + u32::from(h) <= u32::from(self.height)
    }

    fn apply_one(&mut self, update: &RectUpdate) -> Result<(), ProtocolError> {
        let r = update.rect;
        let empty = r.w == 0 || r.h == 0;
        match &update.body {
            RectBody::Raw(data) => {
                if empty {
                    return Ok(());
                }
                if !self.in_bounds(r.x, r.y, r.w, r.h) {
                    return Err(ProtocolError::RectOutOfBounds);
                }
                if data.len() != self.rect_bytes(r) {
                    return Err(ProtocolError::BadLength);
                }
                self.paint(r, data);
            }
            RectBody::Zlib(data) => {
                if !empty && !self.in_bounds(r.x, r.y, r.w, r.h) {
                    return Err(ProtocolError::RectOutOfBounds);
                }
                // The server's compressor consumed this rectangle, so the
                // inflater must see it even when nothing is painted.
                let expected = if empty { 0 } else { self.rect_bytes(r) };
                self.inflate(data, expected)?;
                if empty {
                    return Ok(());
                }
                let scratch = std::mem::take(&mut self.scratch);
                self.paint(r, &scratch);
                self.scratch = scratch;
            }
            RectBody::CopyRect { src_x, src_y } => {
                if empty {
                    return Ok(());
                }
                if !self.in_bounds(r.x, r.y, r.w, r.h) || !self.in_bounds(*src_x, *src_y, r.w, r.h) {
                    return Err(ProtocolError::RectOutOfBounds);
                }
                if !self.has_data {
                    // Nothing on screen to copy from yet; the server will resend.
                    return Ok(());
                }
                self.copy(r, *src_x, *src_y);
            }
        }
        self.dirty.push(r);
        Ok(())
    }

    fn rect_bytes(&self, r: Rect) -> usize {
        usize::from(r.w) * usize::from(r.h) * self.format.bytes_per_pixel()
    }

    /// Convert `data` (exactly `rect_bytes(r)` long) into the pixel rows.
    fn paint(&mut self, r: Rect, data: &[u8]) {
        let row_bytes = usize::from(r.w) * self.format.bytes_per_pixel();
        let stride = usize::from(self.width);
        for row in 0..usize::from(r.h) {
            let start = (usize::from(r.y) + row) * stride + usize::from(r.x);
            let dst = &mut self.pixels[start..start + usize::from(r.w)];
            self.converter.convert_row(&data[row * row_bytes..(row + 1) * row_bytes], dst);
        }
        self.has_data = true;
    }

    fn copy(&mut self, r: Rect, src_x: u16, src_y: u16) {
        let stride = usize::from(self.width);
        let w = usize::from(r.w);
        // Copy out first: source and destination often overlap.
        let mut tmp = Vec::with_capacity(w * usize::from(r.h));
        for row in 0..usize::from(r.h) {
            let start = (usize::from(src_y) + row) * stride + usize::from(src_x);
            tmp.extend_from_slice(&self.pixels[start..start + w]);
        }
        for row in 0..usize::from(r.h) {
            let start = (usize::from(r.y) + row) * stride + usize::from(r.x);
            self.pixels[start..start + w].copy_from_slice(&tmp[row * w..(row + 1) * w]);
        }
    }

    /// Inflate `input` into `self.scratch`, which must come out exactly
    /// `expected` bytes long.
    fn inflate(&mut self, input: &[u8], expected: usize) -> Result<(), ProtocolError> {
        self.scratch.clear();
        self.scratch.resize(expected, 0);
        let bad = |s: String| ProtocolError::BadZlib(s);
        let mut consumed = 0usize;
        let mut produced = 0usize;
        let mut spill = [0u8; 64];
        loop {
            let in_before = self.inflater.total_in();
            let out_before = self.inflater.total_out();
            let result = if produced < expected {
                self.inflater.decompress(
                    &input[consumed..],
                    &mut self.scratch[produced..],
                    FlushDecompress::Sync,
                )
            } else {
                // Output is full: drain the rest of the input (such as the
                // sync marker) so the stream stays in step with the server.
                self.inflater.decompress(&input[consumed..], &mut spill, FlushDecompress::Sync)
            };
            result.map_err(|e| bad(e.to_string()))?;
            let used = (self.inflater.total_in() - in_before) as usize;
            let made = (self.inflater.total_out() - out_before) as usize;
            consumed += used;
            if produced < expected {
                produced += made;
            } else if made > 0 {
                return Err(bad("more data than the rectangle holds".into()));
            }
            if consumed >= input.len() && (produced >= expected || made == 0) {
                break;
            }
            if used == 0 && made == 0 {
                break;
            }
        }
        if produced < expected {
            return Err(bad("rectangle data ended early".into()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compress, Compression, FlushCompress};

    const RED: u32 = 0x00ff_0000;
    const GREEN: u32 = 0x0000_ff00;
    const BLUE: u32 = 0x0000_00ff;
    const WHITE: u32 = 0x00ff_ffff;

    fn pf32() -> PixelFormat {
        PixelFormat::for_bits(32).unwrap()
    }

    fn rect(x: u16, y: u16, w: u16, h: u16) -> Rect {
        Rect { x, y, w, h }
    }

    /// Encode XRGB colours as 32bpp little-endian wire pixels.
    fn raw32(colours: &[u32]) -> Vec<u8> {
        colours.iter().flat_map(|c| c.to_le_bytes()).collect()
    }

    fn raw_update(r: Rect, colours: &[u32]) -> RectUpdate {
        RectUpdate { rect: r, body: RectBody::Raw(raw32(colours)) }
    }

    fn compress(c: &mut Compress, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len() + 64);
        c.compress_vec(data, &mut out, FlushCompress::Sync).unwrap();
        out
    }

    #[test]
    fn untouched_framebuffer_is_black_with_no_data() {
        let fb = Framebuffer::new(3, 2, pf32());
        assert_eq!(fb.pixels(), &[0; 6]);
        assert!(!fb.has_data());
        assert_eq!((fb.width(), fb.height()), (3, 2));
    }

    #[test]
    fn a_raw_rectangle_lands_in_the_buffer() {
        let mut fb = Framebuffer::new(2, 1, pf32());
        fb.apply(&[raw_update(rect(0, 0, 2, 1), &[RED, BLUE])]).unwrap();
        assert_eq!(fb.pixels(), &[RED, BLUE]);
        assert!(fb.has_data());
        assert_eq!(fb.take_dirty(), vec![rect(0, 0, 2, 1)]);
        assert!(fb.take_dirty().is_empty());
    }

    #[test]
    fn a_raw_rectangle_decodes_at_a_lower_depth() {
        let mut fb = Framebuffer::new(2, 1, PixelFormat::for_bits(16).unwrap());
        // RGB565: red = 0xf800, blue = 0x001f.
        let body = vec![0x00, 0xf8, 0x1f, 0x00];
        fb.apply(&[RectUpdate { rect: rect(0, 0, 2, 1), body: RectBody::Raw(body) }]).unwrap();
        assert_eq!(fb.pixels(), &[RED, BLUE]);
    }

    #[test]
    fn a_raw_rectangle_paints_at_its_offset() {
        let mut fb = Framebuffer::new(4, 3, pf32());
        fb.apply(&[raw_update(rect(1, 1, 2, 2), &[RED, GREEN, BLUE, WHITE])]).unwrap();
        #[rustfmt::skip]
        let expected = [
            0, 0, 0, 0,
            0, RED, GREEN, 0,
            0, BLUE, WHITE, 0,
        ];
        assert_eq!(fb.pixels(), &expected);
    }

    #[test]
    fn a_zlib_rectangle_is_inflated() {
        let mut fb = Framebuffer::new(2, 1, pf32());
        let mut c = Compress::new(Compression::default(), true);
        let payload = compress(&mut c, &raw32(&[RED, BLUE]));
        fb.apply(&[RectUpdate { rect: rect(0, 0, 2, 1), body: RectBody::Zlib(payload) }]).unwrap();
        assert_eq!(fb.pixels(), &[RED, BLUE]);
        assert!(fb.has_data());
    }

    #[test]
    fn zlib_stream_persists_across_rects() {
        let mut fb = Framebuffer::new(2, 2, pf32());
        let mut c = Compress::new(Compression::default(), true);
        let first = compress(&mut c, &raw32(&[RED, GREEN]));
        let second = compress(&mut c, &raw32(&[BLUE, WHITE]));
        fb.apply(&[
            RectUpdate { rect: rect(0, 0, 2, 1), body: RectBody::Zlib(first) },
            RectUpdate { rect: rect(0, 1, 2, 1), body: RectBody::Zlib(second) },
        ])
        .unwrap();
        assert_eq!(fb.pixels(), &[RED, GREEN, BLUE, WHITE]);
        assert_eq!(fb.take_dirty().len(), 2);
    }

    #[test]
    fn zlib_data_that_ends_early_is_an_error() {
        let mut fb = Framebuffer::new(2, 1, pf32());
        let mut c = Compress::new(Compression::default(), true);
        let payload = compress(&mut c, &raw32(&[RED]));
        let r = fb.apply(&[RectUpdate { rect: rect(0, 0, 2, 1), body: RectBody::Zlib(payload) }]);
        assert!(matches!(r, Err(ProtocolError::BadZlib(_))));
        assert!(!fb.has_data());
    }

    #[test]
    fn garbage_zlib_data_is_an_error() {
        let mut fb = Framebuffer::new(2, 1, pf32());
        let r = fb.apply(&[RectUpdate {
            rect: rect(0, 0, 2, 1),
            body: RectBody::Zlib(vec![0xde, 0xad, 0xbe, 0xef, 0x00, 0x11]),
        }]);
        assert!(matches!(r, Err(ProtocolError::BadZlib(_))));
    }

    #[test]
    fn zero_size_zlib_rect_still_feeds_the_inflater() {
        let mut fb = Framebuffer::new(2, 1, pf32());
        let mut c = Compress::new(Compression::default(), true);
        // The server compressed an empty rectangle (just a sync marker),
        // then a real one; the stream must stay in step.
        let empty = compress(&mut c, &[]);
        let real = compress(&mut c, &raw32(&[RED, BLUE]));
        fb.apply(&[
            RectUpdate { rect: rect(9, 9, 0, 5), body: RectBody::Zlib(empty) },
            RectUpdate { rect: rect(0, 0, 2, 1), body: RectBody::Zlib(real) },
        ])
        .unwrap();
        assert_eq!(fb.pixels(), &[RED, BLUE]);
        assert_eq!(fb.take_dirty(), vec![rect(0, 0, 2, 1)]);
    }

    #[test]
    fn a_copyrect_moves_pixels_already_on_screen() {
        let mut fb = Framebuffer::new(2, 2, pf32());
        fb.apply(&[
            raw_update(rect(0, 0, 2, 1), &[RED, BLUE]),
            RectUpdate { rect: rect(0, 1, 2, 1), body: RectBody::CopyRect { src_x: 0, src_y: 0 } },
        ])
        .unwrap();
        assert_eq!(fb.pixels(), &[RED, BLUE, RED, BLUE]);
        assert_eq!(fb.take_dirty(), vec![rect(0, 0, 2, 1), rect(0, 1, 2, 1)]);
    }

    #[test]
    fn copy_rect_overlapping_shift_right_by_one() {
        let mut fb = Framebuffer::new(4, 1, pf32());
        fb.apply(&[
            raw_update(rect(0, 0, 4, 1), &[RED, GREEN, BLUE, WHITE]),
            RectUpdate { rect: rect(1, 0, 3, 1), body: RectBody::CopyRect { src_x: 0, src_y: 0 } },
        ])
        .unwrap();
        assert_eq!(fb.pixels(), &[RED, RED, GREEN, BLUE]);
    }

    #[test]
    fn a_copyrect_before_any_pixels_arrive_is_ignored() {
        let mut fb = Framebuffer::new(2, 2, pf32());
        fb.apply(&[RectUpdate {
            rect: rect(0, 0, 2, 1),
            body: RectBody::CopyRect { src_x: 0, src_y: 1 },
        }])
        .unwrap();
        assert_eq!(fb.pixels(), &[0; 4]);
        assert!(!fb.has_data());
        assert!(fb.take_dirty().is_empty());
    }

    #[test]
    fn copyrect_with_source_outside_the_screen_is_an_error() {
        let mut fb = Framebuffer::new(4, 4, pf32());
        let r = fb.apply(&[RectUpdate {
            rect: rect(0, 0, 2, 2),
            body: RectBody::CopyRect { src_x: 3, src_y: 3 },
        }]);
        assert_eq!(r, Err(ProtocolError::RectOutOfBounds));
    }

    #[test]
    fn rect_partly_outside_is_an_error_not_a_panic() {
        let mut fb = Framebuffer::new(4, 4, pf32());
        let r = RectUpdate { rect: rect(3, 0, 2, 1), body: RectBody::Raw(vec![0; 8]) };
        assert!(matches!(fb.apply(&[r]), Err(ProtocolError::RectOutOfBounds)));
        assert!(!fb.has_data());
        assert!(fb.take_dirty().is_empty());
    }

    #[test]
    fn rect_with_u16_overflowing_extent_is_out_of_bounds() {
        let mut fb = Framebuffer::new(4, 4, pf32());
        let r = RectUpdate { rect: rect(65535, 0, 2, 1), body: RectBody::Raw(vec![0; 8]) };
        assert_eq!(fb.apply(&[r]), Err(ProtocolError::RectOutOfBounds));
    }

    #[test]
    fn out_of_bounds_zlib_rect_leaves_the_inflater_untouched() {
        let mut fb = Framebuffer::new(2, 1, pf32());
        let mut c = Compress::new(Compression::default(), true);
        let bad = compress(&mut c, &raw32(&[RED, RED, RED, RED]));
        let r = fb.apply(&[RectUpdate { rect: rect(0, 0, 4, 1), body: RectBody::Zlib(bad) }]);
        assert_eq!(r, Err(ProtocolError::RectOutOfBounds));
        assert_eq!(fb.inflater.total_in(), 0);
    }

    #[test]
    fn raw_body_of_the_wrong_length_is_an_error_not_a_panic() {
        let mut fb = Framebuffer::new(2, 1, pf32());
        let r = fb.apply(&[RectUpdate { rect: rect(0, 0, 2, 1), body: RectBody::Raw(vec![0; 7]) }]);
        assert_eq!(r, Err(ProtocolError::BadLength));
    }

    #[test]
    fn zero_size_rect_is_ignored() {
        let mut fb = Framebuffer::new(4, 4, pf32());
        // Even positioned outside the screen.
        let updates = [
            RectUpdate { rect: rect(0, 0, 0, 3), body: RectBody::Raw(vec![]) },
            RectUpdate { rect: rect(100, 100, 2, 0), body: RectBody::Raw(vec![]) },
            RectUpdate { rect: rect(100, 0, 0, 0), body: RectBody::CopyRect { src_x: 200, src_y: 0 } },
        ];
        assert_eq!(fb.apply(&updates), Ok(()));
        assert!(fb.take_dirty().is_empty());
        assert!(!fb.has_data());
    }

    #[test]
    fn apply_stops_at_the_first_error_and_keeps_earlier_rects() {
        let mut fb = Framebuffer::new(2, 1, pf32());
        let updates = [
            raw_update(rect(0, 0, 1, 1), &[RED]),
            RectUpdate { rect: rect(2, 0, 1, 1), body: RectBody::Raw(vec![0; 4]) },
            raw_update(rect(1, 0, 1, 1), &[BLUE]),
        ];
        assert_eq!(fb.apply(&updates), Err(ProtocolError::RectOutOfBounds));
        assert_eq!(fb.pixels(), &[RED, 0]);
        assert_eq!(fb.take_dirty(), vec![rect(0, 0, 1, 1)]);
    }

    #[test]
    fn set_format_drops_pixels_and_marks_all_dirty() {
        let mut fb = Framebuffer::new(2, 2, pf32());
        fb.apply(&[raw_update(rect(0, 0, 2, 2), &[RED; 4])]).unwrap();
        assert!(fb.has_data());
        fb.set_format(PixelFormat::for_bits(16).unwrap());
        assert!(!fb.has_data());
        assert_eq!(fb.pixels(), &[0; 4]);
        assert_eq!(fb.format().bits, 16);
        assert_eq!(fb.take_dirty(), vec![rect(0, 0, 2, 2)]);
    }

    #[test]
    fn after_switching_the_new_format_is_used_to_decode() {
        let mut fb = Framebuffer::new(2, 1, pf32());
        fb.apply(&[raw_update(rect(0, 0, 2, 1), &[RED, BLUE])]).unwrap();
        assert_eq!(fb.pixels()[0], RED);
        fb.set_format(PixelFormat::for_bits(16).unwrap());
        // RGB565 little-endian: blue 0x001f, red 0xf800.
        let body = vec![0x1f, 0x00, 0x00, 0xf8];
        fb.apply(&[RectUpdate { rect: rect(0, 0, 2, 1), body: RectBody::Raw(body) }]).unwrap();
        assert_eq!(fb.pixels(), &[BLUE, RED]);
    }

    #[test]
    fn error_messages_read_as_sentences() {
        assert_eq!(
            ProtocolError::RectOutOfBounds.to_string(),
            "server sent a rectangle outside the screen"
        );
        assert!(ProtocolError::UnknownEncoding(7).to_string().contains("encoding 7"));
    }
}
