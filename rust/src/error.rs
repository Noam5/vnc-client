//! The client's error type: everything that can end a connection attempt or
//! a session. Display gives a short technical line; the sentences shown to a
//! person are built from the variant elsewhere.

use crate::protocol::pipeline::PipelineError;
use crate::protocol::ProtocolError;

#[derive(Debug)]
pub enum ClientError {
    /// The server rejected the password, with its reason if it gave one.
    AuthRejected(Option<String>),
    /// Nothing is listening at the address.
    Refused,
    Timeout(String),
    /// The server's TLS certificate is not trusted.
    TlsTrust(String),
    /// The server wants something this client will not or cannot do.
    Unsupported(String),
    /// The peer did not open with an RFB version line.
    NotVnc,
    /// The server demands VNC authentication and no password was given.
    PasswordRequired,
    Protocol(ProtocolError),
    Pipeline(PipelineError),
    /// The server hung up in the middle of the conversation.
    ConnectionClosed,
    Io(std::io::Error),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::AuthRejected(Some(reason)) => write!(f, "authentication failed: {reason}"),
            ClientError::AuthRejected(None) => write!(f, "authentication failed"),
            ClientError::Refused => write!(f, "connection refused"),
            ClientError::Timeout(what) => write!(f, "timed out: {what}"),
            ClientError::TlsTrust(what) => write!(f, "{what}"),
            ClientError::Unsupported(what) => write!(f, "{what}"),
            ClientError::NotVnc => write!(f, "not a VNC server"),
            ClientError::PasswordRequired => write!(f, "server requires password"),
            ClientError::Protocol(e) => write!(f, "{e}"),
            ClientError::Pipeline(e) => write!(f, "{e}"),
            ClientError::ConnectionClosed => write!(f, "the server closed the connection"),
            ClientError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ClientError::Protocol(e) => Some(e),
            ClientError::Pipeline(e) => Some(e),
            ClientError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for ClientError {
    /// A read that runs out of bytes means the server hung up.
    fn from(e: std::io::Error) -> ClientError {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            ClientError::ConnectionClosed
        } else {
            ClientError::Io(e)
        }
    }
}

impl From<ProtocolError> for ClientError {
    fn from(e: ProtocolError) -> ClientError {
        ClientError::Protocol(e)
    }
}

impl From<PipelineError> for ClientError {
    fn from(e: PipelineError) -> ClientError {
        ClientError::Pipeline(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Error, ErrorKind};

    #[test]
    fn an_unexpected_eof_is_a_closed_connection() {
        let e: ClientError = Error::from(ErrorKind::UnexpectedEof).into();
        assert!(matches!(e, ClientError::ConnectionClosed), "{e:?}");
    }

    #[test]
    fn other_io_errors_stay_io() {
        let e: ClientError = Error::from(ErrorKind::BrokenPipe).into();
        assert!(matches!(e, ClientError::Io(_)), "{e:?}");
    }

    #[test]
    fn protocol_and_pipeline_errors_convert_and_keep_their_message() {
        let e: ClientError = ProtocolError::TooLarge("desktop name").into();
        assert!(matches!(e, ClientError::Protocol(ProtocolError::TooLarge("desktop name"))));
        assert_eq!(e.to_string(), "server sent an oversized desktop name");
        let e: ClientError = PipelineError::FirstFrameTimeout.into();
        assert!(e.to_string().contains("no framebuffer update within 15s"));
    }

    #[test]
    fn messages_are_one_line() {
        let all = [
            ClientError::AuthRejected(Some("bad".into())),
            ClientError::AuthRejected(None),
            ClientError::Refused,
            ClientError::Timeout("no answer".into()),
            ClientError::TlsTrust("certificate declined".into()),
            ClientError::Unsupported("TLS is not available".into()),
            ClientError::NotVnc,
            ClientError::PasswordRequired,
            ClientError::ConnectionClosed,
        ];
        for e in all {
            let text = e.to_string();
            assert!(!text.is_empty() && !text.contains('\n'), "{e:?}: {text:?}");
        }
        assert_eq!(ClientError::AuthRejected(Some("bad".into())).to_string(), "authentication failed: bad");
    }
}
