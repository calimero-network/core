//! How a client reaches a method: the one place that tells a plain call from a byte-body call,
//! and a plain view from one that answers a stream.

use super::{Kind, Method};

/// The request a client makes for a method, and what comes back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wire {
    /// A call, JSON in and out.
    Call,
    /// A view, JSON in and out.
    View,
    /// A call that takes its bytes as the request body.
    CallBody,
    /// A view whose answer is a stream, verified as it arrives.
    ViewStream,
    /// A public view whose answer is a stream, read from the public route.
    PublicRead,
}

impl Wire {
    /// Whether the request or the answer is bytes rather than JSON.
    #[must_use]
    pub fn moves_bytes(self) -> bool {
        !matches!(self, Self::Call | Self::View)
    }
}

impl Wire {
    /// What a generated method's doc says of how it moves bytes; `None` for JSON.
    #[must_use]
    pub fn note(self) -> Option<&'static str> {
        match self {
            Self::Call | Self::View => None,
            Self::CallBody => Some("the bytes are the request's body"),
            Self::ViewStream => Some("answers a stream, verified as it arrives"),
            Self::PublicRead => {
                Some("answers a stream read from the public route, whole and unverified")
            }
        }
    }
}

impl Method {
    /// How a client sends this method.
    #[must_use]
    pub fn wire(&self) -> Wire {
        if self.kind == Kind::Call && self.accepts_body && !self.confirm {
            Wire::CallBody
        } else if self.runs_as_view() && self.answers_stream {
            if self.public_view {
                Wire::PublicRead
            } else {
                Wire::ViewStream
            }
        } else if self.runs_as_view() {
            Wire::View
        } else {
            Wire::Call
        }
    }
}
