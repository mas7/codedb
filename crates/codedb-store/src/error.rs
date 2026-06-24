//! Error type for the storage core.
use std::path::PathBuf;

/// Errors returned by the storage core.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// An I/O operation failed.
    #[error("io error at {path:?}: {source}")]
    Io {
        /// Path involved, if known.
        path: PathBuf,
        /// Underlying error.
        source: std::io::Error,
    },
    /// Stored bytes did not match their expected content hash.
    #[error("integrity error: expected {expected}, got {actual}")]
    Integrity {
        /// Expected hash (hex).
        expected: String,
        /// Actual hash (hex).
        actual: String,
    },
    /// A serialized structure could not be decoded.
    #[error("decode error: {0}")]
    Decode(String),
    /// A referenced object/segment/manifest was not found.
    #[error("not found: {0}")]
    NotFound(String),
}
