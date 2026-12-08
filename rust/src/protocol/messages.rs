//! Client-to-server RFB message encoders.

/// Encodings requested from the server, in preference order.
pub const ENCODINGS: [i32; 3] = [6, 1, 0];

pub fn key_event(keysym: u32, down: bool) -> [u8; 8] {
    let k = keysym.to_be_bytes();
    [4, down as u8, 0, 0, k[0], k[1], k[2], k[3]]
}

pub fn pointer_event(mask: u8, x: u16, y: u16) -> [u8; 6] {
    let (x, y) = (x.to_be_bytes(), y.to_be_bytes());
    [5, mask, x[0], x[1], y[0], y[1]]
}

pub fn set_encodings(encodings: &[i32]) -> Vec<u8> {
    let mut out = vec![2, 0];
    out.extend_from_slice(&(encodings.len() as u16).to_be_bytes());
    for e in encodings {
        out.extend_from_slice(&e.to_be_bytes());
    }
    out
}

pub fn update_request(incremental: bool, w: u16, h: u16) -> [u8; 10] {
    let (w, h) = (w.to_be_bytes(), h.to_be_bytes());
    [3, incremental as u8, 0, 0, 0, 0, w[0], w[1], h[0], h[1]]
}

/// SetPixelFormat: type 0, three padding bytes, then the 16-byte format.
pub fn set_pixel_format(pf: &crate::protocol::pixel::PixelFormat) -> [u8; 20] {
    let mut out = [0u8; 20];
    out[4..].copy_from_slice(&pf.to_bytes());
    out
}

/// Latin-1 text; characters above U+00FF become `?`.
pub fn client_cut_text(text: &str) -> Vec<u8> {
    let payload: Vec<u8> = text
        .chars()
        .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
        .collect();
    let mut out = vec![6, 0, 0, 0];
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(&payload);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test] fn set_pixel_format_message() {
        use crate::protocol::pixel::PixelFormat;
        assert_eq!(&set_pixel_format(&PixelFormat::for_bits(16).unwrap())[..4], &[0, 0, 0, 0]);
    }
    #[test] fn key_event_bytes() { assert_eq!(key_event(0xff0d, true), [4, 1, 0, 0, 0, 0, 0xff, 0x0d]); }
    #[test] fn pointer_event_bytes() { assert_eq!(pointer_event(0b101, 300, 2), [5, 5, 1, 44, 0, 2]); }
    #[test] fn update_request_bytes() { assert_eq!(update_request(true, 1920, 1080), [3, 1, 0, 0, 0, 0, 7, 128, 4, 56]); }
    #[test] fn set_encodings_bytes() { assert_eq!(set_encodings(&ENCODINGS), [2, 0, 0, 3, 0,0,0,6, 0,0,0,1, 0,0,0,0]); }
    #[test] fn cut_text_is_latin1_with_replacement() {
        assert_eq!(client_cut_text("é€"), [6, 0,0,0, 0,0,0,2, 0xe9, b'?']);
    }
}
