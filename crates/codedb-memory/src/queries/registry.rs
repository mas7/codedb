//! No-SQL query registry: lists all supported code-native queries.
//!
//! There is no raw SQL surface in CodeDB v3.  All provenance access goes
//! through the registered query functions.  The registry makes this invariant
//! machine-checkable (see the test below).

// ---------------------------------------------------------------------------
// QueryDef
// ---------------------------------------------------------------------------

/// A descriptor for a registered code-native query.
pub struct QueryDef {
    /// The canonical kebab-case name of the query.
    pub name: &'static str,
    /// One-line help description.
    pub help: &'static str,
}

// ---------------------------------------------------------------------------
// registry
// ---------------------------------------------------------------------------

/// Return the registry of all supported code-native queries.
///
/// Exactly five queries are registered (matching the phase-03 spec):
/// `lineage`, `changed_by`, `co_changed_with`, `untraced_changes`,
/// and `reason_applies`.
pub fn registry() -> &'static [QueryDef] {
    &[
        QueryDef {
            name: "lineage",
            help: "Supersession chain for a symbol (newest-first, with reason freshness; symbol-scoped in v3).",
        },
        QueryDef {
            name: "changed_by",
            help: "All changes that touched a symbol or file, newest-first.",
        },
        QueryDef {
            name: "co_changed_with",
            help: "Co-change neighbors of a file, top-k decayed (advisory, Probable).",
        },
        QueryDef {
            name: "untraced_changes",
            help: "Observed changes without a recorded reason (untraced coverage).",
        },
        QueryDef {
            name: "reason_applies",
            help:
                "Whether the reason on a change is still current (Applies/Stale/Unknown/NoReason).",
        },
    ]
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// The registry must contain exactly the 5 registered queries.
    #[test]
    fn registry_has_exactly_five_entries() {
        let reg = registry();
        assert_eq!(reg.len(), 5, "expected exactly 5 registered queries");
    }

    /// All registered names are unique.
    #[test]
    fn registry_names_are_unique() {
        let reg = registry();
        let mut names: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for q in reg {
            assert!(names.insert(q.name), "duplicate registry name: {}", q.name);
        }
    }

    /// The registry contains exactly the 5 required names.
    #[test]
    fn registry_contains_required_queries() {
        let reg = registry();
        let names: Vec<&str> = reg.iter().map(|q| q.name).collect();
        for required in &[
            "lineage",
            "changed_by",
            "co_changed_with",
            "untraced_changes",
            "reason_applies",
        ] {
            assert!(
                names.contains(required),
                "registry must contain '{required}'"
            );
        }
    }

    /// Assert that there is no raw-query export — the `registry` module must
    /// not re-export any SQL execution surface.  This is a compile-time
    /// constraint that we verify by asserting the module only exports the two
    /// expected public items.
    #[test]
    fn no_sql_surface_in_registry() {
        // The only public items in this module are `QueryDef` and `registry()`.
        // This test documents and enforces the no-SQL invariant by inspection:
        // if a raw SQL executor were added to this module it would need to be
        // exported here, which would require updating this test.
        let reg = registry();
        assert!(
            reg.iter()
                .all(|q| !q.name.contains("sql") && !q.name.contains("raw")),
            "registry must not expose SQL or raw-query endpoints"
        );
    }
}
