# SymbolNote applicability scan (model-free)

How often does a real git-replay change DEPEND ON a symbol that carries a structural body-level hazard note (may-panic / unsafe-block / `#[must_use]`) invisible at the call site? Zero model/LLM calls. Coupling neighborhood N(S) = rust-analyzer LSIF oracle (reused from `coverage_gate`); facets = a faithful re-impl of the AUTHORITY detectors in `crates/codedb-memory/src/symbol_note.rs`.

**Applicable task** = >=1 dependency in N(S) carries an AUTHORITY note. `cross_file_applicability` is the decisive number (a hazard on a symbol in ANOTHER repo file the model must go find). same_file is less interesting; cross_crate is structurally uncoverable by codedb (indexes only the repo) -- reported, never credited. Heuristic facets (io / interior-mut) are shown labelled `(heuristic)` and never count toward applicability.

## Cross-repo summary

| repo | N | any_appl | same_file | **cross_file** | cross_crate | mean noted/task | panics | unsafe | must_use | io (h) | int_mut (h) |
|---|---|---|---|---|---|---|---|---|---|---|---|
| anyhow | 6 | 100.0% |  83.3% | ** 66.7%** | 100.0% | 22.83 | 28 | 87 | 41 | 7 | 0 |
| bytes | 6 | 100.0% | 100.0% | **100.0%** | 100.0% | 31.00 | 72 | 106 | 74 | 6 | 0 |
| serde_json | 6 |  33.3% |  33.3% | **  0.0%** |  33.3% | 1.17 | 4 | 1 | 3 | 0 | 0 |
| itertools | 6 |  83.3% |  33.3% | ** 33.3%** |  83.3% | 17.50 | 38 | 17 | 70 | 7 | 4 |
| hashbrown | 6 | 100.0% |  83.3% | ** 33.3%** | 100.0% | 19.67 | 27 | 89 | 24 | 2 | 5 |
| httparse | 6 |  83.3% |  66.7% | ** 66.7%** |  83.3% | 6.33 | 13 | 20 | 14 | 1 | 0 |
| syn | 0 | — | — | — | — | — | — | — | — | — | — | (RA-lsif FAILED (skipped)) |
| ripgrep | 6 |  83.3% |  33.3% | ** 33.3%** |  83.3% | 12.00 | 37 | 16 | 25 | 8 | 4 |
| clap | 6 |  83.3% |  16.7% | ** 50.0%** |  83.3% | 11.17 | 29 | 15 | 32 | 4 | 2 |
| tokio | 6 |  83.3% |  33.3% | ** 33.3%** |  83.3% | 7.33 | 15 | 19 | 20 | 3 | 6 |

## anyhow  (N=6 tasks)

Total dependency facts scanned: 296 (same_file=96, cross_file_same_crate=60, cross_crate=140).

Noted dependencies (authority): 137 (same_file=75, cross_file_same_crate=10, cross_crate=52).

| task | subject | facts | noted deps | localities of noted | authority facets |
|---|---|---|---|---|---|
| `6e8c000` | Eliminate pointer->reference->pointer during downcast | 13 | 4 | cross_crate, cross_file_same_crate, same_file | unsafe=3, must_use=1 |
| `7fe62b5` | Further simply backtrace conditional compilation | 32 | 12 | cross_crate, cross_file_same_crate, same_file | panics=5, unsafe=4, must_use=5 |
| `efdb11a` | Simplify `std_backtrace` conditional code | 108 | 57 | cross_crate, cross_file_same_crate, same_file | panics=11, unsafe=38, must_use=16 |
| `a42fc2c` | Remove `feature = "backtrace"` conditional code | 121 | 55 | cross_crate, cross_file_same_crate, same_file | panics=9, unsafe=38, must_use=15 |
| `148c7ac` | Resolve ptr_cast_constness pedantic clippy lint | 16 | 6 | cross_crate | panics=1, unsafe=3, must_use=3 |
| `a14e2ca` | Resolve manual_let_else pedantic clippy lint | 6 | 3 | cross_crate, same_file | panics=2, unsafe=1, must_use=1 |

## bytes  (N=6 tasks)

Total dependency facts scanned: 426 (same_file=163, cross_file_same_crate=22, cross_crate=241).

