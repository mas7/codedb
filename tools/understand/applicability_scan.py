#!/usr/bin/env python3
"""Model-free SymbolNote *applicability* scan for codedb's UNDERSTAND axis.

The UNDERSTAND axis serves "SymbolNote" beliefs: deterministic, body-level
structural hazards on a symbol that are INVISIBLE at its call sites (a symbol's
signature leaks from usage; its body does not). A served-vs-cold model gate can
only ever *pay off* on a task whose change actually DEPENDS ON a symbol that
carries such a note. This scan measures that precondition, with ZERO model/LLM
calls, across real git-replay changes:

    Per task (a real commit), reset to its PARENT, compute the coupling
    neighborhood N(S) the change depends on (rust-analyzer LSIF oracle, reused
    verbatim from coverage_gate), then for each dependency read its DEFINITION
    BODY and run the exact authority-facet detectors from the real Rust
    detector (crates/codedb-memory/src/symbol_note.rs). A task is *applicable*
    if >=1 dependency carries an AUTHORITY note.

Stratified rates (per repo):
  * any_applicability          -- >=1 noted dep at ANY locality.
  * cross_file_applicability   -- >=1 noted dep at cross_file_same_crate. THE
                                  DECISIVE NUMBER: a hazard on a symbol in
                                  ANOTHER file the model must go find. This is
                                  codedb's actual value proposition.
  * same_file_applicability    -- less interesting (the model already sees that
                                  file).
  * cross_crate_applicability  -- structurally uncoverable by codedb (it indexes
                                  only the repo). Reported, NEVER credited.

This is a FAITHFUL Python re-implementation of the Rust detector's AUTHORITY
markers (panics / unsafe-block / #[must_use]); the two HEURISTIC facets
(io / interior-mut) are detected separately and clearly labelled `(heuristic)`,
matching symbol_note.rs's authority-vs-corroborated split. They never count
toward applicability.

Pure Python 3 stdlib. No LLM calls. Deterministic. Restores every repo's git
ref on exit. Never commits, never `git add`.
"""

from __future__ import annotations

import argparse
import os
import sys
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.realpath(__file__)))
import coverage_gate as cg  # noqa: E402  (reuse its machinery verbatim)
from coverage_gate import (  # noqa: E402
    FileModel,
    LOCALITIES,
    discover_tasks,
    ensure_lsif,
    git,
    log,
    neighborhood,
    seeds_for_task,
)

HERE = os.path.dirname(os.path.realpath(__file__))
DEFAULT_OUT = os.path.join(HERE, "applicability_report.md")

# --------------------------------------------------------------------------
# Repo registry: reuse coverage_gate.REPOS + FALLBACKS as the source of truth,
# then augment with the standard /tmp/bench-<name> location for the rest of the
# 10-repo LOCATE set so `--repos all` can reach any that are checked out. Only
# on-disk dirs are ever scanned.
# --------------------------------------------------------------------------
LOCATE_10 = [
    "anyhow", "bytes", "serde_json", "itertools", "hashbrown",
    "httparse", "syn", "ripgrep", "clap", "tokio",
]


def build_repo_dirs():
    dirs = {}
    for r in cg.REPOS:  # canonical wiring (anyhow, ripgrep)
        dirs[r["name"]] = r["dir"]
    for fb in getattr(cg, "FALLBACKS", []):  # clap, hashbrown
        dirs.setdefault(os.path.basename(fb).replace("bench-", ""), fb)
    for name in LOCATE_10:  # augment the remainder with the bench convention
        dirs.setdefault(name, f"/tmp/bench-{name}")
    return dirs


REPO_DIRS = build_repo_dirs()
REPOS_CANONICAL = {r["name"] for r in cg.REPOS}  # actually in coverage_gate.REPOS


# --------------------------------------------------------------------------
# AUTHORITY facet detectors -- a FAITHFUL re-impl of the Rust detectors in
# crates/codedb-memory/src/symbol_note.rs. Marker lists copied verbatim.
# --------------------------------------------------------------------------
# detect_panics: PANIC_MARKERS, checked in this exact fixed order. Each keeps
# its trailing "(" where needed so `.unwrap(` != `.unwrap_or(` and
# `.expect(` != `.expect_err(`. (debug_assert_eq!/_ne! are caught transitively
# by the assert_eq!/assert_ne! substrings, exactly as the Rust list relies on.)
PANIC_MARKERS = [
    ".unwrap(",
    ".expect(",
    "panic!",
    "unreachable!",
    "todo!",
    "unimplemented!",
    "assert_eq!",
    "assert_ne!",
    "debug_assert!",
    "assert!",
]

