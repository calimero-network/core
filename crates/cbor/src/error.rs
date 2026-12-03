//! Why a value was not encoded or decoded.

use std::fmt::Display;

use crate::MAX_DEPTH;

/// Why a value was not encoded or decoded.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A NaN, which has no one encoding: never stored.
    #[error("NaN cannot be stored")]
    Nan,
    /// Input that is not the CBOR expected there, `offset` bytes into it.
    #[error("CBOR at byte {offset}: {msg}")]
    Syntax { offset: usize, msg: String },
    /// Arrays, maps or tags nested past [`MAX_DEPTH`].
    #[error("CBOR nested deeper than {MAX_DEPTH}")]
    TooDeep,
    /// What a value's own `Serialize` or `Deserialize` refused.
    #[error("{0}")]
    Custom(String),
}

impl serde::ser::Error for Error {
    fn custom<T: Display>(msg: T) -> Self {
        Self::Custom(msg.to_string())
    }
}

impl serde::de::Error for Error {
    fn custom<T: Display>(msg: T) -> Self {
        Self::Custom(msg.to_string())
    }
}
