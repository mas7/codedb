//! Typed structural facts and their content-addressed logical ids.
//!
//! Each fact carries a `Loc` (= [`codedb_store::Hash`]) derived exclusively
//! from its *identity fields*, so two facts with the same identity will always
//! share the same `id`, regardless of when or where they are constructed.
//! Non-identity (annotation) fields are stored on the struct but do **not**
//! influence the `id`.
//!
//! Facts serialize into an opaque [`codedb_store::RawFact`] payload via
//! [`postcard`]. Use `to_raw` / `from_raw` for codec round-trips.

use codedb_store::{FactKind, Hash, RawFact, StoreError};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Core type alias
// ---------------------------------------------------------------------------

/// A content-derived, deterministic identifier for a fact.
///
/// Computed by hashing the fact's *identity* fields through the `loc` helper.
/// Backed by a 256-bit BLAKE3 hash.
pub type Loc = Hash;

// ---------------------------------------------------------------------------
// Enums
// ---------------------------------------------------------------------------

/// The syntactic / semantic category of a symbol definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[repr(u8)]
pub enum SymbolKind {
    /// A free function (`fn foo()`).
    Fn = 0,
    /// A struct definition.
    Struct = 1,
    /// An enum definition.
    Enum = 2,
    /// A union definition.
    Union = 3,
    /// A trait definition.
    Trait = 4,
    /// An inherent `impl` block.
    ImplInherent = 5,
    /// A trait `impl` block.
    ImplTrait = 6,
    /// A module (`mod foo`).
    Mod = 7,
    /// A `const` item.
    Const = 8,
    /// A `static` item.
    Static = 9,
    /// A `type` alias.
    TypeAlias = 10,
    /// A `macro_rules!` definition.
    MacroRules = 11,
    /// An enum variant.
    Variant = 12,
    /// A struct/union field.
    Field = 13,
    /// An associated function / method inside an `impl` or `trait`.
    AssocFn = 14,
    /// An associated type inside an `impl` or `trait`.
    AssocType = 15,
    /// An associated constant inside an `impl` or `trait`.
    AssocConst = 16,
}

/// Item visibility.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Visibility {
    /// `pub` — visible everywhere.
    Pub,
    /// `pub(crate)` — visible within the crate.
    PubCrate,
    /// `pub(in <path>)` — visible within the given path.
    PubIn(String),
    /// No visibility modifier — private to the module.
    Private,
}

/// Whether the parser completed without errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParseStatus {
    /// The file parsed without any errors.
    Clean,
    /// The file parsed with `n` error nodes recovered.
    Recovered(u32),
}

/// The role of a reference occurrence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum RefKind {
    /// A function / method call target.
    CallCallee = 0,
    /// A path expression reference.
    PathRef = 1,
    /// A plain identifier reference.
    IdentRef = 2,
    /// A macro invocation.
    MacroInvoke = 3,
    /// A type reference.
    TypeRef = 4,
}

/// How an import was spelled in source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum ImportKind {
    /// `use foo::bar;`
    Use = 0,
    /// `extern crate foo;`
    ExternCrate = 1,
    /// `use foo::*;`
    GlobUse = 2,
}

// ---------------------------------------------------------------------------
// Private helper: length-prefixed identity hasher
// ---------------------------------------------------------------------------

/// Hash a sequence of byte slices using a length-prefixed encoding so that
/// different distributions across fields never produce the same byte stream.
///
/// Encoding: for each slice `p`, write `p.len() as u32` in little-endian,
/// then the raw bytes of `p`.
fn loc(parts: &[&[u8]]) -> Loc {
    let mut buf = Vec::new();
    for p in parts {
        buf.extend_from_slice(&(p.len() as u32).to_le_bytes());
        buf.extend_from_slice(p);
    }
    Hash::of(&buf)
}

// ---------------------------------------------------------------------------
// FileFact
// ---------------------------------------------------------------------------

