#!/usr/bin/env python3
"""Stage-0 UNDERSTAND-axis coverage gate (model-free kill-gate) for codedb.

For each git-replay task (a real commit) we reset the repo to the commit's
PARENT and ask the honest structural question:

    Does each arm's served context PHYSICALLY CONTAIN the coupling facts the
    changed code depends on -- the definitions in N(S) -- and how does that
    scale with token budget, STRATIFIED BY LOCALITY?

The independent ground-truth oracle (`understand_oracle.coupling_neighborhood`)
is a *second* semantic engine (rust-analyzer LSIF). It is never fed any arm's
output. We only compare each arm's surfaced definitions against N(task).

Arms (each = a set of surfaced definitions at token budget B):
  * codedb           -- the real native serve path (extract/resolve/context).
  * whole-file-grep  -- dump whole files matched by the subject's tokens.
  * function-grep    -- surface only the enclosing fn of each grep match.
  * seed-only        -- only the changed symbols S themselves (the floor).

codedb earns the axis only if it beats grep on the *cross_file_same_crate*
stratum per token. cross_crate defs live in stdlib/registry: no repo-only arm
can cover them (reported, never expected). same_file is where whole-file-grep
trivially wins.

Pure Python 3 stdlib. No LLM calls. Restores each repo's original git ref.
"""

from __future__ import annotations

import bisect
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.realpath(__file__)))
from understand_oracle import coupling_neighborhood  # noqa: E402

# --------------------------------------------------------------------------
# Configuration
# --------------------------------------------------------------------------
CODEDB_BIN = "/path/to/codedb/target/release/codedb"
RA_BIN = (
    "/home/user/.rustup/toolchains/1.96.0-aarch64-apple-darwin/bin/rust-analyzer"
)
RA_TOOLCHAIN = "1.96.0"
BUDGETS = [1000, 2000, 4000, 8000]
LOCALITIES = ["same_file", "cross_file_same_crate", "cross_crate"]
TMP = "/tmp"
HERE = os.path.dirname(os.path.realpath(__file__))
REPORT_PATH = os.path.join(HERE, "stage0_report.md")

REPOS = [
    {"name": "anyhow", "dir": "/path/to/anyhow"},
    {"name": "ripgrep", "dir": "/tmp/bench-ripgrep"},
]
FALLBACKS = ["/tmp/bench-clap", "/tmp/bench-hashbrown"]
N_TASKS = 6
RA_TIMEOUT = 600  # seconds per lsif

RUST_KEYWORDS = {
    "as", "break", "const", "continue", "crate", "dyn", "else", "enum",
    "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop",
    "match", "mod", "move", "mut", "pub", "ref", "return", "self", "static",
    "struct", "super", "trait", "true", "type", "union", "unsafe", "use",
    "where", "while", "async", "await", "abstract", "become", "box", "do",
    "final", "macro", "override", "priv", "typeof", "unsized", "virtual",
    "yield", "try",
}

DOC_ONLY_RE = re.compile(
    r"^\s*(doc|docs|readme|changelog|release|ci|chore|deps?|bump|version)\b",
    re.IGNORECASE,
)

ITEM_RE = re.compile(
    r"^\s*(?:pub(?:\([^)]*\))?\s+)?"
    r"(?:(?:async|unsafe|const|default|extern(?:\s+\"[^\"]*\")?)\s+)*"
    r"(fn|struct|enum|trait|impl|mod|union)\b"
)


def log(msg):
    sys.stderr.write(msg + "\n")
    sys.stderr.flush()


def run(cmd, cwd=None, timeout=None, env=None, check=False):
    e = dict(os.environ)
    if env:
        e.update(env)
    return subprocess.run(
        cmd, cwd=cwd, env=e, capture_output=True, text=True,
        timeout=timeout, check=check,
    )


