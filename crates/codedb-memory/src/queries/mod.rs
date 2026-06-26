//! Phase-03 code-native query functions.
//!
//! All queries operate on a [`crate::view::MemoryView`] — a read substrate
//! loaded once from the store.  There is no SQL surface; access is exclusively
//! via the functions registered in [`registry`].
//!
//! # Query index
//!
//! | Function | Module | Description |
//! |---|---|---|
//! | `lineage` | [`lineage`] | Supersession chain, newest→oldest, with reason freshness. |
//! | `changed_by` | [`changed_by`] | All changes that touched a target, newest→oldest. |
//! | `co_changed_with` | [`co_changed_with`] | Co-change neighbors, top-k decayed (advisory). |
//! | `untraced_changes` | [`untraced`] | Observed changes without a recorded reason. |
//! | `reason_applies` | [`crate::freshness_bridge`] | Freshness of a change's reason. |

pub mod changed_by;
pub mod co_changed_with;
pub mod lineage;
pub mod registry;
pub mod untraced;