/// A fact recording the existence and content of a source file.
///
/// Identity fields (drive `id`): `path` + `blob`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFact {
    /// Content-derived logical id (hash of path + blob hash).
    pub id: Loc,
    /// Repository-relative path to the source file (UTF-8).
    pub path: String,
    /// BLAKE3 content hash of the raw file bytes.
    pub blob: Hash,
    /// File size in bytes.
    pub byte_len: u32,
    /// Number of lines (newline-terminated or last line).
    pub line_len: u32,
    /// Whether the tree-sitter parse completed without error nodes.
    pub parse_status: ParseStatus,
}

impl FileFact {
    /// Construct a `FileFact` and compute `id` from `path` and `blob`.
    #[must_use]
    pub fn new(
        path: &str,
        blob: Hash,
        byte_len: u32,
        line_len: u32,
        parse_status: ParseStatus,
    ) -> Self {
        let id = loc(&[path.as_bytes(), blob.to_string().as_bytes()]);
        Self {
            id,
            path: path.to_owned(),
            blob,
            byte_len,
            line_len,
            parse_status,
        }
    }

    /// Serialize this fact into an opaque [`RawFact`] payload.
    ///
    /// # Errors
    /// Returns [`StoreError::Decode`] if postcard serialization fails.
    pub fn to_raw(&self) -> Result<RawFact, StoreError> {
        let payload = postcard::to_stdvec(self).map_err(|e| StoreError::Decode(e.to_string()))?;
        Ok(RawFact {
            kind: FactKind::File,
            payload,
        })
    }

    /// Deserialize a `FileFact` from an opaque [`RawFact`].
    ///
    /// # Errors
    /// Returns [`StoreError::Decode`] if the kind tag is wrong or bytes cannot
    /// be decoded.
    pub fn from_raw(raw: &RawFact) -> Result<Self, StoreError> {
        if raw.kind != FactKind::File {
            return Err(StoreError::Decode(format!(
                "expected FactKind::File, got {:?}",
                raw.kind
            )));
        }
        postcard::from_bytes(&raw.payload).map_err(|e| StoreError::Decode(e.to_string()))
    }
}

// ---------------------------------------------------------------------------
// RangeFact
// ---------------------------------------------------------------------------

/// A fact recording a byte-offset + line/column span within a file.
///
/// Identity fields (drive `id`): `file` + `start_byte` + `end_byte`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RangeFact {
    /// Content-derived logical id.
    pub id: Loc,
    /// Logical id of the enclosing [`FileFact`].
    pub file: Loc,
    /// Inclusive start byte offset.
    pub start_byte: u32,
    /// Exclusive end byte offset.
    pub end_byte: u32,
    /// Zero-based start line.
    pub start_line: u32,
    /// Zero-based start column (bytes).
    pub start_col: u32,
    /// Zero-based end line.
    pub end_line: u32,
    /// Zero-based end column (bytes).
    pub end_col: u32,
}

impl RangeFact {
    /// Construct a `RangeFact` and compute `id` from `file`, `start_byte`,
    /// and `end_byte`.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        file: Loc,
        start_byte: u32,
        end_byte: u32,
        start_line: u32,
        start_col: u32,
        end_line: u32,
        end_col: u32,
    ) -> Self {
        let id = loc(&[
            file.to_string().as_bytes(),
            &start_byte.to_le_bytes(),
            &end_byte.to_le_bytes(),
        ]);
        Self {
            id,
            file,
            start_byte,
            end_byte,
            start_line,
            start_col,
            end_line,
            end_col,
        }
    }

    /// Serialize this fact into an opaque [`RawFact`] payload.
    ///
    /// # Errors
    /// Returns [`StoreError::Decode`] if postcard serialization fails.
    pub fn to_raw(&self) -> Result<RawFact, StoreError> {
        let payload = postcard::to_stdvec(self).map_err(|e| StoreError::Decode(e.to_string()))?;
        Ok(RawFact {
            kind: FactKind::Range,
            payload,
        })
    }

    /// Deserialize a `RangeFact` from an opaque [`RawFact`].
    ///
    /// # Errors
    /// Returns [`StoreError::Decode`] if the kind tag is wrong or bytes cannot
    /// be decoded.
    pub fn from_raw(raw: &RawFact) -> Result<Self, StoreError> {
        if raw.kind != FactKind::Range {
            return Err(StoreError::Decode(format!(
                "expected FactKind::Range, got {:?}",
                raw.kind
            )));
        }
        postcard::from_bytes(&raw.payload).map_err(|e| StoreError::Decode(e.to_string()))
    }
}

