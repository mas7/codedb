#!/usr/bin/env python3
"""Mechanism + question-quality check over an emitted Stage-1 bundle.

For each question, per locality, report:
  * def_present[arm]: does the arm's CONTEXT physically DECLARE the (anonymized)
    subject token — i.e. contain its definition? (regex: item-keyword + token)
  * contains[arm]: does the token appear at all in the arm's CONTEXT?
  * same_name_ok: do ALL FOUR choices declare the subject token? (the leak fix)
  * const_fn_mangled: any choice contains a malformed `const <id> fn`-style decl?

The decisive read is cross_file_same_crate: def_present[codedb] should be high
and def_present[function_grep] ~0 for the test to have power. Pure stdlib, no model.
"""
import hashlib
import json
import os
import re
import sys

ARMS = ["codedb", "whole_file_grep", "function_grep", "seed_only", "none"]
DECL = r"(?:fn|struct|enum|trait|union|type|const|static|mod|impl)"


def anon_token(name):
    return "Sym_" + hashlib.sha1(name.encode("utf-8")).hexdigest()[:6]


def context_of(prompt_text):
    m = re.search(r"--- CONTEXT ---\n(.*?)\n\n--- QUESTION ---",
                  prompt_text, re.S)
    return m.group(1) if m else ""


def choices_of(prompt_text):
    m = re.search(r"--- QUESTION ---\n.*?\n\n(.*)$", prompt_text, re.S)
    if not m:
        return []
    return [ln[3:] for ln in m.group(1).splitlines()
            if re.match(r"[A-D]\. ", ln)]


def main():
    bundle = sys.argv[1]
    with open(os.path.join(bundle, "manifest.json")) as fh:
        man = json.load(fh)
    anonymized = man.get("anonymized", False)

    # group records by qid
    byq = {}
    for r in man["records"]:
        byq.setdefault(r["qid"], {"name": r["name"], "loc": r["locality"],
                                  "gold": r["gold_letter"], "arms": {}})
        byq[r["qid"]]["arms"][r["arm"]] = r["prompt_path"]

    locs = ["cross_file_same_crate", "same_file", "cross_crate"]
    agg = {loc: {"n": 0, "same_name_ok": 0, "mangled": 0,
                 "def": {a: 0 for a in ARMS}, "has": {a: 0 for a in ARMS}}
           for loc in locs}

    for qid, q in byq.items():
        loc = q["loc"]
        if loc not in agg:
            continue
        # cross_crate names are NOT anonymized by design; others are.
        tok = anon_token(q["name"]) if (anonymized and loc != "cross_crate") \
            else q["name"]
        A = agg[loc]
        A["n"] += 1

        # read one arm's prompt to get the (shared) choices
        any_arm = q["arms"].get("none") or next(iter(q["arms"].values()))
        with open(any_arm) as fh:
            choices = choices_of(fh.read())
        decl_tok = re.compile(r"\b" + DECL + r"\s+" + re.escape(tok) + r"\b")
        same_name = all(re.search(r"\b" + re.escape(tok) + r"\b", c)
                        for c in choices) and len(choices) == 4
        A["same_name_ok"] += 1 if same_name else 0
        mangled = any(re.search(r"\bconst\s+\w+\s+(?:is_|iter|len|fn)\b", c)
                      or re.search(r"\b(?:const|static)\s+\w+\s+\w+\(", c)
                      for c in choices)
        A["mangled"] += 1 if mangled else 0

        for arm in ARMS:
            p = q["arms"].get(arm)
            if not p:
                continue
            with open(p) as fh:
                ctx = context_of(fh.read())
            if re.search(r"\b" + re.escape(tok) + r"\b", ctx):
                A["has"][arm] += 1
            if decl_tok.search(ctx):
                A["def"][arm] += 1

    print(f"bundle={bundle} anonymized={anonymized}")
    for loc in locs:
        A = agg[loc]
        n = A["n"] or 1
        print(f"\n== {loc}  (n={A['n']}) ==")
        print(f"  same_name_ok: {A['same_name_ok']}/{A['n']}  "
              f"mangled_choices: {A['mangled']}/{A['n']}")
        print("  DEF present in CONTEXT:  " + ", ".join(
            f"{a}={A['def'][a]}/{A['n']}({A['def'][a]/n:.0%})"
            for a in ["codedb", "function_grep", "whole_file_grep", "seed_only"]))
        print("  token appears (has):     " + ", ".join(
            f"{a}={A['has'][a]}/{A['n']}({A['has'][a]/n:.0%})"
            for a in ["codedb", "function_grep", "whole_file_grep", "seed_only"]))


if __name__ == "__main__":
    main()
