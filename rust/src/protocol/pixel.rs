//! Pixel formats: what we ask the server for, and how we decode it.

/// The depths offered in the interface, full colour first as the default.
pub const DEPTHS: [u8; 3] = [32, 16, 8];

/// A true-colour, little-endian pixel layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelFormat {
    pub bits: u8,
    pub depth: u8,
    pub red_max: u16,
    pub green_max: u16,
    pub blue_max: u16,
    pub red_shift: u8,
    pub green_shift: u8,
    pub blue_shift: u8,
}

impl PixelFormat {
    pub fn for_bits(bits: u8) -> Result<PixelFormat, String> {
        let (depth, red_max, green_max, blue_max, red_shift, green_shift, blue_shift) = match bits {
            32 => (24, 255, 255, 255, 16, 8, 0), // BGRA in memory, little-endian
            16 => (16, 31, 63, 31, 11, 5, 0),    // RGB565
            8 => (8, 7, 7, 3, 0, 3, 6),          // BGR233
            _ => return Err(format!("unsupported colour depth {bits}; choose 8, 16, 32")),
        };
        Ok(PixelFormat { bits, depth, red_max, green_max, blue_max, red_shift, green_shift, blue_shift })
    }

    pub fn bytes_per_pixel(&self) -> usize {
        usize::from(self.bits / 8)
    }

    /// The 16-byte PIXEL_FORMAT structure (RFC 6143 7.4): little-endian,
    /// true-colour.
    pub fn to_bytes(&self) -> [u8; 16] {
        let (r, g, b) = (self.red_max.to_be_bytes(), self.green_max.to_be_bytes(), self.blue_max.to_be_bytes());
        [
            self.bits, self.depth, 0, 1, r[0], r[1], g[0], g[1], b[0], b[1],
            self.red_shift, self.green_shift, self.blue_shift, 0, 0, 0,
        ]
    }

    /// Scale a raw pixel value to XRGB8888. Scaling by 255/max keeps the
    /// endpoints exact, so white stays white at every depth.
    fn to_xrgb(&self, v: u32) -> u32 {
        let ch = |shift: u8, max: u16| ((v >> shift) & u32::from(max)) * 255 / u32::from(max);
        ch(self.red_shift, self.red_max) << 16
            | ch(self.green_shift, self.green_max) << 8
            | ch(self.blue_shift, self.blue_max)
    }
}

/// Converts rows of wire pixels to XRGB8888 (`0x00RRGGBB`).
pub struct Converter {
    bytes_per_pixel: usize,
    /// Lookup table for 16bpp and 8bpp; empty for 32bpp.
    table: Vec<u32>,
}

impl Converter {
    pub fn new(pf: &PixelFormat) -> Converter {
        let table = match pf.bits {
            32 => Vec::new(),
            bits => (0..1u32 << bits).map(|v| pf.to_xrgb(v)).collect(),
        };
        Converter { bytes_per_pixel: pf.bytes_per_pixel(), table }
    }

    /// Convert exactly `dst.len()` pixels from `src`, which must hold
    /// `dst.len() * bytes_per_pixel` bytes.
    pub fn convert_row(&self, src: &[u8], dst: &mut [u32]) {
        debug_assert_eq!(src.len(), dst.len() * self.bytes_per_pixel);
        match self.bytes_per_pixel {
            4 => {
                for (d, s) in dst.iter_mut().zip(src.chunks_exact(4)) {
                    *d = u32::from_le_bytes([s[0], s[1], s[2], s[3]]) & 0x00ff_ffff;
                }
            }
            2 => {
                for (d, s) in dst.iter_mut().zip(src.chunks_exact(2)) {
                    *d = self.table[usize::from(u16::from_le_bytes([s[0], s[1]]))];
                }
            }
            _ => {
                for (d, &s) in dst.iter_mut().zip(src) {
                    *d = self.table[usize::from(s)];
                }
            }
        }
    }
}

/// The next depth when cycling through the offered choices.
pub fn next_depth(bits: u8) -> u8 {
    match DEPTHS.iter().position(|&d| d == bits) {
        Some(i) => DEPTHS[(i + 1) % DEPTHS.len()],
        None => DEPTHS[0],
    }
}

pub fn depth_label(bits: u8) -> &'static str {
    match bits {
        32 => "Full colour",
        16 => "16-bit",
        _ => "256 colours",
    }
}

