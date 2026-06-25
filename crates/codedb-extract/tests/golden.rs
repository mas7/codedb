//! Golden-fixture tests: the Rust extractor's symbol inventory for the `net` fixture.
use codedb_extract::facts::SymbolKind;
use codedb_extract::walk::walk_file;

#[test]
fn net_symbol_inventory() {
    let src = include_bytes!("fixtures/sample_crate/src/net.rs");
    let out = walk_file("src/net.rs", src);
    let mut got: Vec<(String, SymbolKind)> = out
        .symbols
        .iter()
        .map(|s| (s.name_path.clone(), s.kind))
        .collect();
    got.sort();
    // name_path convention:
    //   - file-level items: crate::<module>::<name>
    //   - impl block: crate::<module>::<SelfType>  (kind=ImplInherent)
    //   - impl members: crate::<module>::<SelfType>::<name>
    //   - fn inside mod: crate::<module>::<mod>::<name>  (kind=Fn, not AssocFn)
    let mut want = vec![
        ("crate::net::Client".to_string(), SymbolKind::Struct),
        ("crate::net::Client::timeout".to_string(), SymbolKind::Field),
        ("crate::net::Client".to_string(), SymbolKind::ImplInherent),
        (
            "crate::net::Client::connect".to_string(),
            SymbolKind::AssocFn,
        ),
        ("crate::net::decode".to_string(), SymbolKind::Fn),
        ("crate::net::tests".to_string(), SymbolKind::Mod),
        ("crate::net::tests::t".to_string(), SymbolKind::Fn),
    ];
    want.sort();
    assert_eq!(got, want, "symbol inventory mismatch");

    // #[test] attribute captured on `t`
    let t = out.symbols.iter().find(|s| s.name == "t").expect("fn t");
    assert!(
        t.attrs.iter().any(|a| a.contains("test")),
        "attrs: {:?}",
        t.attrs
    );
    // doc comment captured on Client
    let c = out
        .symbols
        .iter()
        .find(|s| s.name == "Client" && s.kind == SymbolKind::Struct)
        .expect("Client");
    assert!(
        c.doc.as_deref().unwrap_or("").contains("network client"),
        "doc: {:?}",
        c.doc
    );
    // visibility: Client is pub, decode is private
    assert_eq!(c.visibility, codedb_extract::facts::Visibility::Pub);
    let d = out
        .symbols
        .iter()
        .find(|s| s.name == "decode")
        .expect("decode");
    assert_eq!(d.visibility, codedb_extract::facts::Visibility::Private);
}

#[test]
fn net_imports_and_refs() {
    let src = include_bytes!("fixtures/sample_crate/src/net.rs");
    let out = walk_file("src/net.rs", src);
    // import: `use std::time::Duration;`
    assert!(
        out.imports
            .iter()
            .any(|i| i.imported_path == "std::time::Duration"),
        "imports: {:?}",
        out.imports
            .iter()
            .map(|i| &i.imported_path)
            .collect::<Vec<_>>()
    );
    // call ref to `decode` (inside connect and inside test t)
    let calls: Vec<&str> = out
        .refs
        .iter()
        .filter(|r| r.kind == codedb_extract::facts::RefKind::CallCallee)
        .map(|r| r.text.as_str())
        .collect();
    assert!(
        calls.iter().any(|t| t.contains("decode")),
        "calls: {:?}",
        calls
    );
    // a reference mentioning the Duration type exists
    assert!(
        out.refs.iter().any(|r| r.text.contains("Duration")),
        "refs missing Duration"
    );
}

#[test]
fn macro_invocation_is_flagged_no_fabricated_symbol() {
    let src = include_bytes!("fixtures/sample_crate/src/macros.rs");
    let out = walk_file("src/macros.rs", src);
    // the println! invocation is recorded as a MacroInvoke occurrence
    assert!(
        out.refs
            .iter()
            .any(|r| r.kind == codedb_extract::facts::RefKind::MacroInvoke),
        "expected a MacroInvoke ref"
    );
    // no symbol fabricated for macro-generated items: the only fn is `g`
    let names: Vec<&str> = out.symbols.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"g"), "names: {:?}", names);
    assert!(
        !names.iter().any(|n| n.contains("println")),
        "fabricated macro symbol: {:?}",
        names
    );
}
