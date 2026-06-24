//! Immutable, length-prefixed, framed fact segments.
//!
//! Layout: `SegmentHeader` ++ [`Record`]* ++ `SegmentFooter`. Once sealed and
//! content-addressed, a segment is never mutated.
use crate::{FactKind, RawFact, StoreError};

const MAGIC: &[u8; 8] = b"CDB1SEG\0";
const FORMAT_VERSION: u16 = 1;

/// Serialize a set of facts into a sealed segment's bytes (deterministic).
///
/// Layout (all integers little-endian):
/// - Header: `magic[8]` ++ `format_version[2]` ++ `fact_schema_version[2]`
///   ++ `record_count[4]` ++ `body_len[8]`
/// - Body: `[len[4] ++ kind[1] ++ payload[len]]*`
/// - Footer: `body_hash[32]` ++ `record_count[4]`
pub fn encode_segment(fact_schema_version: u16, facts: &[RawFact]) -> Vec<u8> {
    // Body first (records), so the footer can hash it.
    let mut body = Vec::new();
    for f in facts {
        let len = u32::try_from(f.payload.len()).expect("payload < 4GiB");
        body.extend_from_slice(&len.to_le_bytes());
        body.push(f.kind as u8);
        body.extend_from_slice(&f.payload);
    }
    let record_count = u32::try_from(facts.len()).expect("record_count < 4G");
    let body_len = body.len() as u64;
    let body_hash = crate::Hash::of(&body);

    let mut out = Vec::with_capacity(8 + 2 + 2 + 4 + 8 + body.len() + 32 + 4);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&fact_schema_version.to_le_bytes());
    out.extend_from_slice(&record_count.to_le_bytes());
    out.extend_from_slice(&body_len.to_le_bytes());
    out.extend_from_slice(&body);
    out.extend_from_slice(body_hash.as_bytes()); // footer: body integrity
    out.extend_from_slice(&record_count.to_le_bytes()); // footer: repeated count (crash cross-check)
    out
}

/// Decode and validate a sealed segment into its records.
///
/// Returns [`StoreError::Decode`] for structural errors (truncation, bad magic,
/// mismatched lengths) and [`StoreError::Integrity`] when the body hash in the
/// footer does not match the body bytes.
pub fn decode_segment(bytes: &[u8]) -> Result<Vec<RawFact>, StoreError> {
    const HEADER: usize = 8 + 2 + 2 + 4 + 8;
    const FOOTER: usize = 32 + 4;
    if bytes.len() < HEADER + FOOTER {
        return Err(StoreError::Decode(
            "segment shorter than header+footer".into(),
        ));
    }
    if &bytes[0..8] != MAGIC {
        return Err(StoreError::Decode("bad segment magic".into()));
    }
    let record_count = u32::from_le_bytes(bytes[12..16].try_into().expect("4 bytes"));
    let body_len = u64::from_le_bytes(bytes[16..24].try_into().expect("8 bytes")) as usize;
    let body_start = HEADER;
    let body_end = body_start
        .checked_add(body_len)
        .ok_or_else(|| StoreError::Decode("body_len overflow".into()))?;
    let total = body_end
        .checked_add(FOOTER)
        .ok_or_else(|| StoreError::Decode("body_len overflow".into()))?;
    if total != bytes.len() {
        return Err(StoreError::Decode(
            "segment length mismatch (truncation?)".into(),
        ));
    }
    let body = &bytes[body_start..body_end];

    // Footer integrity.
    let footer = &bytes[body_end..];
    let expected_hash = crate::Hash::of(body);
    if footer[..32] != *expected_hash.as_bytes() {
        return Err(StoreError::Integrity {
            expected: expected_hash.to_string(),
            actual: "footer-mismatch".into(),
        });
    }
    let footer_count = u32::from_le_bytes(footer[32..36].try_into().expect("4 bytes"));
    if footer_count != record_count {
        return Err(StoreError::Decode(
            "header/footer record_count disagree".into(),
        ));
    }

    // Parse records.
    let mut out = Vec::with_capacity(record_count as usize);
    let mut p = 0usize;
    while p < body.len() {
        if p + 5 > body.len() {
            return Err(StoreError::Decode("record frame truncated".into()));
        }
        let len = u32::from_le_bytes(body[p..p + 4].try_into().expect("4 bytes")) as usize;
        let kind = FactKind::from_u8(body[p + 4])
            .ok_or_else(|| StoreError::Decode(format!("unknown fact kind {}", body[p + 4])))?;
        p += 5;
        let end = p
            .checked_add(len)
            .ok_or_else(|| StoreError::Decode("payload len overflow".into()))?;
        if end > body.len() {
            return Err(StoreError::Decode("payload exceeds body".into()));
        }
        out.push(RawFact {
            kind,
            payload: body[p..end].to_vec(),
        });
        p = end;
    }
    if out.len() as u32 != record_count {
        return Err(StoreError::Decode("parsed record count mismatch".into()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<RawFact> {
        vec![
            RawFact {
                kind: FactKind::File,
                payload: b"file-a".to_vec(),
            },
            RawFact {
                kind: FactKind::Symbol,
                payload: b"sym-1".to_vec(),
            },
        ]
    }

    #[test]
    fn segment_roundtrips() {
        let bytes = encode_segment(1, &sample());
        assert_eq!(decode_segment(&bytes).unwrap(), sample());
    }

    #[test]
    fn segment_encoding_is_deterministic() {
        assert_eq!(encode_segment(1, &sample()), encode_segment(1, &sample()));
    }

    #[test]
    fn truncated_segment_is_rejected() {
        let bytes = encode_segment(1, &sample());
        let truncated = &bytes[..bytes.len() - 4];
        assert!(decode_segment(truncated).is_err());
    }

    #[test]
    fn corrupt_body_fails_footer_integrity() {
        let mut bytes = encode_segment(1, &sample());
        let mid = bytes.len() / 2;
        bytes[mid] ^= 0xFF; // flip a byte in the body
        assert!(matches!(
            decode_segment(&bytes),
            Err(StoreError::Integrity { .. } | StoreError::Decode(_))
        ));
    }

    #[test]
    fn pathological_body_len_does_not_panic() {
        // 60 bytes = HEADER(24) + FOOTER(36): passes the minimum-length check.
        let mut bytes = vec![0u8; 24 + 36];
        bytes[..8].copy_from_slice(b"CDB1SEG\0");
        bytes[8..10].copy_from_slice(&1u16.to_le_bytes()); // format_version
                                                           // body_len = usize::MAX - 24 (as u64) -> HEADER.checked_add => Some(usize::MAX)
        let body_len = (usize::MAX - 24) as u64;
        bytes[16..24].copy_from_slice(&body_len.to_le_bytes());
        // Must return Err, NOT panic.
        assert!(decode_segment(&bytes).is_err());
    }

    use proptest::prelude::*;
    proptest! {
        #[test]
        fn any_facts_roundtrip(payloads in proptest::collection::vec(proptest::collection::vec(any::<u8>(), 0..64), 0..32)) {
            let facts: Vec<RawFact> = payloads.into_iter()
                .map(|p| RawFact { kind: FactKind::Symbol, payload: p }).collect();
            let bytes = encode_segment(7, &facts);
            prop_assert_eq!(decode_segment(&bytes).unwrap(), facts.clone());
            prop_assert_eq!(encode_segment(7, &facts), bytes); // deterministic
        }
    }
}