pub fn depth_short(bits: u8) -> &'static str {
    match bits {
        32 => "full",
        16 => "16",
        _ => "256",
    }
}

pub fn mode_name(bits: u8) -> &'static str {
    match bits {
        32 => "32bpp BGRA",
        16 => "16bpp RGB565",
        _ => "8bpp BGR233",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLACK: (u32, u32, u32) = (0, 0, 0);
    const WHITE: (u32, u32, u32) = (255, 255, 255);
    const RED: (u32, u32, u32) = (255, 0, 0);
    const GREEN: (u32, u32, u32) = (0, 255, 0);
    const BLUE: (u32, u32, u32) = (0, 0, 255);

    /// Wire bytes (little-endian) for a row of colours in the format's own
    /// layout. Rounds when narrowing a channel, as a real server does.
    fn encode(fmt: &PixelFormat, colours: &[(u32, u32, u32)]) -> Vec<u8> {
        let narrow = |v: u32, max: u16| (v * u32::from(max) + 127) / 255;
        let mut out = Vec::new();
        for &(r, g, b) in colours {
            let v = (narrow(r, fmt.red_max) << fmt.red_shift)
                | (narrow(g, fmt.green_max) << fmt.green_shift)
                | (narrow(b, fmt.blue_max) << fmt.blue_shift);
            out.extend_from_slice(&v.to_le_bytes()[..fmt.bytes_per_pixel()]);
        }
        out
    }

    fn decode(fmt: &PixelFormat, colours: &[(u32, u32, u32)]) -> Vec<(u32, u32, u32)> {
        let mut out = vec![0u32; colours.len()];
        Converter::new(fmt).convert_row(&encode(fmt, colours), &mut out);
        out.iter().map(|v| (v >> 16 & 255, v >> 8 & 255, v & 255)).collect()
    }

    #[test]
    fn the_format_message_is_sixteen_bytes() {
        // Length is the array type; check each depth builds.
        for bits in DEPTHS {
            assert_eq!(PixelFormat::for_bits(bits).unwrap().to_bytes().len(), 16);
        }
    }

    #[test]
    fn the_message_declares_true_colour_and_little_endian() {
        for bits in DEPTHS {
            let data = PixelFormat::for_bits(bits).unwrap().to_bytes();
            assert_eq!(data[0], bits, "bits-per-pixel");
            assert_eq!(data[2], 0, "big-endian flag");
            assert_eq!(data[3], 1, "true-colour flag");
        }
    }

    #[test]
    fn thirty_two_bit_is_eight_bits_per_channel() {
        let fmt = PixelFormat::for_bits(32).unwrap();
        assert_eq!((fmt.red_max, fmt.green_max, fmt.blue_max), (255, 255, 255));
        assert_eq!(fmt.bytes_per_pixel(), 4);
    }

    #[test]
    fn sixteen_bit_is_rgb565() {
        let fmt = PixelFormat::for_bits(16).unwrap();
        assert_eq!((fmt.red_max, fmt.green_max, fmt.blue_max), (31, 63, 31));
        assert_eq!(fmt.bytes_per_pixel(), 2);
    }

    #[test]
    fn eight_bit_is_bgr233() {
        let fmt = PixelFormat::for_bits(8).unwrap();
        assert_eq!((fmt.red_max, fmt.green_max, fmt.blue_max), (7, 7, 3));
        assert_eq!(fmt.bytes_per_pixel(), 1);
    }

    #[test]
    fn an_unsupported_depth_is_refused() {
        let err = PixelFormat::for_bits(24).unwrap_err();
        assert_eq!(err, "unsupported colour depth 24; choose 8, 16, 32");
    }

    #[test]
    fn black_and_white_survive_every_depth() {
        for bits in DEPTHS {
            let fmt = PixelFormat::for_bits(bits).unwrap();
            // Python also checked alpha == 255; there is no alpha channel now.
            assert_eq!(decode(&fmt, &[BLACK, WHITE]), vec![BLACK, WHITE], "{bits}");
        }
    }

    #[test]
    fn the_primaries_stay_in_their_own_channels() {
        for bits in DEPTHS {
            let fmt = PixelFormat::for_bits(bits).unwrap();
            assert_eq!(decode(&fmt, &[RED, GREEN, BLUE]), vec![RED, GREEN, BLUE], "{bits}");
        }
    }

    #[test]
    fn thirty_two_bit_is_lossless() {
        let fmt = PixelFormat::for_bits(32).unwrap();
        let colours = [(17, 99, 213), (200, 5, 60)];
        assert_eq!(decode(&fmt, &colours), colours.to_vec());
    }

    #[test]
    fn lower_depths_are_lossy_but_close() {
        let colours = [(17u32, 99u32, 213u32), (200, 5, 60)];
        for (bits, tolerance) in [(16u8, 10i32), (8, 48)] {
            let fmt = PixelFormat::for_bits(bits).unwrap();
            let out = decode(&fmt, &colours);
            for (got, want) in out.iter().zip(colours) {
                for (g, w) in [(got.0, want.0), (got.1, want.1), (got.2, want.2)] {
                    let delta = (g as i32 - w as i32).abs();
                    assert!(delta <= tolerance, "{bits} {want:?} {delta}");
                }
            }
        }
    }

    // Not ported: the_alpha_channel_is_always_opaque (output has no alpha; the
    // top byte being zero is asserted below), the_output_shape_follows_the_
    // rectangle (numpy shape/dtype; convert_row fills a flat u32 slice) and
    // the_expected_byte_count_is_reported (size_for does not exist in Rust).
    #[test]
    fn the_top_byte_is_always_zero() {
        for bits in DEPTHS {
            let fmt = PixelFormat::for_bits(bits).unwrap();
            let src = vec![0xffu8; 4 * fmt.bytes_per_pixel()];
            let mut out = [1u32; 4];
            Converter::new(&fmt).convert_row(&src, &mut out);
            assert!(out.iter().all(|v| v >> 24 == 0), "{bits}");
        }
    }

    #[test]
    fn the_offered_depths_are_the_ones_we_can_decode() {
        for bits in DEPTHS {
            PixelFormat::for_bits(bits).unwrap();
        }
        assert_eq!(DEPTHS[0], 32, "full colour first, as the default");
    }

    #[test]
    fn every_depth_has_labels_for_the_interface() {
        for bits in DEPTHS {
            assert!(!depth_label(bits).is_empty() && !depth_short(bits).is_empty());
            assert!(!mode_name(bits).is_empty());
        }
        assert_eq!(
            (depth_label(32), depth_label(16), depth_label(8)),
            ("Full colour", "16-bit", "256 colours")
        );
        assert_eq!((depth_short(32), depth_short(16), depth_short(8)), ("full", "16", "256"));
        assert_eq!(
            (mode_name(32), mode_name(16), mode_name(8)),
            ("32bpp BGRA", "16bpp RGB565", "8bpp BGR233")
        );
    }

    #[test]
    fn cycling_visits_every_depth_and_returns_to_the_start() {
        let (mut seen, mut bits) = (Vec::new(), DEPTHS[0]);
        for _ in 0..DEPTHS.len() {
            seen.push(bits);
            bits = next_depth(bits);
        }
        assert_eq!(seen, DEPTHS.to_vec());
        assert_eq!(bits, DEPTHS[0]);
    }

    #[test]
    fn cycling_from_an_unknown_depth_lands_somewhere_sane() {
        assert!(DEPTHS.contains(&next_depth(24)));
    }

    #[test]
    fn white_stays_white_at_every_depth() {
        for bits in DEPTHS {
            let pf = PixelFormat::for_bits(bits).unwrap();
            let white = vec![0xffu8; pf.bytes_per_pixel()];
            let mut out = [0u32; 1];
            Converter::new(&pf).convert_row(&white, &mut out);
            assert_eq!(out[0], 0x00ff_ffff, "{bits}");
        }
    }

    #[test]
    fn rgb565_pure_red() {
        let pf = PixelFormat::for_bits(16).unwrap();
        let mut out = [0u32; 1];
        Converter::new(&pf).convert_row(&[0x00, 0xF8], &mut out);
        assert_eq!(out[0], 0x00ff_0000);
    }

    #[test]
    fn pixel_format_bytes_32() {
        assert_eq!(
            PixelFormat::for_bits(32).unwrap().to_bytes(),
            [32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0]
        );
    }

    #[test]
    fn next_depth_cycles() {
        assert_eq!((next_depth(32), next_depth(16), next_depth(8), next_depth(24)), (16, 8, 32, 32));
    }
}