# HEURISTIC (Tier::Corroborated in Rust) -- reported separately, never credited.
IO_MARKERS = [
    "println!", "eprintln!", "print!", "eprint!",
    "std::fs", "std::io", "fs::", "io::", "File::",
]
INTERIOR_MUT_MARKERS = [
    ".lock(", ".borrow_mut(", ".write(", "RefCell", "Mutex", "RwLock",
]


def detect_panics(body: str):
    """AUTHORITY. First matching panic marker, else None (mirrors detect_panics)."""
    for m in PANIC_MARKERS:
        if m in body:
            return m
    return None


def detect_unsafe_block(body: str) -> bool:
    """AUTHORITY. `unsafe {` BLOCK, NOT `unsafe fn` (mirrors detect_unsafe_block)."""
    return "unsafe {" in body or "unsafe{" in body


def detect_must_use(attrs_text: str) -> bool:
    """AUTHORITY. `#[must_use]` on the item (mirrors detect_must_use over attrs)."""
    return "must_use" in attrs_text


def detect_io(body: str):
    """HEURISTIC. First io marker, else None (mirrors detect_io)."""
    for m in IO_MARKERS:
        if m in body:
            return m
    return None


def detect_interior_mut(body: str):
    """HEURISTIC. First interior-mut marker, else None (mirrors detect_interior_mut)."""
    for m in INTERIOR_MUT_MARKERS:
        if m in body:
            return m
    return None


AUTHORITY_KINDS = ["panics", "unsafe", "must_use"]
HEURISTIC_KINDS = ["io", "interior_mut"]


# --------------------------------------------------------------------------
# Definition-body + attribute extraction. From a fact's def_file + def_line we
# recover the ENCLOSING ITEM's raw text (signature+body -- the same full span
# the Rust `symbol_body_text` slices) by reusing coverage_gate.FileModel's
# masked brace-matcher, and the item's preceding attribute block (the Rust
# detect_must_use reads the symbol's own `attrs`).
# --------------------------------------------------------------------------
_BODY_FM = {}  # abs_path -> FileModel | None


def _fm_for(abs_path: str):
    if abs_path in _BODY_FM:
        return _BODY_FM[abs_path]
    try:
        text = Path(abs_path).read_text(errors="replace")
    except OSError:
        _BODY_FM[abs_path] = None
        return None
    fm = FileModel(text)
    _BODY_FM[abs_path] = fm
    return fm


def item_body_and_attrs(repo: str, def_file: str, def_line: int):
    """(raw_body_text, attrs_text) for the item enclosing def_line, or (None, None).

    def_file is repo-relative for same_file/cross_file_same_crate and an absolute
    path for cross_crate; both are handled. Body is RAW source (detectors are
    substring matchers that faithfully run over raw text, comment/string false
    positives included, exactly like the Rust detector). Attrs = the contiguous
    `#[...]` / doc-comment block immediately above the item start.
    """
    abs_path = def_file if os.path.isabs(def_file) else os.path.join(repo, def_file)
    fm = _fm_for(abs_path)
    if fm is None:
        return None, None
    item = fm.enclosing_item(def_line)
    if item is None:
        return None, None
    _kind, s, e = item  # 1-based inclusive line span
    raw_lines = fm.raw.split("\n")
    if s < 1 or e > len(raw_lines) or s > e:
        return None, None
    body = "\n".join(raw_lines[s - 1:e])
    # Attribute block: walk upward over contiguous `#[..]` / `#![..]` / doc lines.
    attr_lines = []
    i = s - 2  # 0-based index of the line just above the item start
    while i >= 0:
        st = raw_lines[i].strip()
        if st == "":
            break
        if st.startswith("#[") or st.startswith("#!") or st.startswith("#") or st.startswith("//"):
            attr_lines.append(raw_lines[i])
            i -= 1
            continue
        break
    attrs_text = "\n".join(reversed(attr_lines))
    return body, attrs_text


def scan_fact(repo: str, fact: dict):
    """Detect facets on one dependency fact. Returns (authority_kinds, heuristic_kinds)."""
    body, attrs = item_body_and_attrs(repo, fact["def_file"], fact["def_line"])
    if body is None:
        return [], []
    auth = []
    if detect_panics(body) is not None:
        auth.append("panics")
    if detect_unsafe_block(body):
        auth.append("unsafe")
    if detect_must_use(attrs or ""):
        auth.append("must_use")
    heur = []
    if detect_io(body) is not None:
        heur.append("io")
    if detect_interior_mut(body) is not None:
        heur.append("interior_mut")
    return auth, heur