// ---------------------------------------------------------------------------
// SymbolFact
// ---------------------------------------------------------------------------

/// A fact recording a named symbol definition (function, struct, trait, …).
///
/// Identity fields (drive `id`): `file` + `start_byte` + `end_byte` + `kind`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolFact {
    /// Content-derived logical id.
    pub id: Loc,
    /// Logical id of the enclosing [`FileFact`].
    pub file: Loc,
    /// Syntactic / semantic category.
    pub kind: SymbolKind,
    /// Short unqualified name (e.g. `"connect"`).
    pub name: String,
    /// Fully-qualified path (e.g. `"crate::net::Client::connect"`).
    pub name_path: String,
    /// Logical id of the [`RangeFact`] covering the full definition.
    pub def_range: Loc,
    /// Logical id of the [`RangeFact`] covering only the name token.
    pub name_range: Loc,
    /// Reconstructed or extracted signature string.
    pub signature: String,
    /// Item visibility.
    pub visibility: Visibility,
    /// Logical id of the parent symbol fact, if nested.
    pub parent: Option<Loc>,
    /// Outer attributes (e.g. `["#[inline]", "#[must_use]"]`).
    pub attrs: Vec<String>,
    /// Doc comment text, if present.
    pub doc: Option<String>,
}

impl SymbolFact {
    /// Construct a `SymbolFact` and compute `id` from `file`, `start_byte`,
    /// `end_byte`, and `kind`.
    ///
    /// `start_byte` / `end_byte` are the byte offsets of the full definition
    /// span (same bytes used to construct the `def_range`).
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        file: Loc,
        kind: SymbolKind,
        name: &str,
        name_path: &str,
        def_range: Loc,
        name_range: Loc,
        signature: &str,
        visibility: Visibility,
        parent: Option<Loc>,
        attrs: Vec<String>,
        doc: Option<String>,
        start_byte: u32,
        end_byte: u32,
    ) -> Self {
        let id = loc(&[
            file.to_string().as_bytes(),
            &start_byte.to_le_bytes(),
            &end_byte.to_le_bytes(),
            &[kind as u8],
        ]);
        Self {
            id,
            file,
            kind,
            name: name.to_owned(),
            name_path: name_path.to_owned(),
            def_range,
            name_range,
            signature: signature.to_owned(),
            visibility,
            parent,
            attrs,
            doc,
        }
    }

    /// Serialize this fact into an opaque [`RawFact`] payload.
    ///
    /// # Errors
    /// Returns [`StoreError::Decode`] if postcard serialization fails.
    pub fn to_raw(&self) -> Result<RawFact, StoreError> {
        let payload = postcard::to_stdvec(self).map_err(|e| StoreError::Decode(e.to_string()))?;
        Ok(RawFact {
            kind: FactKind::Symbol,
            payload,
        })
    }

    /// Deserialize a `SymbolFact` from an opaque [`RawFact`].
    ///
    /// # Errors
    /// Returns [`StoreError::Decode`] if the kind tag is wrong or bytes cannot
    /// be decoded.
    pub fn from_raw(raw: &RawFact) -> Result<Self, StoreError> {
        if raw.kind != FactKind::Symbol {
            return Err(StoreError::Decode(format!(
                "expected FactKind::Symbol, got {:?}",
                raw.kind
            )));
        }
        postcard::from_bytes(&raw.payload).map_err(|e| StoreError::Decode(e.to_string()))
    }
}

// ---------------------------------------------------------------------------
// ImportFact
// ---------------------------------------------------------------------------

/// A fact recording an import statement (`use`, `extern crate`, glob `use`).
///
/// Identity fields (drive `id`): `file` + `range` + `imported_path`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportFact {
    /// Content-derived logical id.
    pub id: Loc,
    /// Logical id of the enclosing [`FileFact`].
    pub file: Loc,
    /// How the import was spelled.
    pub kind: ImportKind,
    /// The fully-qualified path being imported.
    pub imported_path: String,
    /// The local binding name, if renamed (`use foo::Bar as Baz` → `"Baz"`).
    pub local_name: Option<String>,
    /// Logical id of the [`RangeFact`] covering the import statement.
    pub range: Loc,
}

