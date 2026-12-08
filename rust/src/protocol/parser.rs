//! Incremental parser for server-to-client messages (RFC 6143 7.6).
//!
//! Bytes are pushed in as they arrive; `next_message` returns a message only
//! once all of it is buffered. The Python client awaited each read with
//! asyncio timeouts (`poll`, `read_unless`); that machinery has no equivalent
//! here, because an incomplete message simply yields `Ok(None)` and consumes
//! nothing.

use super::framebuffer::{RectBody, RectUpdate};
use super::{ProtocolError, Rect};

pub const MAX_LENGTH: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerMessage {
    FramebufferUpdate(Vec<RectUpdate>),
    SetColourMap,
    Bell,
    CutText(String),
}

pub struct Parser {
    bpp: usize,
    buf: Vec<u8>,
    pos: usize,
    /// Progress of the measuring pass through the update at `pos`, relative
    /// to `pos`, so compaction does not invalidate it.
    resume: Resume,
}

/// Where measuring an in-progress FramebufferUpdate stopped: byte offset after
/// the last fully measured rectangle, and how many rectangles that is.
#[derive(Clone, Copy, Default)]
struct Resume {
    at: usize,
    done: u16,
}

impl Parser {
    pub fn new(bytes_per_pixel: usize) -> Parser {
        Parser { bpp: bytes_per_pixel, buf: Vec::new(), pos: 0, resume: Resume::default() }
    }
    pub fn set_bytes_per_pixel(&mut self, n: usize) {
        self.bpp = n;
        self.resume = Resume::default();
    }
    pub fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }
    /// Returns the next complete message, or `Ok(None)` if more bytes are
    /// needed (nothing is consumed in that case). After an `Err` the
    /// connection is over; later calls repeat the error or return `Ok(None)`.
    pub fn next_message(&mut self) -> Result<Option<ServerMessage>, ProtocolError> {
        // Pass 1 only measures, so a message that is still arriving costs no
        // copying. Pass 2 builds the message, copying each body exactly once.
        let avail = &self.buf[self.pos..];
        // The measuring pass resumes after the last rectangle it finished, so
        // total work per update is linear in its size, not quadratic.
        let measured = parse(avail, self.bpp, false, &mut self.resume);
        let len = match measured {
            Ok(Some((_, n))) => n,
            Ok(None) => return Ok(None),
            Err(e) => {
                self.resume = Resume::default();
                return Err(e);
            }
        };
        self.resume = Resume::default();
        let (msg, _) = parse(avail, self.bpp, true, &mut Resume::default())?
            .expect("measured message is complete");
        self.pos += len;
        if self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        } else if self.pos > self.buf.len() / 2 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        Ok(Some(msg))
    }
}

struct Cursor<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n)?;
        let s = self.data.get(self.at..end)?;
        self.at = end;
        Some(s)
    }
    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
}