# --------------------------------------------------------------------------
# Per-repo driver -- mirrors coverage_gate.process_repo's task flow and its
# try/finally git-ref restore, but NO codedb store, NO arms: just N(S) -> body
# facet detection.
# --------------------------------------------------------------------------
def process_repo(name: str, repo: str, want: int):
    log(f"\n===== REPO {name} ({repo}) =====")
    saved = git(repo, "rev-parse", "--abbrev-ref", "HEAD").stdout.strip()
    if saved == "HEAD":
        saved = git(repo, "rev-parse", "HEAD").stdout.strip()
    log(f"saved ref: {saved}")

    candidates = discover_tasks(repo, want)

    n_used = 0
    ra_failed = False
    used = []  # per-task detail rows

    # accumulators
    n_applicable_any = 0
    n_applicable_loc = {loc: 0 for loc in LOCALITIES}  # tasks w/ >=1 noted dep at loc
    total_noted_deps = 0
    total_facts = 0
    noted_by_loc = {loc: 0 for loc in LOCALITIES}       # noted deps per locality
    facts_by_loc = {loc: 0 for loc in LOCALITIES}
    auth_facet_counts = {k: 0 for k in AUTHORITY_KINDS}  # noted-dep occurrences
    heur_facet_counts = {k: 0 for k in HEURISTIC_KINDS}

    try:
        for sha, subj in candidates:
            if n_used >= want:
                break
            parent = git(repo, "rev-parse", f"{sha}^").stdout.strip()
            if not parent:
                continue
            log(f"\n-- task {sha} :: {subj}")
            co = git(repo, "checkout", parent)
            if co.returncode != 0:
                log(f"   checkout parent failed: {co.stderr.strip()[:120]}")
                continue
            cg._FILE_CACHE.clear()
            _BODY_FM.clear()

            seeds = seeds_for_task(repo, parent, sha)
            if not seeds:
                log("   no seeds (no enclosing items in parent) -> skip")
                continue
            log(f"   seeds S: {len(seeds)}")

            lsif, err = ensure_lsif(repo, parent)
            if lsif is None:
                log(f"   LSIF failed: {err} -> skip (repo may be flaky)")
                ra_failed = True
                if n_used == 0:
                    log("   first-task RA failure; treating repo RA as flaky")
                    break
                continue

            facts, ofail = neighborhood(repo, lsif, seeds)
            if not facts:
                log(f"   empty N(task) (oracle_fail={ofail}) -> skip")
                continue

            # Scan every dependency's def body for facets.
            task_noted = 0
            task_locs = set()
            task_auth = {k: 0 for k in AUTHORITY_KINDS}
            for f in facts:
                loc = f["locality"]
                facts_by_loc[loc] = facts_by_loc.get(loc, 0) + 1
                total_facts += 1
                auth, heur = scan_fact(repo, f)
                if auth:
                    task_noted += 1
                    total_noted_deps += 1
                    noted_by_loc[loc] = noted_by_loc.get(loc, 0) + 1
                    task_locs.add(loc)
                    for k in auth:
                        auth_facet_counts[k] += 1
                        task_auth[k] += 1
                    for k in heur:
                        heur_facet_counts[k] += 1

            by_loc = {loc: sum(1 for f in facts if f["locality"] == loc)
                      for loc in LOCALITIES}
            log("   N(task): "
                + ", ".join(f"{loc}={by_loc[loc]}" for loc in LOCALITIES)
                + f" (oracle_fail={ofail}) | noted deps={task_noted}"
                + (" [CROSS-FILE NOTE]" if "cross_file_same_crate" in task_locs else ""))

            if task_noted > 0:
                n_applicable_any += 1
            for loc in LOCALITIES:
                if loc in task_locs:
                    n_applicable_loc[loc] += 1

            used.append({
                "sha": sha, "subj": subj,
                "n_facts": len(facts), "n_noted": task_noted,
                "locs": sorted(task_locs),
                "auth": dict(task_auth),
            })
            n_used += 1
    finally:
        git(repo, "checkout", saved)
        log(f"restored {name} to {saved}")

    def rate(x):
        return (x / n_used) if n_used else 0.0

    return {
        "name": name,
        "repo": repo,
        "n": n_used,
        "ra_failed": ra_failed,
        "used": used,
        "any_applicability": rate(n_applicable_any),
        "same_file_applicability": rate(n_applicable_loc["same_file"]),
        "cross_file_applicability": rate(n_applicable_loc["cross_file_same_crate"]),
        "cross_crate_applicability": rate(n_applicable_loc["cross_crate"]),
        "n_applicable_any": n_applicable_any,
        "n_applicable_loc": n_applicable_loc,
        "mean_noted_per_task": rate(total_noted_deps),
        "total_noted_deps": total_noted_deps,
        "total_facts": total_facts,
        "facts_by_loc": facts_by_loc,
        "noted_by_loc": noted_by_loc,
        "auth_facet_counts": auth_facet_counts,
        "heur_facet_counts": heur_facet_counts,
    }


