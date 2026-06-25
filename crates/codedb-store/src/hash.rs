//! Content hashing (BLAKE3-256) and hex rendering.

/// A 256-bit BLAKE3 content hash, rendered/parsed as lowercase hex.
#[derive(
    Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct Hash([u8; 32]);

impl Hash {
    /// Hash arbitrary bytes.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        Self(*blake3::hash(bytes).as_bytes())
    }
    /// Raw 32 bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl Hash {
    /// Parse a 64-char lowercase hex string into a hash.
    pub fn from_hex(s: &str) -> Result<Self, crate::StoreError> {
        if s.len() != 64 {
            return Err(crate::StoreError::Decode(format!(
                "hash hex len {} != 64",
                s.len()
            )));
        }
        let mut out = [0u8; 32];
        for (i, byte) in out.iter_mut().enumerate() {
            let hi = s.as_bytes()[i * 2];
            let lo = s.as_bytes()[i * 2 + 1];
            *byte = (nib(hi)? << 4) | nib(lo)?;
        }
        Ok(Self(out))
    }

    /// Return `(shard, rest)` where `shard` is the first two hex chars.
    #[must_use]
    pub fn shard(&self) -> (String, String) {
        let s = self.to_string();
        (s[..2].to_string(), s[2..].to_string())
    }
}

fn nib(c: u8) -> Result<u8, crate::StoreError> {
    match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        _ => Err(crate::StoreError::Decode(format!("bad hex nibble {c:#x}"))),
    }
}

impl std::fmt::Display for Hash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for b in &self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl std::fmt::Debug for Hash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Hash({self})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_roundtrips_and_is_stable() {
        let h = Hash::of(b"hello codedb");
        let s = h.to_string();
        assert_eq!(s.len(), 64);
        let parsed = Hash::from_hex(&s).expect("valid hex");
        assert_eq!(h, parsed);
        assert_eq!(Hash::of(b"hello codedb"), h);
    }

    #[test]
    fn shard_prefix_is_first_two_hex_chars() {
        let h = Hash::of(b"x");
        let (shard, rest) = h.shard();
        assert_eq!(shard.len(), 2);
        assert!(h.to_string().starts_with(&shard));
        assert!(h.to_string().ends_with(&rest));
    }
}
