#!/usr/bin/env python3
"""Deterministically subsample a Stage-1 bundle manifest into a run set.

Keeps ALL cross_file_same_crate questions (the decisive stratum) and a capped,
first-seen-order sample of same_file and cross_crate questions (negative
controls), emitting every arm record for each selected question. Fully
deterministic (first-seen order; no randomness). Rewrites each record to the
compact shape the run workflow consumes: {task, qid, arm, locality, gold,
prompt_path}.

Usage: python subsample.py <manifest.json> <out.json>
"""
import json
import sys

CAPS = {
    "same_file": 25,
    "cross_file_same_crate": 10**9,  # keep all
    "cross_crate": 15,
}


def main():
    manifest_path, out_path = sys.argv[1], sys.argv[2]
    with open(manifest_path) as fh:
        man = json.load(fh)
    records = man["records"]

    # qids in first-seen order + their locality
    order, loc_of = [], {}
    for r in records:
        q = r["qid"]
        if q not in loc_of:
            loc_of[q] = r["locality"]
            order.append(q)

    picked, count = [], {k: 0 for k in CAPS}
    for q in order:
        loc = loc_of[q]
        if count.get(loc, 0) < CAPS.get(loc, 0):
            picked.append(q)
            count[loc] = count.get(loc, 0) + 1
    picked_set = set(picked)

    run = [
        {
            "task": r["task"], "qid": r["qid"], "arm": r["arm"],
            "locality": r["locality"], "gold": r["gold_letter"],
            "prompt_path": r["prompt_path"],
        }
        for r in records if r["qid"] in picked_set
    ]
    with open(out_path, "w") as fh:
        json.dump({"repo": man["repo"], "budget": man["budget"],
                   "records": run}, fh, indent=2)

    by_loc = {}
    for q in picked:
        by_loc[loc_of[q]] = by_loc.get(loc_of[q], 0) + 1
    print(json.dumps({
        "n_questions": len(picked), "by_locality": by_loc,
        "n_records": len(run), "arms": man["arms"], "out": out_path,
    }, indent=2))


if __name__ == "__main__":
    main()