# --------------------------------------------------------------------------
# Rust-aware masking lexer: blanks comment/string/char content so that only
# real code braces / semicolons remain. Preserves newlines and length.
# --------------------------------------------------------------------------
def mask_code(text: str) -> str:
    out = list(text)
    n = len(text)
    i = 0

    def blank(a, b):
        for k in range(a, b):
            if out[k] != "\n":
                out[k] = " "

    while i < n:
        c = text[i]
        prev = text[i - 1] if i > 0 else ""
        ident_prev = prev.isalnum() or prev == "_"

        # line comment
        if c == "/" and i + 1 < n and text[i + 1] == "/":
            j = i
            while j < n and text[j] != "\n":
                j += 1
            blank(i, j)
            i = j
            continue
        # block comment (nested)
        if c == "/" and i + 1 < n and text[i + 1] == "*":
            depth = 1
            j = i + 2
            while j < n and depth > 0:
                if text[j] == "/" and j + 1 < n and text[j + 1] == "*":
                    depth += 1
                    j += 2
                    continue
                if text[j] == "*" and j + 1 < n and text[j + 1] == "/":
                    depth -= 1
                    j += 2
                    continue
                j += 1
            blank(i, j)
            i = j
            continue
        # raw string:  (b)?r #* "   ... "  #*
        if c in "rb" and not ident_prev:
            m = re.match(r"b?r(#*)\"", text[i:])
            if m:
                hashes = m.group(1)
                close = '"' + hashes
                start = i + m.end()
                j = text.find(close, start)
                if j == -1:
                    j = n
                    end = n
                else:
                    end = j + len(close)
                blank(i, end)
                i = end
                continue
        # normal / byte string
        if c == '"' or (c == "b" and not ident_prev and i + 1 < n and text[i + 1] == '"'):
            j = i + (2 if c == "b" else 1)
            while j < n:
                if text[j] == "\\":
                    j += 2
                    continue
                if text[j] == '"':
                    j += 1
                    break
                j += 1
            blank(i, j)
            i = j
            continue
        # char literal vs lifetime
        if c == "'":
            m = re.match(r"'(?:\\u\{[0-9a-fA-F_]+\}|\\.|[^'\\])'", text[i:])
            if m:
                blank(i, i + m.end())
                i += m.end()
                continue
            # else: a lifetime / label -> leave as punctuation
        i += 1
    return "".join(out)


class FileModel:
    """Item spans of one Rust file (parsed from its masked skeleton)."""

    def __init__(self, text: str):
        self.text = text
        masked = mask_code(text)
        self.masked = masked
        self.lines = masked.split("\n")
        # line-start byte offsets in masked (== raw offsets; same length)
        self.line_starts = [0]
        for ln in self.lines[:-1]:
            self.line_starts.append(self.line_starts[-1] + len(ln) + 1)
        # byte offsets for raw text (for byte_range -> line)
        self.raw = text
        self.items = self._find_items()  # [(kind, start1, end1)]

    def _line_of_offset(self, off: int) -> int:
        return bisect.bisect_right(self.line_starts, off)  # 1-based

    def _span_from(self, start_line1: int):
        """Brace-match an item declaration starting at start_line1 (1-based)."""
        start_off = self.line_starts[start_line1 - 1]
        depth = 0
        seen_brace = False
        j = start_off
        n = len(self.masked)
        while j < n:
            ch = self.masked[j]
            if not seen_brace and ch == ";":
                return start_line1, self._line_of_offset(j)
            if ch == "{":
                depth += 1
                seen_brace = True
            elif ch == "}":
                depth -= 1
                if seen_brace and depth == 0:
                    return start_line1, self._line_of_offset(j)
            j += 1
        # unterminated: run to EOF
        return start_line1, len(self.lines)

    def _find_items(self):
        items = []
        for idx, ln in enumerate(self.lines):
            m = ITEM_RE.match(ln)
            if m:
                kind = m.group(1)
                s1 = idx + 1
                s, e = self._span_from(s1)
                items.append((kind, s, e))
        return items

    def enclosing_item(self, line1: int):
        """Nearest-preceding enclosing item span containing line1, or None."""
        best = None
        for kind, s, e in self.items:
            if s <= line1 <= e:
                if best is None or s > best[1]:
                    best = (kind, s, e)
        return best

    def enclosing_fn(self, line1: int):
        best = None
        for kind, s, e in self.items:
            if kind == "fn" and s <= line1 <= e:
                if best is None or s > best[1]:
                    best = (kind, s, e)
        return best

    def byte_range_to_lines(self, b0: int, b1: int):
        s = self._line_of_offset_raw(b0)
        e = self._line_of_offset_raw(max(b0, b1 - 1))
        return s, e

    def _line_of_offset_raw(self, off: int) -> int:
        return bisect.bisect_right(self.line_starts, off)


