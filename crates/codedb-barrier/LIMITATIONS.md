# `codedb-barrier` — Known Limitations

## 1. Over-blocking is accepted

The barrier enforces a zero false-negative contract: a stale fact may never
produce `Allow`. As a consequence, some writes are blocked even though the
affected symbols were not touched by the edit that made facts stale. The
over-block rate is a Phase-05 reported metric, not a gate; it is expected to be
non-zero and is tracked rather than eliminated.

## 2. TOCTOU between `Allow` and the actual edit

`Allow` is issued at decision time. The barrier does not hold any lock on the
store between that decision and the moment the caller applies the write. If
another agent edits an overlapping file in that window the `Allow.attested_inputs`
snapshot is no longer accurate. Callers that rely on the attestation for
audit purposes must re-verify `attested_inputs` atomically at apply time.
This is the contract that the planned v3 `record_change` API will enforce.

## 3. The barrier never auto-remedies

`WriteDecision::Block` carries a `remedies: Vec<RemedyAction>` field. These are
advisory instructions returned to the caller; the barrier never executes them.
This keeps the barrier pure (no side-effects) and its audit log unambiguous.
Auto-remediation would mix read and write concerns and would make the decision
record non-reproducible.

## 4. `None` view header fails closed

When a `ContextPacket` carries `view_header: None` the barrier cannot verify
freshness and returns `Block(UnknownFreshness)`. There is no fallback to a
partial check or a warning-only mode. Failing closed is intentional; a missing
header is treated as an unverifiable packet regardless of the remaining fields.

## 5. Agent intent never influences the verdict

`WriteIntent.reason` is recorded in the `WriteBlock` for audit and observability
purposes. It has no effect on the `BlockCode` or the `overridable` flag. An
agent cannot escalate, override, or bypass the barrier by providing a different
reason string. Override authority is reserved for the v3 governance layer and is
not present in this crate.