/// Parses one message from the start of `data`. `Ok(None)` means incomplete.
/// With `build` false no bodies are copied and the message is a placeholder.
fn parse(
    data: &[u8],
    bpp: usize,
    build: bool,
    resume: &mut Resume,
) -> Result<Option<(ServerMessage, usize)>, ProtocolError> {
    let mut c = Cursor { data, at: 0 };
    macro_rules! need {
        ($e:expr) => {
            match $e {
                Some(v) => v,
                None => return Ok(None),
            }
        };
    }
    let kind = need!(c.take(1))[0];
    let msg = match kind {
        0 => {
            need!(c.take(1));
            let count = need!(c.u16());
            let mut rects = Vec::new();
            if resume.at > 0 {
                c.at = resume.at;
            }
            for _ in resume.done..count {
                let x = need!(c.u16());
                let y = need!(c.u16());
                let w = need!(c.u16());
                let h = need!(c.u16());
                let enc = need!(c.u32()) as i32;
                let body = match enc {
                    0 => {
                        let n = u64::from(w) * u64::from(h) * bpp as u64;
                        if n > MAX_LENGTH as u64 {
                            return Err(ProtocolError::TooLarge("raw rectangle"));
                        }
                        let b = need!(c.take(n as usize));
                        RectBody::Raw(if build { b.to_vec() } else { Vec::new() })
                    }
                    1 => {
                        let src_x = need!(c.u16());
                        let src_y = need!(c.u16());
                        RectBody::CopyRect { src_x, src_y }
                    }
                    6 => {
                        let n = need!(c.u32()) as usize;
                        if n > MAX_LENGTH {
                            return Err(ProtocolError::TooLarge("zlib rectangle"));
                        }
                        let b = need!(c.take(n));
                        RectBody::Zlib(if build { b.to_vec() } else { Vec::new() })
                    }
                    e => return Err(ProtocolError::UnknownEncoding(e)),
                };
                if build {
                    rects.push(RectUpdate { rect: Rect { x, y, w, h }, body });
                }
                resume.at = c.at;
                resume.done += 1;
            }
            ServerMessage::FramebufferUpdate(rects)
        }
        1 => {
            need!(c.take(1));
            need!(c.u16());
            let count = usize::from(need!(c.u16()));
            need!(c.take(count * 6));
            ServerMessage::SetColourMap
        }
        2 => ServerMessage::Bell,
        3 => {
            need!(c.take(3));
            let n = need!(c.u32()) as usize;
            if n > MAX_LENGTH {
                return Err(ProtocolError::TooLarge("cut text"));
            }
            let b = need!(c.take(n));
            ServerMessage::CutText(b.iter().map(|&b| char::from(b)).collect())
        }
        k => return Err(ProtocolError::UnknownMessage(k)),
    };
    Ok(Some((msg, c.at)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn framebuffer_update(rectangles: u16) -> Vec<u8> {
        let mut v = vec![0, 0];
        v.extend(rectangles.to_be_bytes());
        v
    }
    fn bell() -> Vec<u8> {
        vec![2]
    }
    fn cut_text(text: &[u8]) -> Vec<u8> {
        let mut v = vec![3, 0, 0, 0];
        v.extend((text.len() as u32).to_be_bytes());
        v.extend(text);
        v
    }
    fn colour_map(count: u16) -> Vec<u8> {
        let mut v = vec![1, 0, 0, 0];
        v.extend(count.to_be_bytes());
        v.extend(vec![0; 6 * usize::from(count)]);
        v
    }
    fn header(x: u16, y: u16, w: u16, h: u16, enc: i32) -> Vec<u8> {
        let mut v = Vec::new();
        for n in [x, y, w, h] {
            v.extend(n.to_be_bytes());
        }
        v.extend(enc.to_be_bytes());
        v
    }
    fn raw_rect(x: u16, y: u16, w: u16, h: u16, bpp: usize) -> Vec<u8> {
        let mut v = header(x, y, w, h, 0);
        v.extend((0..usize::from(w) * usize::from(h) * bpp).map(|i| i as u8));
        v
    }
    fn drain(p: &mut Parser) -> Vec<ServerMessage> {
        let mut out = Vec::new();
        while let Some(m) = p.next_message().unwrap() {
            out.push(m);
        }
        out
    }
    fn one(data: &[u8]) -> Result<Option<ServerMessage>, ProtocolError> {
        let mut p = Parser::new(4);
        p.push(data);
        p.next_message()
    }

    #[test]
    fn a_framebuffer_update_reads_each_rectangle() {
        let mut d = framebuffer_update(3);
        for i in 0..3 {
            d.extend(raw_rect(i, 0, 1, 1, 4));
        }
        match one(&d).unwrap() {
            Some(ServerMessage::FramebufferUpdate(r)) => assert_eq!(r.len(), 3),
            m => panic!("{m:?}"),
        }
    }

    #[test]
    fn an_empty_framebuffer_update_is_valid() {
        assert_eq!(one(&framebuffer_update(0)).unwrap(), Some(ServerMessage::FramebufferUpdate(vec![])));
    }

    #[test]
    fn a_bell_has_no_payload() {
        assert_eq!(one(&bell()).unwrap(), Some(ServerMessage::Bell));
    }

    #[test]
    fn cut_text_is_captured() {
        assert_eq!(
            one(&cut_text(b"from the remote")).unwrap(),
            Some(ServerMessage::CutText("from the remote".into()))
        );
    }

    #[test]
    fn cut_text_is_latin1() {
        assert_eq!(one(&cut_text(&[b'h', 0xe9])).unwrap(), Some(ServerMessage::CutText("h\u{e9}".into())));
    }

    #[test]
    fn a_colour_map_is_skipped_over() {
        let mut p = Parser::new(4);
        p.push(&colour_map(4));
        p.push(&bell());
        assert_eq!(p.next_message().unwrap(), Some(ServerMessage::SetColourMap));
        assert_eq!(p.next_message().unwrap(), Some(ServerMessage::Bell));
        assert_eq!(p.next_message().unwrap(), None);
    }

    #[test]
    fn the_stream_survives_a_message_between_updates() {
        for between in [bell(), cut_text(b"hello"), colour_map(2)] {
            let mut d = framebuffer_update(1);
            d.extend(raw_rect(0, 0, 1, 1, 4));
            d.extend(&between);
            d.extend(framebuffer_update(2));
            d.extend(raw_rect(0, 0, 1, 1, 4));
            d.extend(raw_rect(0, 0, 1, 1, 4));
            let mut p = Parser::new(4);
            p.push(&d);
            let msgs = drain(&mut p);
            assert_eq!(msgs.len(), 3);
            assert!(matches!(&msgs[0], ServerMessage::FramebufferUpdate(r) if r.len() == 1));
            assert!(matches!(&msgs[2], ServerMessage::FramebufferUpdate(r) if r.len() == 2));
        }
    }

    #[test]
    fn an_unknown_message_type_is_named_in_the_error() {
        let e = one(&[9]).unwrap_err();
        assert_eq!(e, ProtocolError::UnknownMessage(9));
        assert!(e.to_string().contains('9'));
    }

    #[test]
    fn an_unknown_encoding_is_an_error() {
        let mut d = framebuffer_update(1);
        d.extend(header(0, 0, 1, 1, 5));
        assert_eq!(one(&d).unwrap_err(), ProtocolError::UnknownEncoding(5));
    }

    #[test]
    fn bell_does_not_swallow_following_bytes() {
        let mut d = bell();
        d.extend(framebuffer_update(1));
        d.extend(raw_rect(0, 0, 1, 1, 4));
        let mut p = Parser::new(4);
        p.push(&d);
        let msgs = drain(&mut p);
        assert_eq!(msgs[0], ServerMessage::Bell);
        assert!(matches!(&msgs[1], ServerMessage::FramebufferUpdate(r) if r.len() == 1));
        assert_eq!(msgs.len(), 2);
    }

    #[test]
    fn huge_cut_text_length_is_rejected() {
        let mut p = Parser::new(4);
        p.push(&[3, 0, 0, 0, 0x7f, 0xff, 0xff, 0xff]);
        assert!(matches!(p.next_message(), Err(ProtocolError::TooLarge(_))));
    }

    #[test]
    fn huge_zlib_length_is_rejected() {
        let mut d = framebuffer_update(1);
        d.extend(header(0, 0, 1, 1, 6));
        d.extend([0x7f, 0xff, 0xff, 0xff]);
        let mut p = Parser::new(4);
        p.push(&d);
        assert!(matches!(p.next_message(), Err(ProtocolError::TooLarge(_))));
    }

    #[test]
    fn huge_raw_rectangle_is_rejected_without_overflow() {
        let mut d = framebuffer_update(1);
        d.extend(header(0, 0, 65535, 65535, 0));
        let mut p = Parser::new(4);
        p.push(&d);
        assert!(matches!(p.next_message(), Err(ProtocolError::TooLarge(_))));
    }

    #[test]
    fn rectangle_bodies_are_split_per_encoding() {
        let mut d = framebuffer_update(3);
        d.extend(raw_rect(1, 2, 2, 2, 4));
        d.extend(header(3, 4, 5, 6, 1));
        d.extend([0, 7, 0, 8]);
        d.extend(header(0, 0, 1, 1, 6));
        d.extend([0, 0, 0, 3, 9, 8, 7]);
        let Some(ServerMessage::FramebufferUpdate(r)) = one(&d).unwrap() else { panic!() };
        assert_eq!(r[0].rect, Rect { x: 1, y: 2, w: 2, h: 2 });
        assert_eq!(r[0].body, RectBody::Raw((0..16).collect()));
        assert_eq!(r[1].body, RectBody::CopyRect { src_x: 7, src_y: 8 });
        assert_eq!(r[2].body, RectBody::Zlib(vec![9, 8, 7]));
    }

    #[test]
    fn bytes_per_pixel_change_applies_to_later_rectangles() {
        let mut p = Parser::new(4);
        p.set_bytes_per_pixel(2);
        let mut d = framebuffer_update(1);
        d.extend(raw_rect(0, 0, 2, 1, 2));
        p.push(&d);
        assert!(matches!(p.next_message().unwrap(), Some(ServerMessage::FramebufferUpdate(_))));
    }

    #[test]
    fn every_split_point_gives_the_same_messages() {
        let mut stream = framebuffer_update(2);
        stream.extend(raw_rect(0, 0, 2, 2, 4));
        stream.extend(header(1, 1, 1, 1, 1));
        stream.extend([0, 0, 0, 0]);
        stream.extend(bell());
        stream.extend(cut_text(&[b'h', 0xe9]));
        stream.extend(colour_map(2));

        let mut whole = Parser::new(4);
        whole.push(&stream);
        let expected = drain(&mut whole);
        assert_eq!(expected.len(), 4);

        for i in 0..=stream.len() {
            let mut p = Parser::new(4);
            p.push(&stream[..i]);
            let mut got = drain(&mut p);
            p.push(&stream[i..]);
            got.extend(drain(&mut p));
            assert_eq!(got, expected, "split at {i}");
        }
    }

    #[test]
    fn errors_do_not_panic_on_later_calls() {
        let mut p = Parser::new(4);
        p.push(&[9, 9]);
        assert!(p.next_message().is_err());
        let _ = p.next_message();
    }

    #[test]
    fn many_small_rectangles_in_small_chunks_match_the_whole() {
        let mut stream = framebuffer_update(8000);
        for i in 0..8000u16 {
            stream.extend(raw_rect(i % 100, i / 100, 2, 2, 4));
        }
        stream.extend(bell());
        let mut whole = Parser::new(4);
        whole.push(&stream);
        let expected = drain(&mut whole);
        assert_eq!(expected.len(), 2);
        let mut p = Parser::new(4);
        let mut got = Vec::new();
        for chunk in stream.chunks(8192) {
            p.push(chunk);
            got.extend(drain(&mut p));
        }
        assert_eq!(got, expected);
    }

    #[test]
    fn the_resume_point_survives_compaction() {
        let mut stream = Vec::new();
        for n in 1..=4u16 {
            stream.extend(framebuffer_update(n));
            for i in 0..n {
                stream.extend(raw_rect(i, 0, 3, 3, 4));
            }
            stream.extend(bell());
        }
        let mut whole = Parser::new(4);
        whole.push(&stream);
        let expected = drain(&mut whole);
        // Feed in pieces that end mid-update after several messages were
        // consumed (which triggers compaction), polling after each piece.
        for size in [3, 7, 50, 101] {
            let mut p = Parser::new(4);
            let mut got = Vec::new();
            for chunk in stream.chunks(size) {
                p.push(chunk);
                got.extend(drain(&mut p));
            }
            assert_eq!(got, expected, "chunk size {size}");
        }
    }

    #[test]
    fn changing_bytes_per_pixel_mid_update_resets_the_resume_point() {
        let mut p = Parser::new(4);
        let mut d = framebuffer_update(2);
        d.extend(raw_rect(0, 0, 1, 1, 4));
        p.push(&d);
        assert_eq!(p.next_message().unwrap(), None);
        p.set_bytes_per_pixel(2);
        let tail = raw_rect(0, 0, 1, 1, 2);
        p.push(&tail);
        // Must behave exactly like a parser that had bpp 2 from the start.
        let mut fresh = Parser::new(2);
        fresh.push(&d);
        fresh.push(&tail);
        assert_eq!(p.next_message(), fresh.next_message());
    }
}
