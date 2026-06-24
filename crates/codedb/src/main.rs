//! CodeDB command-line interface.
#![cfg_attr(not(test), deny(clippy::unwrap_used))]
fn main() -> anyhow::Result<()> {
    println!("codedb v{}", env!("CARGO_PKG_VERSION"));
    Ok(())
}