_FILE_CACHE = {}


def file_model(repo_dir: str, rel: str):
    key = (repo_dir, rel)
    if key in _FILE_CACHE:
        return _FILE_CACHE[key]
    p = os.path.join(repo_dir, rel)
    try:
        text = Path(p).read_text(errors="replace")
    except OSError:
        _FILE_CACHE[key] = None
        return None
    fm = FileModel(text)
    _FILE_CACHE[key] = fm
    return fm


# --------------------------------------------------------------------------
# git helpers
# --------------------------------------------------------------------------
def git(repo, *args, timeout=120):
    return run(["git", "-C", repo, *args], timeout=timeout)


def parent_changed_lines(repo, parent, commit):
    """Return {rel_file: set(parent_line_numbers)} from a --unified=0 diff."""
    r = git(repo, "diff", f"{parent}..{commit}", "--unified=0", "--", "*.rs")
    result = {}
    cur = None
    hunk_re = re.compile(r"^@@ -(\d+)(?:,(\d+))? \+")
    for line in r.stdout.splitlines():
        if line.startswith("+++ b/"):
            cur = line[len("+++ b/"):].strip()
            if cur == "/dev/null":
                cur = None
            continue
        if line.startswith("@@") and cur:
            m = hunk_re.match(line)
            if not m:
                continue
            old_start = int(m.group(1))
            old_count = int(m.group(2)) if m.group(2) is not None else 1
            s = result.setdefault(cur, set())
            if old_count == 0:
                # pure insertion: anchor at the surrounding parent line
                s.add(max(1, old_start))
            else:
                for ln in range(old_start, old_start + old_count):
                    s.add(ln)
    return result


def seeds_for_task(repo, parent, commit):
    """S = unique enclosing (file, start, end) items for changed parent lines."""
    changed = parent_changed_lines(repo, parent, commit)
    seeds = {}
    for rel, lines in changed.items():
        fm = file_model(repo, rel)
        if fm is None:
            continue
        for ln in lines:
            item = fm.enclosing_item(ln)
            if item is None:
                continue
            _kind, s, e = item
            seeds[(rel, s, e)] = (rel, s, e)
    return list(seeds.values())


# --------------------------------------------------------------------------
# LSIF
# --------------------------------------------------------------------------
def ensure_lsif(repo, sha):
    out = os.path.join(TMP, f"u_{sha[:12]}.lsif")
    if os.path.exists(out) and os.path.getsize(out) > 1000:
        return out, None
    try:
        run(["cargo", "fetch"], cwd=repo, timeout=300,
            env={"RUSTUP_TOOLCHAIN": RA_TOOLCHAIN})
    except Exception:
        pass
    with open(out, "wb") as fh:
        try:
            p = subprocess.run(
                [RA_BIN, "lsif", "."], cwd=repo, stdout=fh,
                stderr=subprocess.DEVNULL,
                env={**os.environ, "RUSTUP_TOOLCHAIN": RA_TOOLCHAIN},
                timeout=RA_TIMEOUT,
            )
        except subprocess.TimeoutExpired:
            return None, "ra_timeout"
        except Exception as ex:  # noqa: BLE001
            return None, f"ra_error:{ex}"
    if os.path.getsize(out) < 1000:
        return None, "ra_empty"
    return out, None


