//! CodeDB storage core: content-addressed, append-only object store with
//! immutable fact segments and an atomically published manifest (snapshot).
#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod error;
pub mod fact;
pub mod hash;
pub mod manifest;
pub mod object;
pub mod segment;

pub use error::StoreError;
pub use fact::{FactKind, RawFact};
pub use hash::Hash;
pub use manifest::{IndexRef, Manifest, SegmentRef, SourceMeta};
pub use object::ObjectStore;
