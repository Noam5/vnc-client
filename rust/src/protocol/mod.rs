//! RFB protocol pieces.

pub mod framebuffer;
pub mod messages;
pub mod parser;
pub mod pipeline;
pub mod pixel;

/// A rectangle in framebuffer coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

/// Something the server sent that this client cannot accept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProtocolError {
    RectOutOfBounds,
    BadLength,
    BadZlib(String),
    TooLarge(&'static str),
    UnknownEncoding(i32),
    UnknownMessage(u8),
}

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProtocolError::RectOutOfBounds => write!(f, "server sent a rectangle outside the screen"),
            ProtocolError::BadLength => {
                write!(f, "server sent a rectangle whose data does not match its size")
            }
            ProtocolError::BadZlib(s) => write!(f, "corrupt zlib data from the server: {s}"),
            ProtocolError::TooLarge(what) => write!(f, "server sent an oversized {what}"),
            ProtocolError::UnknownEncoding(e) => {
                write!(f, "server sent framebuffer encoding {e}, which this client cannot decode")
            }
            ProtocolError::UnknownMessage(t) => {
                write!(f, "server sent message type {t}, which this client does not understand")
            }
        }
    }
}

impl std::error::Error for ProtocolError {}