# --------------------------------------------------------------------------
# Reporting
# --------------------------------------------------------------------------
def pct(x):
    return f"{100.0 * x:5.1f}%"


def render(results):
    L = []
    p = L.append
    p("# SymbolNote applicability scan (model-free)")
    p("")
    p("How often does a real git-replay change DEPEND ON a symbol that carries a "
      "structural body-level hazard note (may-panic / unsafe-block / `#[must_use]`) "
      "invisible at the call site? Zero model/LLM calls. Coupling neighborhood "
      "N(S) = rust-analyzer LSIF oracle (reused from `coverage_gate`); facets = a "
      "faithful re-impl of the AUTHORITY detectors in "
      "`crates/codedb-memory/src/symbol_note.rs`.")
    p("")
    p("**Applicable task** = >=1 dependency in N(S) carries an AUTHORITY note. "
      "`cross_file_applicability` is the decisive number (a hazard on a symbol in "
      "ANOTHER repo file the model must go find). same_file is less interesting; "
      "cross_crate is structurally uncoverable by codedb (indexes only the repo) "
      "-- reported, never credited. Heuristic facets (io / interior-mut) are shown "
      "labelled `(heuristic)` and never count toward applicability.")
    p("")

    # cross-repo summary table
    p("## Cross-repo summary")
    p("")
    p("| repo | N | any_appl | same_file | **cross_file** | cross_crate | "
      "mean noted/task | panics | unsafe | must_use | io (h) | int_mut (h) |")
    p("|---|---|---|---|---|---|---|---|---|---|---|---|")
    for r in results:
        if r["n"] == 0:
            note = "RA-lsif FAILED (skipped)" if r["ra_failed"] else "no usable tasks"
            p(f"| {r['name']} | 0 | — | — | — | — | — | — | — | — | — | — | "
              f"({note}) |")
            continue
        a = r["auth_facet_counts"]
        h = r["heur_facet_counts"]
        p(f"| {r['name']} | {r['n']} | {pct(r['any_applicability'])} | "
          f"{pct(r['same_file_applicability'])} | "
          f"**{pct(r['cross_file_applicability'])}** | "
          f"{pct(r['cross_crate_applicability'])} | "
          f"{r['mean_noted_per_task']:.2f} | {a['panics']} | {a['unsafe']} | "
          f"{a['must_use']} | {h['io']} | {h['interior_mut']} |")
    p("")

    # per-repo detail
    for r in results:
        p(f"## {r['name']}  (N={r['n']} tasks)")
        if r["n"] == 0:
            p("")
            p(f"**{'rust-analyzer LSIF FAILED — repo skipped.' if r['ra_failed'] else 'No usable tasks.'}**")
            p("")
            continue
        p("")
        fbl = r["facts_by_loc"]
        nbl = r["noted_by_loc"]
        p(f"Total dependency facts scanned: {r['total_facts']} "
          f"(same_file={fbl.get('same_file',0)}, "
          f"cross_file_same_crate={fbl.get('cross_file_same_crate',0)}, "
          f"cross_crate={fbl.get('cross_crate',0)}).")
        p("")
        p(f"Noted dependencies (authority): {r['total_noted_deps']} "
          f"(same_file={nbl.get('same_file',0)}, "
          f"cross_file_same_crate={nbl.get('cross_file_same_crate',0)}, "
          f"cross_crate={nbl.get('cross_crate',0)}).")
        p("")
        p("| task | subject | facts | noted deps | localities of noted | authority facets |")
        p("|---|---|---|---|---|---|")
        for t in r["used"]:
            locs = ", ".join(t["locs"]) if t["locs"] else "—"
            af = ", ".join(f"{k}={v}" for k, v in t["auth"].items() if v) or "—"
            subj = t["subj"].replace("|", "/")[:60]
            p(f"| `{t['sha']}` | {subj} | {t['n_facts']} | {t['n_noted']} | {locs} | {af} |")
        p("")

    # headline read
    p("## Headline read")
    p("")
    for r in results:
        if r["n"] == 0:
            continue
        cf = r["cross_file_applicability"]
        verdict = ("OFTEN" if cf >= 0.34 else "RARELY" if cf > 0.0 else "~NEVER")
        p(f"- **{r['name']}**: cross_file applicability = {pct(cf)} "
          f"({r['n_applicable_loc']['cross_file_same_crate']}/{r['n']} tasks) -> "
          f"real changes depend on a cross-file noted symbol **{verdict}**. "
          f"any-locality = {pct(r['any_applicability'])}, "
          f"mean noted deps/task = {r['mean_noted_per_task']:.2f}.")
    p("")
    p("## Caveats")
    p("")
    p("- Small N per repo; same LSIF-oracle macro-attribution noise as coverage_gate.")
    p("- Facet detectors are substring matchers (as in the Rust detector) over the "
      "RAW def body -> can false-positive on comments/strings; that is faithful to "
      "symbol_note.rs, not a bug.")
    p("- `#[must_use]` is read from the contiguous attribute block above the item "
      "start (proxy for the Rust `sym.attrs`); a rare multi-line attribute whose "
      "continuation line does not start with `#` could be missed.")
    p("- cross_crate notes are reported but NEVER credited: codedb indexes only the "
      "repo, so stdlib/registry hazards are structurally out of reach.")
    p("")
    return "\n".join(L)


