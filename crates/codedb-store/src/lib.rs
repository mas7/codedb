//! CodeDB storage core: content-addressed, append-only object store with
//! immutable fact segments and an atomically published manifest (snapshot).
#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod commit;
pub mod error;
pub mod fact;
pub mod gc;
pub mod hash;
pub mod manifest;
pub mod object;
pub mod segment;
pub mod snapshot;

pub use commit::{begin_commit, publish, put_index_bytes, put_segment_bytes, read_current, Commit};
pub use error::StoreError;
pub use fact::{FactKind, RawFact};
pub use gc::{gc, GcStats};
pub use hash::Hash;
pub use manifest::{IndexRef, Manifest, SegmentRef, SourceMeta};
pub use object::ObjectStore;
pub use snapshot::Snapshot;
