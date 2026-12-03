//! The storage layer's errors: [`StorageError`] and a table's [`TableError`].

use thiserror::Error;

/// A failure of the storage layer: encoding, decoding, limits.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum StorageError {
    /// A value could not be encoded as deterministic CBOR.
    #[error("cannot encode value: {0}")]
    Encode(String),
    /// A stored value could not be decoded.
    #[error("cannot decode value: {0}")]
    Decode(String),
    /// NaN has no deterministic form and is refused.
    #[error("NaN is not allowed in stored values")]
    Nan,
    /// A key is longer than the host accepts (1,024 bytes; the SDK stops at 1,023).
    #[error("key is {len} bytes, over the {max} byte limit")]
    KeyTooLong {
        /// The offending length.
        len: usize,
        /// The host's limit.
        max: usize,
    },
    /// A find or count prefix names more parts than the index or count has fields.
    #[error("prefix has {given} parts, the index has {max} fields")]
    PrefixTooLong {
        /// Parts given.
        given: usize,
        /// Fields declared.
        max: usize,
    },
    /// A page cursor is not one this SDK produced.
    #[error("malformed cursor")]
    BadCursor,
    /// The host refused a search: no search fields on the table, or a bad query.
    #[error("search: {0}")]
    Search(String),
    /// A table has no index, unique constraint or count of this name.
    #[error("table has no `{0}`")]
    UnknownName(String),
    /// An update changed the record's key, which names the record.
    #[error("an update must not change the record key")]
    KeyChanged,
    /// An index entry points at a record that is gone: the index has drifted.
    #[error("index entry without a record")]
    Dangling,
    /// A list has no item with this id.
    #[error("list has no item `{0}`")]
    UnknownItem(String),
    /// A counter's stored value is negative or not an integer.
    #[error("counter `{0}` does not hold a non-negative integer")]
    BadCounter(String),
    /// A position past the end of a vector or text.
    #[error("index {index} is out of bounds for length {len}")]
    OutOfBounds {
        /// The position asked for.
        index: u64,
        /// The length at the time.
        len: u64,
    },
    /// A text has no character with this id.
    #[error("no character with id {0}")]
    UnknownId(u64),
    /// The host refused a write past one of the run's limits (WIT `put-checked`, 0.5.7):
    /// nothing was written. Every node answers the same for the same run. An app that answers
    /// `Ok` after it keeps the run's earlier writes, so pass it on (`?`) unless the method
    /// means to commit them; split the work over several calls.
    #[error("the run passed its {limit} limit: {attempted}, over {max}")]
    RunLimit {
        /// Which limit.
        limit: RunLimit,
        /// The limit: 10,000 writes or 1 MiB.
        max: u64,
        /// What the run would have reached: the write's number, or its bytes with it.
        attempted: u64,
    },
    /// One edit would pass a run's write limits (`MAX_RUN_WRITES`, `MAX_RUN_BYTES`), so it
    /// was refused before any write; split it over several calls.
    #[error(
        "the edit needs {writes} writes of {bytes} bytes, over a run's 10,000 writes or 1 MiB"
    )]
    EditTooLarge {
        /// The writes it would make.
        writes: usize,
        /// The bytes it would write, as the host counts them.
        bytes: usize,
    },
}

/// Which of a run's write limits a write passed ([`StorageError::RunLimit`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunLimit {
    /// 10,000 writes (`put`, `delete`, `add`) per run.
    Writes,
    /// 1 MiB written per run: keys, values, events, xcalls.
    Bytes,
}

impl RunLimit {
    /// The name in errors and in `AppError` `RunLimit`'s `limit` field.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Writes => "writes",
            Self::Bytes => "bytes",
        }
    }
}

impl core::fmt::Display for RunLimit {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A failure of a table operation.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum TableError {
    /// A unique index, or the record key (`index` = `"key"`), is already taken.
    #[error("duplicate on index `{index}`")]
    Duplicate {
        /// The unique constraint that clashed.
        index: String,
    },
    /// Anything below the table: encoding, limits, cursors.
    #[error(transparent)]
    Storage(#[from] StorageError),
}