impl ImportFact {
    /// Construct an `ImportFact` and compute `id` from `file`, `range`, and
    /// `imported_path`.
    #[must_use]
    pub fn new(
        file: Loc,
        kind: ImportKind,
        imported_path: &str,
        local_name: Option<String>,
        range: Loc,
    ) -> Self {
        let id = loc(&[
            file.to_string().as_bytes(),
            range.to_string().as_bytes(),
            imported_path.as_bytes(),
        ]);
        Self {
            id,
            file,
            kind,
            imported_path: imported_path.to_owned(),
            local_name,
            range,
        }
    }

    /// Serialize this fact into an opaque [`RawFact`] payload.
    ///
    /// # Errors
    /// Returns [`StoreError::Decode`] if postcard serialization fails.
    pub fn to_raw(&self) -> Result<RawFact, StoreError> {
        let payload = postcard::to_stdvec(self).map_err(|e| StoreError::Decode(e.to_string()))?;
        Ok(RawFact {
            kind: FactKind::Import,
            payload,
        })
    }

    /// Deserialize an `ImportFact` from an opaque [`RawFact`].
    ///
    /// # Errors
    /// Returns [`StoreError::Decode`] if the kind tag is wrong or bytes cannot
    /// be decoded.
    pub fn from_raw(raw: &RawFact) -> Result<Self, StoreError> {
        if raw.kind != FactKind::Import {
            return Err(StoreError::Decode(format!(
                "expected FactKind::Import, got {:?}",
                raw.kind
            )));
        }
        postcard::from_bytes(&raw.payload).map_err(|e| StoreError::Decode(e.to_string()))
    }
}

// ---------------------------------------------------------------------------
// RefOccurrenceFact
// ---------------------------------------------------------------------------

/// A fact recording an unresolved reference occurrence in source.
///
/// Identity fields (drive `id`): `file` + `range` + `text` + `kind`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefOccurrenceFact {
    /// Content-derived logical id.
    pub id: Loc,
    /// Logical id of the enclosing [`FileFact`].
    pub file: Loc,
    /// The raw text of the reference token or path.
    pub text: String,
    /// The role of this reference occurrence.
    pub kind: RefKind,
    /// Logical id of the [`RangeFact`] covering the reference token.
    pub range: Loc,
    /// Logical id of the innermost enclosing symbol, if known.
    pub enclosing_symbol: Option<Loc>,
}

impl RefOccurrenceFact {
    /// Construct a `RefOccurrenceFact` and compute `id` from `file`, `range`,
    /// `text`, and `kind`.
    #[must_use]
    pub fn new(
        file: Loc,
        text: &str,
        kind: RefKind,
        range: Loc,
        enclosing_symbol: Option<Loc>,
    ) -> Self {
        let id = loc(&[
            file.to_string().as_bytes(),
            range.to_string().as_bytes(),
            text.as_bytes(),
            &[kind as u8],
        ]);
        Self {
            id,
            file,
            text: text.to_owned(),
            kind,
            range,
            enclosing_symbol,
        }
    }

    /// Serialize this fact into an opaque [`RawFact`] payload.
    ///
    /// # Errors
    /// Returns [`StoreError::Decode`] if postcard serialization fails.
    pub fn to_raw(&self) -> Result<RawFact, StoreError> {
        let payload = postcard::to_stdvec(self).map_err(|e| StoreError::Decode(e.to_string()))?;
        Ok(RawFact {
            kind: FactKind::RefOccurrence,
            payload,
        })
    }

