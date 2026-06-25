//! Fixture exercising many SymbolKinds.
pub trait Greet {
    fn hi(&self) -> bool;
}

pub struct S;

impl Greet for S {
    fn hi(&self) -> bool {
        true
    }
}

pub enum E {
    A,
    B(u32),
}

pub const C: u32 = 5;
pub static ST: u32 = 6;
pub type T = u32;

macro_rules! m {
    () => {};
}
