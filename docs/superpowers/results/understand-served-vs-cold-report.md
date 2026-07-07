# UNDERSTAND (b) — Served-vs-Cold Run (mechanism demo)

**Verdict:** Fail("serving the note did not cut rework enough: turns_saved=0.0000 < 0.5000 (served_mean_turns=1.0000, cold_mean_turns=1.0000)")

**Editor:** azure:gpt-4o

| Metric | Value |
|--------|-------|
| served_surfacing | 1.0000 (floor 1.0000) |
| cold_surfacing | 0.0000 (ceiling 0.0000) |
| windows | 1 |
| served_pass / cold_pass | 1 / 1 |
| served_mean_turns | 1.0000 |
| cold_mean_turns | 1.0000 |
| **turns_saved** | **0.0000** (min 0.5000) |