# --------------------------------------------------------------------------
# CLI
# --------------------------------------------------------------------------
def resolve_repos(spec: str):
    """Map the --repos spec to [(name, dir), ...] of on-disk repos, deterministically."""
    if spec == "all":
        names = [r["name"] for r in cg.REPOS]  # coverage_gate.REPOS is the sweep set
    else:
        names = [s.strip() for s in spec.split(",") if s.strip()]
    out = []
    for n in names:
        d = REPO_DIRS.get(n)
        if d is None:
            log(f"unknown repo name {n!r} (known: {', '.join(sorted(REPO_DIRS))}) -> skip")
            continue
        if not os.path.isdir(d):
            log(f"skip {n}: dir not on disk ({d})")
            continue
        out.append((n, d))
    return out


def main(argv=None):
    ap = argparse.ArgumentParser(description="Model-free SymbolNote applicability scan.")
    ap.add_argument("--repos", default="all",
                    help="comma-separated repo names, or 'all' (= coverage_gate.REPOS). "
                         f"Known: {', '.join(sorted(REPO_DIRS))}")
    ap.add_argument("--tasks", type=int, default=cg.N_TASKS,
                    help="tasks per repo (default from coverage_gate.N_TASKS)")
    ap.add_argument("--out", default=DEFAULT_OUT, help="markdown report path")
    args = ap.parse_args(argv)

    targets = resolve_repos(args.repos)
    if not targets:
        log("no repos to scan.")
        return 2

    results = []
    for name, repo in targets:
        try:
            res = process_repo(name, repo, args.tasks)
        except Exception as ex:  # noqa: BLE001 -- one repo must never kill the sweep
            log(f"REPO {name} crashed: {ex}")
            import traceback
            traceback.print_exc(file=sys.stderr)
            res = {
                "name": name, "repo": repo, "n": 0, "ra_failed": True,
                "used": [], "any_applicability": 0.0,
                "same_file_applicability": 0.0, "cross_file_applicability": 0.0,
                "cross_crate_applicability": 0.0, "n_applicable_any": 0,
                "n_applicable_loc": {loc: 0 for loc in LOCALITIES},
                "mean_noted_per_task": 0.0, "total_noted_deps": 0,
                "total_facts": 0, "facts_by_loc": {}, "noted_by_loc": {},
                "auth_facet_counts": {k: 0 for k in AUTHORITY_KINDS},
                "heur_facet_counts": {k: 0 for k in HEURISTIC_KINDS},
            }
        results.append(res)

    report = render(results)
    with open(args.out, "w") as fh:
        fh.write(report)
    print(report)
    print(f"\n[report written to {args.out}]", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
