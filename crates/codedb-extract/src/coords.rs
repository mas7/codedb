//! Canonical byte-offset coordinates and line/column derivation.

/// Maps byte offsets to 0-based (line, column-in-bytes).
pub struct LineIndex {
    /// Byte offset of the start of each line.
    line_starts: Vec<u32>,
}

impl LineIndex {
    /// Build a `LineIndex` from source bytes.
    #[must_use]
    pub fn new(src: &[u8]) -> Self {
        let mut line_starts = vec![0u32];
        for (i, b) in src.iter().enumerate() {
            if *b == b'\n' {
                line_starts.push((i + 1) as u32);
            }
        }
        Self { line_starts }
    }

    /// Return the 0-based `(line, column-in-bytes)` for a byte offset.
    #[must_use]
    pub fn line_col(&self, byte: u32) -> (u32, u32) {
        match self.line_starts.binary_search(&byte) {
            Ok(line) => (line as u32, 0),
            Err(next) => {
                // next >= 1 because line_starts[0] == 0 <= byte
                let line = next - 1;
                (line as u32, byte - self.line_starts[line])
            }
        }
    }

    /// Number of lines (newline count + 1).
    #[must_use]
    pub fn line_count(&self) -> u32 {
        self.line_starts.len() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_col_for_offsets() {
        let src = "ab\ncde\n\nf"; // a0 b1 \n2 c3 d4 e5 \n6 \n7 f8
        let idx = LineIndex::new(src.as_bytes());
        assert_eq!(idx.line_col(0), (0, 0)); // 'a'
        assert_eq!(idx.line_col(3), (1, 0)); // 'c'
        assert_eq!(idx.line_col(5), (1, 2)); // 'e'
        assert_eq!(idx.line_col(8), (3, 0)); // 'f' (lines: 0="ab",1="cde",2="",3="f")
        assert_eq!(idx.line_count(), 4);
    }

    #[test]
    fn empty_and_no_trailing_newline() {
        let e = LineIndex::new(b"");
        assert_eq!(e.line_col(0), (0, 0));
        assert_eq!(e.line_count(), 1);
        let n = LineIndex::new(b"abc");
        assert_eq!(n.line_col(3), (0, 3)); // offset at EOF
        assert_eq!(n.line_count(), 1);
    }
}
