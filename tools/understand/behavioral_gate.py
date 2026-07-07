#!/usr/bin/env python3
"""Stage-1 UNDERSTAND-axis *behavioral* gate — the deterministic (model-free) half.

Stage 0 proved each arm's served context PHYSICALLY CONTAINS the cross-file
coupling definitions the changed code depends on. Stage 1 asks the next
question: does that physical coverage translate into COMPREHENSION? Give a model
ONLY one arm's context packet plus a multiple-choice question whose correct
answer is a real cross-file dependency's signature, and measure per-arm accuracy.

This module builds the deterministic EVALUATION BUNDLE only. It makes ZERO
model/LLM calls. It emits:

  * <out>/prompts/<task>__<qid>__<arm>.txt  — one sealed test-taker prompt per
    (question x arm), plus a no-context control arm `none`.
  * <out>/manifest.json                     — one record per emitted prompt +
    top-level metadata; the orchestrator reads this, runs each prompt through a
    sealed model, and scores answer == gold_letter.
  * <out>/sample_questions.md               — the first 8 questions in full, for
    human eyeballing of question quality.

Ground truth is the independent rust-analyzer LSIF oracle
(`understand_oracle.coupling_neighborhood`), never any arm's output. All machinery
(repo reset, LSIF, changed-symbol scan, oracle neighborhood, the four arm packet
builders, the codedb store build, the token estimator) is imported verbatim from
`coverage_gate.py` (Stage 0). Question and choice generation is FULLY
DETERMINISTIC given repo+commit: no `random`, no wall-clock.

Usage:
    python behavioral_gate.py --repo anyhow --budget 4000 --out <dir> [--tasks N]

Pure Python 3 stdlib. Restores each repo to its original git ref on exit.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.realpath(__file__)))

# Everything below is reused verbatim from the Stage-0 harness. `build_codedb_store`
# is the only piece we had to expose (it was inline in Stage-0's `process_repo`);
# that refactor preserves Stage-0 behaviour.
from coverage_gate import (  # noqa: E402
    _FILE_CACHE,
    LOCALITIES,
    N_TASKS,
    REPOS,
    TMP,
    build_codedb_store,
    discover_tasks,
    ensure_lsif,
    est_tokens_bytes,
    file_model,
    functiongrep_arm,
    git,
    grep_matches,
    log,
    neighborhood,
    run,
    run_codedb,
    seedonly_arm,
    seeds_for_task,
    tokenize_subject,
    wholefile_arm,
)

# --------------------------------------------------------------------------
# Constants
# --------------------------------------------------------------------------
# The bundle's arm names (underscore form the manifest uses; the no-context
# control `none` is appended).
ARMS = ["codedb", "whole_file_grep", "function_grep", "seed_only", "none"]

INSTRUCTION = (
    "You are given some Rust source context and a multiple-choice question. "
    "Answer using ONLY the provided context. Do not use outside knowledge. "
    "Respond with exactly one character: the letter (A, B, C, or D) of the best "
    "answer, and nothing else."
)

LETTERS = "ABCD"


# --------------------------------------------------------------------------
# Packet rendering: turn each arm's surfaced-definition set into the exact text
# a model would see, and estimate its token cost with Stage-0's estimator.
# --------------------------------------------------------------------------
def _read_text(repo, rel):
    """Read the current (checked-out) text of `rel`, or None."""
    try:
        with open(os.path.join(repo, rel), "r", encoding="utf-8",
                  errors="replace") as fh:
            return fh.read()
    except OSError:
        return None


def _read_bytes(repo, rel):
    """Read the current (checked-out) bytes of `rel`, or None."""
    try:
        with open(os.path.join(repo, rel), "rb") as fh:
            return fh.read()
    except OSError:
        return None


def _slice_lines(text, s, e):
    """Return the 1-based inclusive line span [s, e] of `text`."""
    lines = text.splitlines()
    if s < 1:
        s = 1
    return "\n".join(lines[s - 1:e])


def render_spans(repo, spans):
    """Render a {rel: set((s, e))} span map to a single text blob."""
    parts = []
    for rel in sorted(spans):
        text = _read_text(repo, rel)
        if text is None:
            continue
        for s, e in sorted(spans[rel]):
            if s < 1 or e < 1:
                continue
            body = _slice_lines(text, s, e)
            parts.append(f"// file: {rel} (lines {s}-{e})\n{body}")
    return "\n\n".join(parts)


def render_files(repo, files):
    """Render a set of whole files to a single text blob."""
    parts = []
    for rel in sorted(files):
        text = _read_text(repo, rel)
        if text is None:
            continue
        parts.append(f"// file: {rel} (whole file)\n{text.rstrip()}")
    return "\n\n".join(parts)


def render_codedb_items(repo, items):
    """Render codedb's served items to the EXACT text codedb serves.

    codedb packs each item in one of two modes and its own token accounting
    (`used_tokens`) reflects that:
      * `Signature` — surface only the declaration line (`text`, e.g. `impl
        Error`); the full body is NOT served. Rendering the byte_range here
        would wrongly re-inflate a 3-token stub to its whole (25k-byte) body.
      * `FullBody`  — surface the exact `byte_range` slice of the file.
    """
    parts = []
    for it in items or []:
        rel = it.get("file")
        if not rel:
            continue
        np = it.get("name_path", "")
        if it.get("mode") == "Signature":
            sig = it.get("text") or ""
            hdr = f"// file: {rel}"
            if np:
                hdr += f"  name_path={np}"
            hdr += "  (signature only)"
            parts.append(f"{hdr}\n{sig}")
            continue
        # FullBody (or an unknown mode): the exact byte slice codedb serves.
        br = it.get("byte_range") or [0, 0]
        b0, b1 = br[0], br[1]
        raw = _read_bytes(repo, rel)
        if raw is None or b1 <= b0:
            continue
        body = raw[b0:b1].decode("utf-8", errors="replace")
        s = it.get("line_start", 0)
        e = it.get("line_end", 0)
        hdr = f"// file: {rel} (lines {s}-{e})"
        if np:
            hdr += f"  name_path={np}"
        parts.append(f"{hdr}\n{body}")
    return "\n\n".join(parts)


def packet_tokens(blob):
    """Token estimate for a rendered packet blob (Stage-0's estimator)."""
    return est_tokens_bytes(len(blob.encode("utf-8")))


# --------------------------------------------------------------------------
# Consistent anonymization + matched-budget truncation (both deterministic).
#
# Anonymization defeats a MEMORIZATION win: every repo-defined symbol name is
# rewritten to an opaque, per-repo-stable `Sym_<sha1[:6]>` token so a model
# gains nothing from having seen the crate, while std/core identifiers and Rust
# keywords/punctuation are left intact (so the code stays readable). Budget
# truncation defeats a VOLUME win: every arm is capped to `budget` tokens so
# whole_file_grep's 9k-43k-token dumps cannot beat codedb on sheer context size.
# --------------------------------------------------------------------------
def build_anon_map(tasks):
    """Build the repo-wide `name -> Sym_<sha1[:6]>` anonymization map.

    R = the set of REPO-DEFINED symbol names the oracle knows: every `name`
    across every task's facts whose locality is same_file or
    cross_file_same_crate. `cross_crate` facts are deliberately EXCLUDED — their
    names are std/registry identifiers (`Option`, `Box`, `String`, `PathBuf`, …)
    that must survive un-anonymized so the code stays readable (and so the
    cross_crate MC subjects, which no repo-only arm can define, aren't disguised
    as if codedb could). This is the same fact set `run_gate`'s distractor pool
    is drawn from, filtered to the repo-local strata.

    The map is GLOBAL per repo (same symbol -> same token in packet, stem, and
    choices) and fully deterministic: the token is derived from sha1(name), no
    randomness. Returns (anon_map, ordered_names) where `ordered_names` is sorted
    longest-first so whole-word replacement never corrupts a shorter name nested
    in a longer one.
    """
    names = set()
    for t in tasks:
        for f in t["facts"]:
            nm = f.get("name")
            if nm and f.get("locality") != "cross_crate":
                names.add(nm)
    anon_map = {
        nm: "Sym_" + hashlib.sha1(nm.encode("utf-8")).hexdigest()[:6]
        for nm in names
    }
    ordered = sorted(names, key=lambda s: (-len(s), s))
    return anon_map, ordered


def anonymize_text(text, anon_map, ordered_names):
    """Whole-word-replace every name in the map, longest-first (see build_anon_map).

    Used for the stem subject and choice strings (pure signature/name text with
    no file paths). Deterministic; a no-op if the map is empty.
    """
    if not text or not anon_map:
        return text
    for name in ordered_names:
        text = re.sub(r"\b" + re.escape(name) + r"\b", anon_map[name], text)
    return text


def anonymize_packet(text, anon_map, ordered_names):
    """Anonymize a rendered arm packet, PROTECTING `// file:` path headers.

    The rendered string is anonymized uniformly (so codedb's `name_path=` headers
    and grep's code bodies are disguised the same way) EXCEPT the real file path
    in each `// file: <path> …` header, which is left intact per spec. A header's
    `name_path=` tail (a symbol path) is still anonymized; a header without one
    (grep's `// file: rel (lines s-e)` / `(whole file)`) is left untouched.
    """
    if not text or not anon_map:
        return text
    out = []
    for line in text.split("\n"):
        if line.startswith("// file:"):
            idx = line.find("name_path=")
            if idx == -1:
                out.append(line)  # pure path header -> keep real path verbatim
            else:
                out.append(line[:idx]
                           + anonymize_text(line[idx:], anon_map, ordered_names))
        else:
            out.append(anonymize_text(line, anon_map, ordered_names))
    return "\n".join(out)


def budget_truncate(text, budget):
    """Line-aligned truncation of a packet to at most `budget` tokens.

    Accumulates lines in the arm's own reading order while the running estimate
    stays <= budget, drops the rest, and appends a `// [truncated at budget]`
    marker iff anything was dropped. Deterministic; a no-op if already under
    budget or empty.
    """
    if not text or packet_tokens(text) <= budget:
        return text
    lines = text.split("\n")
    kept = []
    acc = ""
    for ln in lines:
        cand = ln if not kept else acc + "\n" + ln
        if packet_tokens(cand) <= budget:
            kept.append(ln)
            acc = cand
        else:
            break
    if len(kept) == len(lines):
        return text
    return "\n".join(kept) + "\n// [truncated at budget]"


# --------------------------------------------------------------------------
# Question generation (deterministic, model-free)
# --------------------------------------------------------------------------
def make_qid(name, signature):
    """Stable, filesystem-safe id for a (name, signature) question."""
    slug = re.sub(r"[^A-Za-z0-9_]", "_", name)[:24] or "sym"
    h = hashlib.sha1(signature.encode("utf-8")).hexdigest()[:8]
    return f"{slug}_{h}"


# Matches a Rust item's declared identifier: the token right after the item
# keyword (`fn foo`, `struct Foo`, `pub(crate) enum Bar`, `type Baz = ...`).
_DECL_RE = re.compile(
    r"\b(fn|struct|enum|trait|union|type|const|static|mod)\s+"
    r"([A-Za-z_][A-Za-z0-9_]*)"
)


def _rename_decl(sig, new_name):
    """Rewrite the FIRST declared identifier in a Rust signature to `new_name`.

    Returns the rewritten signature, or None if no declared identifier is found
    (so the caller can skip an un-renamable candidate). This is what lets a
    distractor keep a *real* contract (params/return/qualifiers of some other
    symbol) while declaring the queried name, defeating the name-match leak.
    """
    m = _DECL_RE.search(sig)
    if not m:
        return None
    s, e = m.span(2)
    return sig[:s] + new_name + sig[e:]


def pick_distractors(gold_name, gold_kind, gold_sig, pool):
    """Deterministically choose 3 same-name distractor choices for an MC question.

    Each distractor is a REAL signature of a *different* symbol whose declared
    identifier is renamed to `gold_name`. So all four choices declare the same
    name and the answer CANNOT be picked by string-matching the queried name
    against the choices — the model must actually know `gold_name`'s contract
    (params / return type / qualifiers), which lives only in its definition.
    That is precisely what makes the packet (codedb surfaces the cross-file def;
    grep does not) decisive rather than the stem.

    Prefer same-`kind` (call vs type) source signatures so distractors are
    plausible; fall back to the other kind only if fewer than 3 same-kind exist.
    Selection is deterministic but *varied per question* via a stable hash of the
    gold's identity (no `random`, no wall-clock). Returns `(distractors, t)` where
    `t` (0..3) is the slot the gold occupies among the 4 choices, or None if the
    repo cannot supply 3 distinct renamed distractors that differ from the gold.
    """
    same = sorted({
        d["signature"] for d in pool
        if d["kind"] == gold_kind
        and d["name"] != gold_name
        and d["signature"] != gold_sig
    })
    other = sorted({
        d["signature"] for d in pool
        if d["kind"] != gold_kind
        and d["name"] != gold_name
        and d["signature"] != gold_sig
    })
    candidates = same if len(same) >= 3 else same + [s for s in other if s not in same]
    n = len(candidates)
    if n == 0:
        return None
    seed = int(hashlib.sha1((gold_name + "\x00" + gold_sig).encode("utf-8"))
               .hexdigest(), 16)

    # Rotate the candidate order deterministically for per-question variety, then
    # rename each to `gold_name` and keep the first 3 distinct results that
    # differ from the gold (renaming can collapse a distractor onto the gold if
    # they differed only by name — those are dropped).
    off = seed % n
    chosen = []
    seen = {gold_sig}
    for i in range(n):
        raw = candidates[(off + i) % n]
        ren = _rename_decl(raw, gold_name)
        if ren is None or ren in seen:
            continue
        seen.add(ren)
        chosen.append(ren)
        if len(chosen) == 3:
            break
    if len(chosen) < 3:
        return None
    # Gold's target slot; since seed is uniform this spreads the gold letter
    # evenly across A/B/C/D across the question set.
    t = seed % 4
    return chosen, t


def build_questions(tasks, pool):
    """Build the deduped, deterministically-ordered question list for a repo.

    `tasks` is the per-task record list (in commit order); `pool` is every fact
    across all tasks (the distractor source). Questions are deduped by
    (name, signature) across the repo and ordered by (task, oracle fact order).
    Returns (questions, n_skipped).
    """
    questions = []
    seen = set()
    skipped = 0
    for t in tasks:
        for f in t["facts"]:
            name = f.get("name", "")
            sig = f.get("signature", "")
            if not name or not sig:
                continue
            qkey = (name, sig)
            if qkey in seen:
                continue
            seen.add(qkey)
            picked = pick_distractors(name, f["kind"], sig, pool)
            if picked is None:
                skipped += 1
                log(f"   [q-skip] <3 distractors for name={name!r} "
                    f"kind={f['kind']} (task {t['sha'][:12]})")
                continue
            distractors, gold_slot = picked
            # All four choices declare `name`; the gold sits at `gold_slot`.
            choices = list(distractors)
            choices.insert(gold_slot, sig)
            gold_idx = gold_slot
            questions.append({
                "qid": make_qid(name, sig),
                "task": t["sha"][:12],
                "subject": t["subject"],
                "name": name,
                "kind": f["kind"],
                "locality": f["locality"],
                "def_file": f["def_file"],
                "def_line": f["def_line"],
                "signature": sig,
                "choices": choices,
                "gold_idx": gold_idx,
                "gold_letter": LETTERS[gold_idx],
            })
    return questions, skipped


def stem_for(q):
    # `stem_name` / `choices_display` carry the anonymized text when anonymization
    # is on; they fall back to the raw fields so `--no-anonymize` is byte-identical.
    return (
        f"In this change, the code depends on a symbol named "
        f"`{q.get('stem_name', q['name'])}` "
        f"(a {q['kind']}). What is its definition/signature?"
    )


def sealed_prompt(q, packet_text):
    """Assemble the sealed test-taker prompt: instruction + context + question."""
    body = packet_text if packet_text else "(no context provided)"
    choices = q.get("choices_display", q["choices"])
    choice_lines = "\n".join(
        f"{LETTERS[i]}. {c}" for i, c in enumerate(choices)
    )
    return (
        f"{INSTRUCTION}\n\n"
        f"--- CONTEXT ---\n{body}\n\n"
        f"--- QUESTION ---\n{stem_for(q)}\n\n"
        f"{choice_lines}\n"
    )


# --------------------------------------------------------------------------
# Per-task processing (reuses Stage-0 machinery end to end)
# --------------------------------------------------------------------------
def process_task(repo, sha, subject, budget):
    """Reset to parent, run oracle + all arm packet builders for one commit.

    Returns a task record {sha, subject, parent, facts, packets:{arm:{text,tokens}}}
    or None to skip. Assumes the caller has already checked out `parent`.
    """
    parent = git(repo, "rev-parse", f"{sha}^").stdout.strip()
    if not parent:
        return None
    log(f"\n-- task {sha} :: {subject}")
    co = git(repo, "checkout", parent)
    if co.returncode != 0:
        log(f"   checkout parent failed: {co.stderr.strip()[:120]}")
        return None
    _FILE_CACHE.clear()

    seeds = seeds_for_task(repo, parent, sha)
    if not seeds:
        log("   no seeds (no enclosing items in parent) -> skip")
        return None
    log(f"   seeds S: {len(seeds)}")

    lsif, err = ensure_lsif(repo, parent)
    if lsif is None:
        log(f"   LSIF failed: {err} -> skip")
        return None

    facts, ofail = neighborhood(repo, lsif, seeds)
    if not facts:
        log(f"   empty N(task) (oracle_fail={ofail}) -> skip")
        return None
    by_loc = {loc: sum(1 for f in facts if f["locality"] == loc)
              for loc in LOCALITIES}
    log("   N(task): " + ", ".join(f"{loc}={by_loc[loc]}" for loc in LOCALITIES)
        + f" (oracle_fail={ofail})")

    # ---- arm packets at the fixed budget ----
    store = os.path.join(TMP, f"u_store_{parent[:12]}")
    codedb_ok, ex, rs = build_codedb_store(store, repo, parent)
    if not codedb_ok:
        log(f"   codedb extract/resolve failed "
            f"(ex={ex.returncode} rs={rs.returncode})")
    items = None
    if codedb_ok:
        items, _ct = run_codedb(store, repo, parent, subject, budget)

    tokens = tokenize_subject(subject)
    matches = grep_matches(repo, tokens)
    log(f"   subject tokens={tokens} grep files={len(matches)}")

    wf_files, _wt = wholefile_arm(repo, matches, budget)
    fn_spans, _ft = functiongrep_arm(repo, matches, budget)
    seed_spans = seedonly_arm(seeds)

    codedb_text = render_codedb_items(repo, items)
    wf_text = render_files(repo, wf_files)
    fn_text = render_spans(repo, fn_spans)
    seed_text = render_spans(repo, seed_spans)

    packets = {
        "codedb": {"text": codedb_text, "tokens": packet_tokens(codedb_text)},
        "whole_file_grep": {"text": wf_text, "tokens": packet_tokens(wf_text)},
        "function_grep": {"text": fn_text, "tokens": packet_tokens(fn_text)},
        "seed_only": {"text": seed_text, "tokens": packet_tokens(seed_text)},
        "none": {"text": "", "tokens": 0},
    }
    log("   packet tokens: " + ", ".join(
        f"{a}={packets[a]['tokens']}" for a in ARMS if a != "none"))

    run(["rm", "-rf", store])
    return {
        "sha": sha,
        "subject": subject,
        "parent": parent,
        "facts": facts,
        "packets": packets,
    }


# --------------------------------------------------------------------------
# Emit
# --------------------------------------------------------------------------
def emit_bundle(out, repo_name, budget, tasks, questions,
                anonymize=False, anon_map_size=0, budget_cap=False):
    prompts_dir = os.path.join(out, "prompts")
    os.makedirs(prompts_dir, exist_ok=True)

    task_by_sha = {t["sha"][:12]: t for t in tasks}
    records = []
    for q in questions:
        task_rec = task_by_sha[q["task"]]
        for arm in ARMS:
            packet_text = task_rec["packets"][arm]["text"]
            prompt = sealed_prompt(q, packet_text)
            fname = f"{q['task']}__{q['qid']}__{arm}.txt"
            ppath = os.path.join(prompts_dir, fname)
            with open(ppath, "w", encoding="utf-8") as fh:
                fh.write(prompt)
            records.append({
                "task": q["task"],
                "qid": q["qid"],
                "arm": arm,
                "locality": q["locality"],
                "gold_letter": q["gold_letter"],
                "prompt_path": os.path.realpath(ppath),
                "subject_symbol": q["subject"],
                "name": q["name"],
                "def_file": q["def_file"],
                "def_line": q["def_line"],
            })

    manifest = {
        "repo": repo_name,
        "budget": budget,
        "n_tasks": len(tasks),
        "n_questions": len(questions),
        "arms": ARMS,
        "records": records,
    }
    # New controls are recorded only when active, so `--no-anonymize
    # --no-budget-cap` reproduces the original manifest byte-for-byte.
    if anonymize:
        manifest["anonymized"] = True
        manifest["anon_map_size"] = anon_map_size
    if budget_cap:
        manifest["budget_capped"] = True
    mpath = os.path.join(out, "manifest.json")
    with open(mpath, "w", encoding="utf-8") as fh:
        json.dump(manifest, fh, indent=2)
    return mpath, records


def emit_sample(out, questions, n=8):
    lines = []
    p = lines.append
    p(f"# Stage-1 sample questions (first {min(n, len(questions))} of "
      f"{len(questions)})")
    p("")
    p("Human-review checklist per question: (a) do ALL FOUR choices declare the "
      "queried name (so the answer can't be picked by name-matching the stem)? "
      "(b) are the distractors plausible (real contracts of other symbols, "
      "renamed)? (c) do cross_file questions really point at another file? The "
      "gold differs from the distractors only in its contract "
      "(params/return/qualifiers), so the answer requires having READ the "
      "definition. The `none` (no-context) arm measures residual guessability "
      "(shape priors / memorization); the decisive signal is codedb minus grep "
      "on the cross_file stratum. Gold choice is flagged.")
    p("")
    for i, q in enumerate(questions[:n], 1):
        p(f"## Q{i}  [{q['locality']}]  task=`{q['task']}`  "
          f"def_file=`{q['def_file']}`:{q['def_line']}")
        p("")
        p(f"**Stem:** {stem_for(q)}")
        p("")
        for j, c in enumerate(q.get("choices_display", q["choices"])):
            mark = "  **<- GOLD**" if j == q["gold_idx"] else ""
            p(f"- {LETTERS[j]}. `{c}`{mark}")
        p("")
        p(f"**Gold letter:** {q['gold_letter']}")
        p("")
    spath = os.path.join(out, "sample_questions.md")
    with open(spath, "w", encoding="utf-8") as fh:
        fh.write("\n".join(lines))
    return spath


# --------------------------------------------------------------------------
# Driver
# --------------------------------------------------------------------------
def resolve_repo(name):
    for spec in REPOS:
        if spec["name"] == name:
            return spec["dir"]
    return None


def _mean(xs):
    xs = [x for x in xs if x is not None]
    return sum(xs) / len(xs) if xs else 0.0


def run_gate(repo_name, repo_dir, budget, out, want,
             anonymize=True, budget_cap=True):
    saved = git(repo_dir, "rev-parse", "--abbrev-ref", "HEAD").stdout.strip()
    if saved == "HEAD":
        saved = git(repo_dir, "rev-parse", "HEAD").stdout.strip()
    log(f"saved ref: {saved}")

    tasks = []
    try:
        candidates = discover_tasks(repo_dir, want)
        for sha, subj in candidates:
            if len(tasks) >= want:
                break
            rec = process_task(repo_dir, sha, subj, budget)
            if rec is not None:
                tasks.append(rec)
    finally:
        git(repo_dir, "checkout", saved)
        log(f"restored {repo_name} to {saved}")

    if not tasks:
        log("no usable tasks -> nothing emitted")
        return None

    # Repo-wide distractor pool = every fact across every task.
    pool = [
        {"name": f["name"], "kind": f["kind"], "signature": f["signature"]}
        for t in tasks for f in t["facts"]
        if f.get("name") and f.get("signature")
    ]
    questions, n_skipped = build_questions(tasks, pool)
    log(f"\nquestions: {len(questions)} (skipped {n_skipped} for <3 distractors)")

    # ---- pre-transform token snapshot (rendered packet size, before controls) ----
    pre_tokens = {arm: [t["packets"][arm]["tokens"] for t in tasks] for arm in ARMS}

    # ---- (1) consistent anonymization ----
    anon_map, ordered = ({}, [])
    n_anon_dropped = 0
    if anonymize:
        anon_map, ordered = build_anon_map(tasks)
        log(f"anonymization: |R|={len(anon_map)} repo-defined symbols "
            f"(std/keywords left intact)")
        # Packets: anonymize the rendered string (paths protected).
        for t in tasks:
            for arm in ARMS:
                pkt = t["packets"][arm]
                pkt["text"] = anonymize_packet(pkt["text"], anon_map, ordered)
        # Questions: anonymize the stem subject + the 4 choices, then drop any
        # question whose gold choice is no longer distinct from all 3 distractors
        # (anonymization collapsed two REAL signatures onto one — rare, since
        # distinct repo symbols hash to distinct tokens).
        kept = []
        for q in questions:
            q["stem_name"] = anonymize_text(q["name"], anon_map, ordered)
            q["choices_display"] = [
                anonymize_text(c, anon_map, ordered) for c in q["choices"]
            ]
            gold = q["choices_display"][q["gold_idx"]]
            others = [c for j, c in enumerate(q["choices_display"])
                      if j != q["gold_idx"]]
            if gold in others:
                n_anon_dropped += 1
                log(f"   [anon-drop] gold collapsed onto a distractor for "
                    f"name={q['name']!r} qid={q['qid']}")
                continue
            kept.append(q)
        questions = kept
        log(f"anonymization dropped {n_anon_dropped} question(s) on "
            f"post-anon distinctness")

    # ---- (2) matched-budget truncation (after anonymization) ----
    # Cap the GREP arms to codedb's own rendered footprint per task, leaving
    # codedb (and none) untouched. This neutralizes whole_file_grep's volume
    # win WITHOUT clipping codedb's structural selection — every arm is judged
    # at the same token budget codedb actually spends. A fixed cap below
    # codedb's footprint (the earlier bug) destroyed the very cross-file defs
    # the test needs, handicapping codedb against itself.
    if budget_cap:
        for t in tasks:
            # codedb's footprint on its FINAL (post-anon) text is the cap.
            cap = packet_tokens(t["packets"]["codedb"]["text"])
            for arm in ("whole_file_grep", "function_grep", "seed_only"):
                pkt = t["packets"][arm]
                pkt["text"] = budget_truncate(pkt["text"], cap)

    # ---- recompute served tokens AFTER the controls (order: render -> anon ->
    #      truncate -> tokenize) so the manifest reflects what is actually served ----
    if anonymize or budget_cap:
        for t in tasks:
            for arm in ARMS:
                pkt = t["packets"][arm]
                pkt["tokens"] = packet_tokens(pkt["text"])
    post_tokens = {arm: [t["packets"][arm]["tokens"] for t in tasks] for arm in ARMS}

    os.makedirs(out, exist_ok=True)
    mpath, records = emit_bundle(
        out, repo_name, budget, tasks, questions,
        anonymize=anonymize, anon_map_size=len(anon_map), budget_cap=budget_cap,
    )
    spath = emit_sample(out, questions)

    # locality counts (over FINAL questions, post-drop)
    loc_counts = {loc: sum(1 for q in questions if q["locality"] == loc)
                  for loc in LOCALITIES}
    token_means = {arm: {"pre": _mean(pre_tokens[arm]),
                         "post": _mean(post_tokens[arm])} for arm in ARMS}
    return {
        "manifest": mpath,
        "sample": spath,
        "n_tasks": len(tasks),
        "n_questions": len(questions),
        "n_prompts": len(records),
        "n_skipped": n_skipped,
        "n_anon_dropped": n_anon_dropped,
        "anon_map_size": len(anon_map),
        "loc_counts": loc_counts,
        "token_means": token_means,
    }


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--repo", default="anyhow",
                    help="repo name (from coverage_gate.REPOS)")
    ap.add_argument("--budget", type=int, default=4000)
    ap.add_argument("--out", default=None,
                    help="output bundle dir (default: stage1_bundle_<repo>)")
    ap.add_argument("--tasks", type=int, default=N_TASKS)
    # Both controls default ON. With BOTH off the bundle is byte-identical to the
    # pre-control harness (no anonymization, no cap, no new manifest keys).
    ap.add_argument("--anonymize", dest="anonymize", action="store_true",
                    default=True,
                    help="rewrite repo-defined symbol names to Sym_<hash> "
                         "(default: on)")
    ap.add_argument("--no-anonymize", dest="anonymize", action="store_false",
                    help="disable anonymization (memorization control off)")
    ap.add_argument("--budget-cap", dest="budget_cap", action="store_true",
                    default=True,
                    help="cap every arm's packet at --budget tokens "
                         "(default: on)")
    ap.add_argument("--no-budget-cap", dest="budget_cap", action="store_false",
                    help="disable matched-budget truncation (volume control off)")
    args = ap.parse_args()

    repo_dir = resolve_repo(args.repo)
    if repo_dir is None or not os.path.isdir(repo_dir):
        log(f"repo {args.repo!r} not found / not a dir "
            f"(resolved={repo_dir})")
        return 2
    here = os.path.dirname(os.path.realpath(__file__))
    out = args.out or os.path.join(here, f"stage1_bundle_{args.repo}")

    log(f"===== Stage-1 behavioral gate: {args.repo} "
        f"(budget={args.budget}, tasks={args.tasks}, "
        f"anonymize={args.anonymize}, budget_cap={args.budget_cap}) =====")
    summary = run_gate(args.repo, repo_dir, args.budget, out, args.tasks,
                       anonymize=args.anonymize, budget_cap=args.budget_cap)
    if summary is None:
        return 1

    log("\n===== SUMMARY =====")
    log(f"repo={args.repo} budget={args.budget} "
        f"tasks={summary['n_tasks']} questions={summary['n_questions']} "
        f"prompts={summary['n_prompts']} (arms={len(ARMS)})")
    log("questions by locality: " + ", ".join(
        f"{loc}={summary['loc_counts'][loc]}" for loc in LOCALITIES))
    log(f"anonymized: {args.anonymize} (|R|={summary['anon_map_size']}), "
        f"anon-dropped={summary['n_anon_dropped']}; "
        f"budget_capped: {args.budget_cap}")
    log("served tokens by arm (pre -> post controls): " + ", ".join(
        f"{a}={summary['token_means'][a]['pre']:.0f}->"
        f"{summary['token_means'][a]['post']:.0f}"
        for a in ARMS if a != "none"))
    log(f"manifest: {summary['manifest']}")
    log(f"sample:   {summary['sample']}")
    print(json.dumps({
        "repo": args.repo,
        "budget": args.budget,
        "anonymize": args.anonymize,
        "budget_cap": args.budget_cap,
        "anon_map_size": summary["anon_map_size"],
        "n_tasks": summary["n_tasks"],
        "n_questions": summary["n_questions"],
        "n_prompts": summary["n_prompts"],
        "n_anon_dropped": summary["n_anon_dropped"],
        "loc_counts": summary["loc_counts"],
        "token_means": summary["token_means"],
        "manifest": summary["manifest"],
        "sample": summary["sample"],
    }, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
