//! CodeDB storage core: content-addressed, append-only object store with
//! immutable fact segments and an atomically published manifest (snapshot).
#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod error;
pub mod hash;
pub mod object;

pub use error::StoreError;
pub use hash::Hash;
pub use object::ObjectStore;
