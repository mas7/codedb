//! Opaque fact framing for Phase 01. Typed facts (Phase 02) serialize into `payload`.

/// Discriminant for a framed record. Stable wire numbers; never renumber.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FactKind {
    /// A source file fact (Phase 02).
    File = 1,
    /// A symbol definition fact (Phase 02).
    Symbol = 2,
    /// A byte-range fact (Phase 02).
    Range = 3,
    /// An import fact (Phase 02).
    Import = 4,
    /// A graph edge fact (Phase 03).
    Edge = 5,
    /// An unresolved reference occurrence (Phase 02).
    RefOccurrence = 6,
    /// A change fact: immutable provenance for one commit/edit (v3 why-memory).
    Change = 7,
    /// A belief: an anchored, tiered, freshness-tracked claim about the codebase
    /// (inner-loop belief memory). Payload is a `codedb_memory::belief::Belief`.
    Belief = 8,
}

impl FactKind {
    /// Parse a wire discriminant back into a `FactKind`.
    #[must_use]
    pub fn from_u8(n: u8) -> Option<Self> {
        match n {
            1 => Some(Self::File),
            2 => Some(Self::Symbol),
            3 => Some(Self::Range),
            4 => Some(Self::Import),
            5 => Some(Self::Edge),
            6 => Some(Self::RefOccurrence),
            7 => Some(Self::Change),
            8 => Some(Self::Belief),
            _ => None,
        }
    }
}

/// An opaque framed record: a kind tag plus already-serialized payload bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawFact {
    /// The record kind.
    pub kind: FactKind,
    /// The serialized payload (typed-fact bytes in Phase 02+).
    pub payload: Vec<u8>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn factkind_roundtrips_through_u8() {
        for k in [
            FactKind::File,
            FactKind::Symbol,
            FactKind::Range,
            FactKind::Import,
            FactKind::Edge,
            FactKind::RefOccurrence,
            FactKind::Change,
            FactKind::Belief,
        ] {
            let n = k as u8;
            assert_eq!(FactKind::from_u8(n), Some(k));
        }
        assert_eq!(FactKind::from_u8(8), Some(FactKind::Belief));
        assert_eq!(FactKind::Belief as u8, 8);
        assert_eq!(FactKind::from_u8(7), Some(FactKind::Change));
        assert_eq!(FactKind::from_u8(0), None);
        assert_eq!(FactKind::from_u8(99), None);
    }
}