Noted dependencies (authority): 186 (same_file=79, cross_file_same_crate=6, cross_crate=101).

| task | subject | facts | noted deps | localities of noted | authority facets |
|---|---|---|---|---|---|
| `245adff` | Pass vtable data by value (#826) | 47 | 16 | cross_crate, cross_file_same_crate, same_file | panics=9, unsafe=9, must_use=4 |
| `00cc5ff` | Implement `BytesMut::extend_from_within` (#818) | 112 | 53 | cross_crate, cross_file_same_crate, same_file | panics=19, unsafe=31, must_use=22 |
| `d0293b0` | Merge commit from fork | 52 | 18 | cross_crate, cross_file_same_crate, same_file | panics=8, unsafe=9, must_use=7 |
| `804ee6d` | Make try_unsplit method public (#746) | 102 | 47 | cross_crate, cross_file_same_crate, same_file | panics=16, unsafe=28, must_use=20 |
| `b4ed70d` | Add test for copy_to_bytes() -> BytesMut avoiding clone (#80 | 11 | 5 | cross_crate, cross_file_same_crate, same_file | panics=4, unsafe=1, must_use=1 |
| `94e4291` | Document that `BytesMut::{reserve,try_reserve}` doesn't pres | 102 | 47 | cross_crate, cross_file_same_crate, same_file | panics=16, unsafe=28, must_use=20 |

## serde_json  (N=6 tasks)

Total dependency facts scanned: 52 (same_file=22, cross_file_same_crate=6, cross_crate=24).

Noted dependencies (authority): 7 (same_file=3, cross_file_same_crate=0, cross_crate=4).

| task | subject | facts | noted deps | localities of noted | authority facets |
|---|---|---|---|---|---|
| `2037b63` | Reject non-string enum object keys | 7 | 0 | — | — |
| `5d30df6` | Resolve manual_assert_eq pedantic clippy lint | 6 | 2 | cross_crate, same_file | panics=1, must_use=1 |
| `acf4850` | Simplify Number::is_f64 | 1 | 0 | — | — |
| `6b8ceab` | Resolve unnecessary_map_or clippy lint | 1 | 0 | — | — |
| `f3df680` | Touch up PR 1306 | 4 | 0 | — | — |
| `eeb2bcd` | Align `arbitrary_precision` number strings with zmij’s forma | 33 | 5 | cross_crate, same_file | panics=3, unsafe=1, must_use=2 |

## itertools  (N=6 tasks)

Total dependency facts scanned: 467 (same_file=156, cross_file_same_crate=143, cross_crate=168).

Noted dependencies (authority): 105 (same_file=8, cross_file_same_crate=38, cross_crate=59).

| task | subject | facts | noted deps | localities of noted | authority facets |
|---|---|---|---|---|---|
| `cef9a82` | Fix typo in `duplicates_with_hasher` documentation | 433 | 88 | cross_crate, cross_file_same_crate, same_file | panics=29, unsafe=11, must_use=59 |
| `75ac95b` | Only implement FusedIterator for TakeWhileInclusive when the | 5 | 4 | cross_crate, same_file | panics=2, unsafe=2, must_use=4 |
| `86ec635` | Use `ControlFlow` in `fold_while` implementation | 6 | 3 | cross_crate | panics=1, unsafe=1, must_use=3 |
| `d5897f7` | refactor(strip_prefix): use try_for_each and drop PartialEq, | 10 | 6 | cross_crate | panics=4, unsafe=1, must_use=3 |
| `b2a978a` | feat(Itertools): add strip_prefix and strip_prefix_by method | 12 | 4 | cross_crate, cross_file_same_crate | panics=2, unsafe=2, must_use=1 |
| `121821e` | AllEqualValueError implements std::error::Error | 1 | 0 | — | — |

## hashbrown  (N=6 tasks)

Total dependency facts scanned: 211 (same_file=119, cross_file_same_crate=11, cross_crate=81).

Noted dependencies (authority): 118 (same_file=78, cross_file_same_crate=4, cross_crate=36).

| task | subject | facts | noted deps | localities of noted | authority facets |
|---|---|---|---|---|---|
| `f36b255` | Fix provenance lint renaming | 18 | 10 | cross_crate, cross_file_same_crate, same_file | panics=2, unsafe=10, must_use=3 |
| `fbfed14` | Reduce reliance on default hasher/allocator | 6 | 2 | cross_crate, same_file | must_use=2 |
| `0786213` | Use core for Layout instead of alloc | 14 | 3 | cross_crate | unsafe=2, must_use=2 |
| `307b264` | clippy: fix manual_assert_eq lint | 7 | 4 | cross_crate, same_file | panics=1, unsafe=1, must_use=2 |
| `2cc42d9` | clippy: fix manual_assert lint | 161 | 97 | cross_crate, cross_file_same_crate, same_file | panics=23, unsafe=75, must_use=15 |
| `375087f` | Reduce test runtime on Miri | 5 | 2 | cross_crate, same_file | panics=1, unsafe=1 |

## httparse  (N=6 tasks)

Total dependency facts scanned: 141 (same_file=31, cross_file_same_crate=22, cross_crate=88).

Noted dependencies (authority): 38 (same_file=5, cross_file_same_crate=11, cross_crate=22).

| task | subject | facts | noted deps | localities of noted | authority facets |
|---|---|---|---|---|---|
| `a0fa552` | refactor: share invalid header handling (#221) | 38 | 14 | cross_crate, cross_file_same_crate, same_file | panics=3, unsafe=8, must_use=6 |
| `e48b248` | refactor: use const generics from Rust 1.51 (#220) | 32 | 9 | cross_crate, cross_file_same_crate, same_file | panics=4, unsafe=6, must_use=2 |
| `ac44a38` | refactor: remove code duplication in chunk size parsing (#21 | 15 | 3 | cross_crate, cross_file_same_crate | panics=1, unsafe=2, must_use=1 |
| `a51172d` | remove build script, bump MSRV to use standard cfg attribute | 1 | 0 | — | — |
| `3614726` | refactor: update to use APIs up to MSRV (#206) | 38 | 8 | cross_crate, cross_file_same_crate, same_file | panics=2, unsafe=3, must_use=4 |
| `11a86d1` | fix(swar): utf8 support (#205) | 17 | 4 | cross_crate, same_file | panics=3, unsafe=1, must_use=1 |

## syn  (N=0 tasks)

**rust-analyzer LSIF FAILED — repo skipped.**

## ripgrep  (N=6 tasks)

Total dependency facts scanned: 310 (same_file=93, cross_file_same_crate=61, cross_crate=156).

Noted dependencies (authority): 72 (same_file=28, cross_file_same_crate=2, cross_crate=42).

| task | subject | facts | noted deps | localities of noted | authority facets |
|---|---|---|---|---|---|
| `c10f151` | ignore: always include depth in errors | 13 | 1 | cross_crate | unsafe=1, must_use=1 |
| `43e2f08` | ignore: fix parent gitignore matching across multiple roots | 165 | 50 | cross_crate, cross_file_same_crate, same_file | panics=33, unsafe=9, must_use=12 |
| `79a23e0` | ignore: use named fields in `Ignore` | 100 | 18 | cross_crate, cross_file_same_crate, same_file | panics=4, unsafe=6, must_use=9 |
| `cb66736` | core: bleat a DEBUG message when RIPGREP_CONFIG_PATH is not  | 11 | 2 | cross_crate | must_use=2 |
| `0a88ccc` | Fix compression tests in QEMU cross-compilation environments | 5 | 1 | cross_crate | must_use=1 |
| `cd1f981` | fix: derive `Default` when possible | 16 | 0 | — | — |

## clap  (N=6 tasks)

Total dependency facts scanned: 345 (same_file=59, cross_file_same_crate=139, cross_crate=147).

Noted dependencies (authority): 67 (same_file=4, cross_file_same_crate=22, cross_crate=41).

| task | subject | facts | noted deps | localities of noted | authority facets |
|---|---|---|---|---|---|
| `594602b` | fix(complete): Detect pwsh for PowerShell | 12 | 2 | cross_crate | must_use=2 |
| `f90a966` | fix(complete): Use spaces for indentation in fish | 19 | 3 | cross_crate | panics=1, unsafe=1, must_use=1 |
| `dd4997b` | fix(complete): Don't glob-expand bash positionals | 16 | 8 | cross_crate, cross_file_same_crate | panics=6, unsafe=1, must_use=2 |
| `74c6666` | fix(complete): Keep zsh candidate order | 1 | 0 | — | — |
| `ba89563` | style: Prefer explicit string operations | 252 | 47 | cross_crate, cross_file_same_crate, same_file | panics=18, unsafe=13, must_use=23 |
| `34ef8a0` | fix(derive): Track Cargo env vars for incremental rebuilds | 45 | 7 | cross_crate, cross_file_same_crate | panics=4, must_use=4 |

## tokio  (N=6 tasks)

Total dependency facts scanned: 224 (same_file=68, cross_file_same_crate=24, cross_crate=132).

Noted dependencies (authority): 44 (same_file=3, cross_file_same_crate=4, cross_crate=37).

| task | subject | facts | noted deps | localities of noted | authority facets |
|---|---|---|---|---|---|
| `c637f6e7` | fs: implement rename using io-uring (#7800) | 9 | 0 | — | — |
| `dd683aba` | io: do not treat zero-length reads as EOF in `Chain` (#8251) | 20 | 3 | cross_crate | panics=1, unsafe=1, must_use=2 |
| `9fe3c561` | sync: clarify broadcast lagging semantics and pin them with  | 60 | 17 | cross_crate, cross_file_same_crate, same_file | panics=5, unsafe=9, must_use=5 |
| `448d1227` | io: add `#[inline]` to IO trait impls for in-memory types (# | 90 | 11 | cross_crate, cross_file_same_crate | panics=6, unsafe=4, must_use=5 |
| `98104c36` | stream: honor `StreamMap::next_many` limit (#8215) | 22 | 8 | cross_crate | panics=3, unsafe=5, must_use=3 |
| `7b354d22` | stream: stop polling the underlying stream once `map_while`  | 23 | 5 | cross_crate, same_file | must_use=5 |

## Headline read

- **anyhow**: cross_file applicability =  66.7% (4/6 tasks) -> real changes depend on a cross-file noted symbol **OFTEN**. any-locality = 100.0%, mean noted deps/task = 22.83.
- **bytes**: cross_file applicability = 100.0% (6/6 tasks) -> real changes depend on a cross-file noted symbol **OFTEN**. any-locality = 100.0%, mean noted deps/task = 31.00.
- **serde_json**: cross_file applicability =   0.0% (0/6 tasks) -> real changes depend on a cross-file noted symbol **~NEVER**. any-locality =  33.3%, mean noted deps/task = 1.17.
- **itertools**: cross_file applicability =  33.3% (2/6 tasks) -> real changes depend on a cross-file noted symbol **RARELY**. any-locality =  83.3%, mean noted deps/task = 17.50.
- **hashbrown**: cross_file applicability =  33.3% (2/6 tasks) -> real changes depend on a cross-file noted symbol **RARELY**. any-locality = 100.0%, mean noted deps/task = 19.67.
- **httparse**: cross_file applicability =  66.7% (4/6 tasks) -> real changes depend on a cross-file noted symbol **OFTEN**. any-locality =  83.3%, mean noted deps/task = 6.33.
- **ripgrep**: cross_file applicability =  33.3% (2/6 tasks) -> real changes depend on a cross-file noted symbol **RARELY**. any-locality =  83.3%, mean noted deps/task = 12.00.
- **clap**: cross_file applicability =  50.0% (3/6 tasks) -> real changes depend on a cross-file noted symbol **OFTEN**. any-locality =  83.3%, mean noted deps/task = 11.17.
- **tokio**: cross_file applicability =  33.3% (2/6 tasks) -> real changes depend on a cross-file noted symbol **RARELY**. any-locality =  83.3%, mean noted deps/task = 7.33.

## Caveats

- Small N per repo; same LSIF-oracle macro-attribution noise as coverage_gate.
- Facet detectors are substring matchers (as in the Rust detector) over the RAW def body -> can false-positive on comments/strings; that is faithful to symbol_note.rs, not a bug.
- `#[must_use]` is read from the contiguous attribute block above the item start (proxy for the Rust `sym.attrs`); a rare multi-line attribute whose continuation line does not start with `#` could be missed.
- cross_crate notes are reported but NEVER credited: codedb indexes only the repo, so stdlib/registry hazards are structurally out of reach.
