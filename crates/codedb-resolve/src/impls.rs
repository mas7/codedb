//! Derive [`EdgeKind::ImplementsTrait`] edges from [`SymbolKind::ImplTrait`] symbols.
//!
//! For each symbol with `kind == ImplTrait` the extractor stores the full item
//! text as the `signature` field (e.g. `"impl Greet for S { … }"`).  This
//! module parses that signature to extract the trait name, resolves it against
//! the loaded symbol table, and emits an `ImplementsTrait` edge.
//!
//! # Confidence rules
//!
//! | Situation                                             | Confidence | review_reason? |
//! |-------------------------------------------------------|------------|----------------|
//! | Trait name parsed + resolves to exactly 1 symbol      | Exact      | no             |
//! | Trait name parsed + resolves to 2+ symbols (ambiguous)| Probable   | yes            |
//! | Trait name parsed + resolves to 0 symbols             | (skipped)  | —              |
//! | Trait name cannot be parsed from the signature        | (skipped)  | —              |

use codedb_extract::facts::SymbolKind;

use crate::{
    edge::{Confidence, Edge, EdgeKind, Endpoint},
    load::Loaded,
    scope::ScopeModel,
};

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Derive `ImplementsTrait` edges for all `ImplTrait` symbols in `loaded`.
///
/// Produces at most one edge per `ImplTrait` symbol.  Returns an empty `Vec`
/// when the snapshot contains no `ImplTrait` symbols or none can be resolved.
///
/// The `snapshot` field on every edge is set to `loaded.root`.
#[must_use]
pub fn derive_implements_trait(loaded: &Loaded, _scopes: &ScopeModel) -> Vec<Edge> {
    let snap = loaded.root;
    let mut edges: Vec<Edge> = Vec::new();

    for sym in &loaded.symbols {
        if sym.kind != SymbolKind::ImplTrait {
            continue;
        }

        // Extract the trait name from the signature text.
        let Some(trait_name) = extract_trait_name(&sym.signature) else {
            // Cannot parse — emit nothing rather than fabricate.
            continue;
        };

        // Derive the module prefix from the symbol's own name_path.
        // `name_path` for an ImplTrait symbol is e.g. `"crate::kinds::S"`.
        // We try to resolve `module_prefix::TraitName` first, then bare `TraitName`.
        let module_prefix = sym
            .name_path
            .rfind("::")
            .and_then(|pos| sym.name_path.get(..pos));

        // Attempt 1: module_prefix::TraitName
        let resolved = module_prefix
            .map(|prefix| {
                let qualified = format!("{prefix}::{trait_name}");
                loaded.symbols_for_name_path(&qualified)
            })
            .unwrap_or_default();

        // Attempt 2: bare TraitName
        let resolved = if resolved.is_empty() {
            loaded.symbols_for_name_path(&trait_name)
        } else {
            resolved
        };

        // Filter for Trait kind.
        let trait_syms: Vec<_> = resolved
            .into_iter()
            .filter(|s| s.kind == SymbolKind::Trait)
            .collect();

        match trait_syms.len() {
            0 => {
                // Trait not found in this snapshot — skip rather than fabricate.
            }
            1 => {
                edges.push(Edge::new(
                    EdgeKind::ImplementsTrait,
                    Endpoint::Symbol(sym.id),
                    Endpoint::Symbol(trait_syms[0].id),
                    Confidence::Exact,
                    None,
                    None,
                    snap,
                ));
            }
            n => {
                // Ambiguous — emit one Probable edge per candidate.
                for candidate in &trait_syms {
                    edges.push(Edge::new(
                        EdgeKind::ImplementsTrait,
                        Endpoint::Symbol(sym.id),
                        Endpoint::Symbol(candidate.id),
                        Confidence::Probable,
                        Some(format!(
                            "trait name '{trait_name}' is ambiguous: {n} matching Trait symbols"
                        )),
                        None,
                        snap,
                    ));
                }
            }
        }
    }

    edges
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Extract the trait name from an `ImplTrait` signature string.
///
/// Handles patterns like:
/// - `"impl Greet for S { … }"` → `"Greet"`
/// - `"impl<T> Greet<T> for S { … }"` → `"Greet"`
/// - `"impl<T: Clone> std::fmt::Display for S { … }"` → `"std::fmt::Display"`
///
/// Returns `None` when the text does not contain the `impl … for` pattern.
#[must_use]
fn extract_trait_name(signature: &str) -> Option<String> {
    // Locate the leading `impl` keyword.
    let after_impl = signature.trim().strip_prefix("impl").map(str::trim_start)?;

    // Skip an optional generic parameter list `<…>` that directly follows `impl`.
    let after_generics = skip_angle_brackets(after_impl);

    // Everything from here up to the first ` for ` (with surrounding spaces) is
    // the trait expression (possibly including its own generic parameters).
    let for_pat = " for ";
    let for_pos = after_generics.find(for_pat)?;
    let trait_expr = after_generics[..for_pos].trim();

    if trait_expr.is_empty() {
        return None;
    }

    // Strip any generic arguments from the trait name itself: `Greet<T>` → `Greet`.
    let base = trait_expr.split('<').next().unwrap_or(trait_expr).trim();

    if base.is_empty() {
        None
    } else {
        Some(base.to_owned())
    }
}

/// Skip a balanced `<…>` block at the start of `s`, returning the rest.
///
/// If `s` does not start with `<`, returns `s` unchanged.  If the brackets are
/// unbalanced (shouldn't happen for valid Rust) returns `s` unchanged.
fn skip_angle_brackets(s: &str) -> &str {
    let s = s.trim_start();
    if !s.starts_with('<') {
        return s;
    }
    let bytes = s.as_bytes();
    let mut depth: usize = 0;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'<' => depth += 1,
            b'>' => {
                depth -= 1;
                if depth == 0 {
                    return s[i + 1..].trim_start();
                }
            }
            _ => {}
        }
    }
    // Unbalanced — return as-is so the caller fails gracefully.
    s
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_simple_impl_for() {
        assert_eq!(
            extract_trait_name("impl Greet for S {\n    fn hi(&self) -> bool { true }\n}"),
            Some("Greet".to_owned())
        );
    }

    #[test]
    fn extract_generic_impl_for() {
        assert_eq!(
            extract_trait_name("impl<T> Greet<T> for S { }"),
            Some("Greet".to_owned())
        );
    }

    #[test]
    fn extract_qualified_trait() {
        assert_eq!(
            extract_trait_name("impl<T: Clone> std::fmt::Display for MyType { }"),
            Some("std::fmt::Display".to_owned())
        );
    }

    #[test]
    fn extract_no_for_returns_none() {
        // Inherent impl — should return None.
        assert_eq!(extract_trait_name("impl Client { }"), None);
    }

    #[test]
    fn extract_empty_returns_none() {
        assert_eq!(extract_trait_name(""), None);
    }
}