# --------------------------------------------------------------------------
# Oracle neighborhood
# --------------------------------------------------------------------------
def neighborhood(repo, lsif, seeds):
    facts = {}
    oracle_fail = 0
    for rel, s, e in seeds:
        try:
            fs = coupling_neighborhood(repo, lsif, rel, s, e)
        except SystemExit:
            oracle_fail += 1
            continue
        except Exception:  # noqa: BLE001
            oracle_fail += 1
            continue
        for f in fs:
            key = (f["kind"], f["def_file"], f["def_line"])
            facts.setdefault(key, f)
    return list(facts.values()), oracle_fail


# --------------------------------------------------------------------------
# Arms
# --------------------------------------------------------------------------
def tokenize_subject(subject):
    toks = re.split(r"[^A-Za-z0-9]+", subject)
    out = []
    seen = set()
    for t in toks:
        t = t.lower()
        if len(t) >= 3 and t not in RUST_KEYWORDS and t not in seen:
            seen.add(t)
            out.append(t)
    return out


def grep_matches(repo, tokens):
    """Return {rel_file: [line_numbers]} of matches for subject tokens."""
    if not tokens:
        return {}
    cmd = ["git", "-C", repo, "grep", "-n", "-I", "-w", "-i"]
    for t in tokens:
        cmd += ["-e", t]
    cmd += ["--", "*.rs"]
    r = run(cmd, timeout=120)
    files = {}
    for line in r.stdout.splitlines():
        # format: path:lineno:content
        parts = line.split(":", 2)
        if len(parts) < 3:
            continue
        rel, lno = parts[0], parts[1]
        if not lno.isdigit():
            continue
        files.setdefault(rel, []).append(int(lno))
    return files