    /// Deserialize a `RefOccurrenceFact` from an opaque [`RawFact`].
    ///
    /// # Errors
    /// Returns [`StoreError::Decode`] if the kind tag is wrong or bytes cannot
    /// be decoded.
    pub fn from_raw(raw: &RawFact) -> Result<Self, StoreError> {
        if raw.kind != FactKind::RefOccurrence {
            return Err(StoreError::Decode(format!(
                "expected FactKind::RefOccurrence, got {:?}",
                raw.kind
            )));
        }
        postcard::from_bytes(&raw.payload).map_err(|e| StoreError::Decode(e.to_string()))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_store::{FactKind, Hash};

    #[test]
    fn symbol_roundtrips_through_rawfact_and_id_is_stable() {
        let file = Hash::of(b"file-id");
        let dr = Hash::of(b"def-range");
        let nr = Hash::of(b"name-range");
        let sym = SymbolFact::new(
            file,
            SymbolKind::AssocFn,
            "connect",
            "crate::net::Client::connect",
            dr,
            nr,
            "pub fn connect(&self) -> bool",
            Visibility::Pub,
            None,
            vec![],
            None,
            42,
            58,
        );
        let raw = sym.to_raw().unwrap();
        assert_eq!(raw.kind, FactKind::Symbol);
        assert_eq!(SymbolFact::from_raw(&raw).unwrap(), sym);
        // deterministic id for identical identity inputs
        let same = SymbolFact::new(
            file,
            SymbolKind::AssocFn,
            "connect",
            "crate::net::Client::connect",
            dr,
            nr,
            "pub fn connect(&self) -> bool",
            Visibility::Pub,
            None,
            vec![],
            None,
            42,
            58,
        );
        assert_eq!(same.id, sym.id);
    }

    #[test]
    fn file_id_depends_on_path_and_blob() {
        let a = FileFact::new("src/a.rs", Hash::of(b"x"), 10, 2, ParseStatus::Clean);
        let b = FileFact::new("src/a.rs", Hash::of(b"y"), 10, 2, ParseStatus::Clean);
        assert_ne!(a.id, b.id);
    }

    #[test]
    fn range_roundtrips_and_ref_roundtrips() {
        let file = Hash::of(b"f");
        let r = RangeFact::new(file, 0, 5, 0, 0, 0, 5);
        assert_eq!(RangeFact::from_raw(&r.to_raw().unwrap()).unwrap(), r);
        let rf = RefOccurrenceFact::new(file, "decode", RefKind::CallCallee, r.id, None);
        assert_eq!(
            RefOccurrenceFact::from_raw(&rf.to_raw().unwrap()).unwrap(),
            rf
        );
    }

    // --- Additional invariant coverage ---

    #[test]
    fn file_roundtrips_through_rawfact() {
        let f = FileFact::new(
            "src/lib.rs",
            Hash::of(b"content"),
            100,
            10,
            ParseStatus::Recovered(2),
        );
        let raw = f.to_raw().unwrap();
        assert_eq!(raw.kind, FactKind::File);
        assert_eq!(FileFact::from_raw(&raw).unwrap(), f);
    }

    #[test]
    fn import_roundtrips_through_rawfact() {
        let file = Hash::of(b"file");
        let range = Hash::of(b"range");
        let imp = ImportFact::new(
            file,
            ImportKind::Use,
            "std::collections::HashMap",
            Some("HashMap".to_owned()),
            range,
        );
        let raw = imp.to_raw().unwrap();
        assert_eq!(raw.kind, FactKind::Import);
        assert_eq!(ImportFact::from_raw(&raw).unwrap(), imp);
    }

    #[test]
    fn wrong_kind_tag_returns_decode_error() {
        let f = FileFact::new("x.rs", Hash::of(b"b"), 1, 1, ParseStatus::Clean);
        let mut raw = f.to_raw().unwrap();
        // Corrupt the kind tag so it looks like a Symbol.
        raw.kind = FactKind::Symbol;
        assert!(FileFact::from_raw(&raw).is_err());
    }

    #[test]
    fn symbol_id_changes_with_span() {
        let file = Hash::of(b"file");
        let dr = Hash::of(b"dr");
        let nr = Hash::of(b"nr");
        let a = SymbolFact::new(
            file,
            SymbolKind::Fn,
            "foo",
            "crate::foo",
            dr,
            nr,
            "fn foo()",
            Visibility::Private,
            None,
            vec![],
            None,
            10,
            20,
        );
        let b = SymbolFact::new(
            file,
            SymbolKind::Fn,
            "foo",
            "crate::foo",
            dr,
            nr,
            "fn foo()",
            Visibility::Private,
            None,
            vec![],
            None,
            10,
            30,
        );
        assert_ne!(a.id, b.id, "different end_byte must produce different id");
    }
}