def est_tokens_bytes(nbytes):
    return max(1, nbytes // 4)


def wholefile_arm(repo, matches, budget):
    """Surface whole files in match-count order until budget B is hit."""
    ranked = sorted(matches.items(), key=lambda kv: (-len(kv[1]), kv[0]))
    surfaced = set()
    total = 0
    for rel, lns in ranked:
        if total >= budget:
            break
        p = os.path.join(repo, rel)
        try:
            nb = os.path.getsize(p)
        except OSError:
            continue
        surfaced.add(rel)
        total += est_tokens_bytes(nb)
    return surfaced, total


def functiongrep_arm(repo, matches, budget):
    """Surface enclosing fn spans of matches until budget B is hit."""
    ranked = sorted(matches.items(), key=lambda kv: (-len(kv[1]), kv[0]))
    spans = {}  # rel -> set of (s,e)
    total = 0
    for rel, lns in ranked:
        if total >= budget:
            break
        fm = file_model(repo, rel)
        if fm is None:
            continue
        seen_here = set()
        for ln in sorted(set(lns)):
            fn = fm.enclosing_fn(ln)
            if fn is None:
                continue
            _k, s, e = fn
            if (s, e) in seen_here:
                continue
            seen_here.add((s, e))
            if total >= budget:
                break
            # est tokens of the fn span (bytes/4)
            b0 = fm.line_starts[s - 1]
            b1 = (fm.line_starts[e] if e < len(fm.line_starts) else len(fm.raw))
            total += est_tokens_bytes(b1 - b0)
            spans.setdefault(rel, set()).add((s, e))
    return spans, total


def seedonly_arm(seeds):
    spans = {}
    for rel, s, e in seeds:
        spans.setdefault(rel, set()).add((s, e))
    return spans


def build_codedb_store(store, repo, parent):
    """Init + extract + resolve a codedb store for `repo` at `parent`.

    Returns (ok, ex_result, rs_result). Behaviour-identical to the inline
    Stage-0 build it replaces; shared verbatim with the Stage-1 behavioral gate.
    """
    run(["rm", "-rf", store])
    run([CODEDB_BIN, "init", store], timeout=60)
    ex = run([CODEDB_BIN, "extract", store, "--repo", repo,
              "--commit", parent], timeout=300)
    rs = run([CODEDB_BIN, "resolve", store], timeout=300)
    return (ex.returncode == 0 and rs.returncode == 0), ex, rs


def run_codedb(store, repo, parent, task, budget):
    r = run([CODEDB_BIN, "context", store, "--task", task,
             "--budget", str(budget)], timeout=180)
    if r.returncode != 0:
        return None, 0
    try:
        d = json.loads(r.stdout)
    except json.JSONDecodeError:
        # tolerate any leading noise
        idx = r.stdout.find("{")
        if idx < 0:
            return None, 0
        try:
            d = json.loads(r.stdout[idx:])
        except json.JSONDecodeError:
            return None, 0
    items = []
    for it in d.get("items", []):
        rel = it.get("file")
        br = it.get("byte_range") or [0, 0]
        fm = file_model(repo, rel) if rel else None
        if fm is not None:
            ls, le = fm.byte_range_to_lines(br[0], br[1])
        else:
            ls, le = 0, 0
        items.append({
            "name_path": it.get("name_path", ""),
            "file": rel,
            "line_start": ls,
            "line_end": le,
            # Extra fields (additive; Stage-0 ignores them) let the Stage-1
            # behavioral gate render codedb's packet EXACTLY as it serves it:
            # `Signature` items surface only `text`, `FullBody` items the
            # byte-range slice. Preserving these keeps the served token count
            # honest instead of re-expanding signature stubs to full bodies.
            "mode": it.get("mode"),
            "text": it.get("text"),
            "byte_range": br,
            "est_tokens": it.get("est_tokens", 0),
        })
    return items, d.get("used_tokens", 0)


# --------------------------------------------------------------------------
# Coverage predicates
# --------------------------------------------------------------------------
def covered_by_codedb(fact, items):
    name = fact.get("name", "")
    for it in items:
        np = it["name_path"]
        if name and (np.endswith("::" + name) or np == name):
            return True
        if it["file"] == fact["def_file"] and it["line_start"] <= fact["def_line"] <= it["line_end"]:
            return True
    return False


def covered_by_wholefile(fact, surfaced_files):
    return fact["def_file"] in surfaced_files


def covered_by_fnspans(fact, spans):
    for s, e in spans.get(fact["def_file"], ()):  # noqa
        if s <= fact["def_line"] <= e:
            return True
    return False


# --------------------------------------------------------------------------
# Task discovery
# --------------------------------------------------------------------------
def discover_tasks(repo, want):
    r = git(repo, "log", "--no-merges", "--oneline", "-80", "--", "*.rs")
    tasks = []
    for line in r.stdout.splitlines():
        parts = line.split(" ", 1)
        if len(parts) < 2:
            continue
        sha, subj = parts
        if DOC_ONLY_RE.match(subj):
            continue
        tasks.append((sha, subj))
    return tasks  # filtered further by non-empty N at run time


# --------------------------------------------------------------------------
# Main per-repo driver
# --------------------------------------------------------------------------
def process_repo(name, repo, want=N_TASKS):
    log(f"\n===== REPO {name} ({repo}) =====")
    saved = git(repo, "rev-parse", "--abbrev-ref", "HEAD").stdout.strip()
    if saved == "HEAD":
        saved = git(repo, "rev-parse", "HEAD").stdout.strip()
    log(f"saved ref: {saved}")

    candidates = discover_tasks(repo, want)
    # accumulators keyed by (arm, locality, budget) -> [covered, total]
    agg = {}
    # per-arm per-budget token samples
    toks = {}
    loc_totals = {loc: 0 for loc in LOCALITIES}
    ra_failed = False
    n_used = 0
    used_shas = []

    def acc(arm, loc, b, cov, tot):
        k = (arm, loc, b)
        v = agg.setdefault(k, [0, 0])
        v[0] += cov
        v[1] += tot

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
            _FILE_CACHE.clear()

            seeds = seeds_for_task(repo, parent, sha)
            if not seeds:
                log("   no seeds (no enclosing items in parent) -> skip")
                continue
            log(f"   seeds S: {len(seeds)}")

            lsif, err = ensure_lsif(repo, parent)
            if lsif is None:
                log(f"   LSIF failed: {err} -> skip (repo may be flaky)")
                ra_failed = True
                # If the very first task fails RA, likely whole repo is flaky.
                if n_used == 0:
                    log("   first-task RA failure; treating repo RA as flaky")
                    break
                continue

            facts, ofail = neighborhood(repo, lsif, seeds)
            if not facts:
                log(f"   empty N(task) (oracle_fail={ofail}) -> skip")
                continue
            by_loc = {loc: [f for f in facts if f["locality"] == loc]
                      for loc in LOCALITIES}
            log("   N(task): " + ", ".join(
                f"{loc}={len(by_loc[loc])}" for loc in LOCALITIES)
                + f" (oracle_fail={ofail})")
            for loc in LOCALITIES:
                loc_totals[loc] += len(by_loc[loc])

            # ----- build codedb store (once per task) -----
            store = os.path.join(TMP, f"u_store_{parent[:12]}")
            codedb_ok, ex, rs = build_codedb_store(store, repo, parent)
            if not codedb_ok:
                log(f"   codedb extract/resolve failed "
                    f"(ex={ex.returncode} rs={rs.returncode})")

            # grep matches (parent tree)
            tokens = tokenize_subject(subj)
            matches = grep_matches(repo, tokens)
            log(f"   subject tokens={tokens} grep files={len(matches)}")

            seed_spans = seedonly_arm(seeds)

            for b in BUDGETS:
                # codedb
                if codedb_ok:
                    items, ct = run_codedb(store, repo, parent, subj, b)
                else:
                    items, ct = None, 0
                # whole-file grep
                wf_files, wt = wholefile_arm(repo, matches, b)
                # function grep
                fn_spans, ft = functiongrep_arm(repo, matches, b)

                toks.setdefault(("codedb", b), []).append(ct)
                toks.setdefault(("whole-file-grep", b), []).append(wt)
                toks.setdefault(("function-grep", b), []).append(ft)
                toks.setdefault(("seed-only", b), []).append(0)

                for loc in LOCALITIES:
                    fl = by_loc[loc]
                    tot = len(fl)
                    if tot == 0:
                        acc("codedb", loc, b, 0, 0)
                        acc("whole-file-grep", loc, b, 0, 0)
                        acc("function-grep", loc, b, 0, 0)
                        acc("seed-only", loc, b, 0, 0)
                        continue
                    c_cdb = sum(
                        1 for f in fl if items is not None
                        and covered_by_codedb(f, items))
                    c_wf = sum(1 for f in fl if covered_by_wholefile(f, wf_files))
                    c_fn = sum(1 for f in fl if covered_by_fnspans(f, fn_spans))
                    c_sd = sum(1 for f in fl if covered_by_fnspans(f, seed_spans))
                    acc("codedb", loc, b, c_cdb, tot)
                    acc("whole-file-grep", loc, b, c_wf, tot)
                    acc("function-grep", loc, b, c_fn, tot)
                    acc("seed-only", loc, b, c_sd, tot)

            run(["rm", "-rf", store])
            n_used += 1
            used_shas.append((sha, subj))
    finally:
        git(repo, "checkout", saved)
        log(f"restored {name} to {saved}")

    return {
        "name": name,
        "repo": repo,
        "n": n_used,
        "shas": used_shas,
        "agg": agg,
        "toks": toks,
        "loc_totals": loc_totals,
        "ra_failed": ra_failed,
    }


# --------------------------------------------------------------------------
# Reporting
# --------------------------------------------------------------------------
def pct(cov, tot):
    return f"{100.0 * cov / tot:5.1f}%" if tot else "  n/a"


def mean(xs):
    xs = [x for x in xs if x is not None]
    return sum(xs) / len(xs) if xs else 0.0


ARMS = ["codedb", "whole-file-grep", "function-grep", "seed-only"]


def render(results):
    lines = []
    p = lines.append
    p("# Stage-0 UNDERSTAND-axis coverage gate")
    p("")
    p("Model-free structural kill-gate. Each arm's served context is checked "
      "for **physical containment** of the coupling-neighborhood definitions "
      "N(task) the changed code depends on, stratified by locality, swept over "
      "token budgets. Ground truth = an independent rust-analyzer LSIF oracle.")
    p("")
    p("Coverage = covered facts / total facts (micro-averaged across tasks). "
      "Mean tokens = mean per-task served size for that arm at that budget.")
    p("")

    for res in results:
        name = res["name"]
        p(f"## {name}  (N={res['n']} tasks)")
        if res["ra_failed"] and res["n"] == 0:
            p("")
            p(f"**rust-analyzer LSIF FAILED for {name} — repo skipped.**")
            p("")
            continue
        p("")
        p("Tasks: " + ", ".join(f"`{s}` {j}" for s, j in res["shas"]))
        p("")
        lt = res["loc_totals"]
        tot_all = sum(lt.values()) or 1
        p("N(task) fact locality mix (union over tasks): "
          + ", ".join(f"{loc}={lt[loc]} ({100.0*lt[loc]/tot_all:.0f}%)"
                      for loc in LOCALITIES)
          + f"  | total facts={sum(lt.values())}")
        p("")
        # coverage tables per locality
        for loc in LOCALITIES:
            if lt[loc] == 0:
                p(f"### {loc}: no facts (nothing to cover)")
                p("")
                continue
            p(f"### {loc}  (facts={lt[loc]})")
            p("")
            header = "| budget | " + " | ".join(ARMS) + " |"
            sep = "|" + "---|" * (len(ARMS) + 1)
            p(header)
            p(sep)
            for b in BUDGETS:
                cells = []
                for arm in ARMS:
                    cov, tot = res["agg"].get((arm, loc, b), [0, 0])
                    cells.append(pct(cov, tot))
                p(f"| {b} | " + " | ".join(cells) + " |")
            p("")
        # token table
        p("### mean served tokens per arm")
        p("")
        p("| budget | " + " | ".join(ARMS) + " |")
        p("|" + "---|" * (len(ARMS) + 1))
        for b in BUDGETS:
            cells = [f"{mean(res['toks'].get((arm, b), [0])):.0f}" for arm in ARMS]
            p(f"| {b} | " + " | ".join(cells) + " |")
        p("")

    # ---- headline reads ----
    p("## Headline reads")
    p("")
    for res in results:
        if res["n"] == 0:
            continue
        name = res["name"]
        lt = res["loc_totals"]
        tot_all = sum(lt.values()) or 1
        cross_file = lt["cross_file_same_crate"]
        cross_crate = lt["cross_crate"]
        same = lt["same_file"]
        p(f"### {name}")
        # (a) cross_file coverage-per-token at each budget
        p("")
        p("**(a) cross_file_same_crate coverage-per-token "
          "(the axis verdict):**")
        p("")
        p("| budget | codedb cov | codedb tok | grep-file cov | grep-file tok "
          "| fn-grep cov | fn-grep tok |")
        p("|---|---|---|---|---|---|---|")
        for b in BUDGETS:
            cc, ctot = res["agg"].get(("codedb", "cross_file_same_crate", b), [0, 0])
            wc, wtot = res["agg"].get(("whole-file-grep", "cross_file_same_crate", b), [0, 0])
            fc, ftot = res["agg"].get(("function-grep", "cross_file_same_crate", b), [0, 0])
            ct = mean(res["toks"].get(("codedb", b), [0]))
            wt = mean(res["toks"].get(("whole-file-grep", b), [0]))
            ftk = mean(res["toks"].get(("function-grep", b), [0]))
            p(f"| {b} | {pct(cc,ctot)} | {ct:.0f} | {pct(wc,wtot)} | {wt:.0f} "
              f"| {pct(fc,ftot)} | {ftk:.0f} |")
        p("")
        # (b) how often cross-file
        p(f"**(b) how often is coupling cross-file at all:** "
          f"same_file={same} ({100.0*same/tot_all:.0f}%), "
          f"cross_file_same_crate={cross_file} ({100.0*cross_file/tot_all:.0f}%), "
          f"cross_crate={cross_crate} ({100.0*cross_crate/tot_all:.0f}%). "
          + ("Coupling is mostly SAME-FILE here -> the graph buys little on "
             "this repo." if same >= (cross_file + cross_crate)
             else "A real share of coupling is CROSS-boundary -> the graph "
                  "has something to resolve."))
        p("")
        # (c) cross_crate
        if cross_crate:
            cc4, cct4 = res["agg"].get(("codedb", "cross_crate", 8000), [0, 0])
            p(f"**(c) cross_crate coverage (expected ~0):** codedb "
              f"{pct(cc4,cct4)} at B=8000 over {cross_crate} facts — codedb "
              f"indexes only the repo, so stdlib/registry defs are structurally "
              f"out of reach. A real, stated limitation.")
        else:
            p("**(c) cross_crate coverage:** no cross_crate facts observed.")
        p("")

    p("## Caveats")
    p("")
    p("- **Small N.** ~6 tasks/repo; single-budget-per-point, budgets swept.")
    p("- **Oracle macro noise.** rust-analyzer macro expansion can attribute "
      "coupling facts to generated spans; a source of both false + missed "
      "facts in N(task).")
    p("- **cross_crate is uncoverable by construction** for every repo-only "
      "arm (codedb + both greps index only the repo); reported, not scored "
      "against codedb.")
    p("- **same_file favors whole-file-grep** structurally (dumping the file "
      "trivially contains same-file defs).")
    p("- codedb seeds from the commit-subject text (its real native "
      "content-grep serve path), identical task input to the grep arms.")
    p("")

    return "\n".join(lines)


def main():
    results = []
    repos = list(REPOS)
    for spec in repos:
        if not os.path.isdir(spec["dir"]):
            log(f"skip missing repo {spec['dir']}")
            continue
        try:
            res = process_repo(spec["name"], spec["dir"])
        except Exception as ex:  # noqa: BLE001
            log(f"REPO {spec['name']} crashed: {ex}")
            import traceback
            traceback.print_exc(file=sys.stderr)
            res = {"name": spec["name"], "repo": spec["dir"], "n": 0,
                   "shas": [], "agg": {}, "toks": {},
                   "loc_totals": {loc: 0 for loc in LOCALITIES},
                   "ra_failed": True}
        results.append(res)
        # ripgrep fallback if RA totally failed
        if spec["name"] == "ripgrep" and res["n"] == 0:
            for fb in FALLBACKS:
                if os.path.isdir(fb):
                    fbname = os.path.basename(fb).replace("bench-", "")
                    log(f"ripgrep RA failed; falling back to {fbname}")
                    try:
                        fbres = process_repo(fbname, fb)
                    except Exception as ex:  # noqa: BLE001
                        log(f"fallback {fbname} crashed: {ex}")
                        continue
                    results.append(fbres)
                    if fbres["n"] > 0:
                        break

    report = render(results)
    with open(REPORT_PATH, "w") as fh:
        fh.write(report)
    print(report)
    print(f"\n[report written to {REPORT_PATH}]", file=sys.stderr)


if __name__ == "__main__":
    main()
