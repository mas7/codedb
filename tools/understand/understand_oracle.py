#!/usr/bin/env python3
"""Independent semantic-coupling oracle for a Rust "UNDERSTAND" benchmark.

Given a Rust repo checked out at some commit and a symbol S's location
(file + line span), compute S's true *coupling neighborhood* N(S): the set of
callees and types/traits that S depends on to be understood.

The oracle is deliberately INDEPENDENT of any tool under evaluation. It reads
ONLY two things:

  1. the repo source (to read the reference token text at a range), and
  2. a rust-analyzer LSIF dump of that repo (a semantic engine that runs
     `cargo check`, expands macros, and does real name resolution + type
     inference).

It NEVER reads the evaluated tool's output. That is the whole point: it is a
ground-truth oracle produced by a second, independent semantic engine.

LSIF recipe (rust-analyzer 1.96.0):
    RA=/path/to/rust-analyzer          # from the 1.96.0 toolchain component
    cd <repo> && "$RA" lsif . > graph.lsif 2>/dev/null

LSIF is JSONL. We use these labels:
  vertices: document(uri), range(start/end line/char), resultSet,
            hoverResult(result.contents), definitionResult
  edges:    contains(document -> ranges),
            next(range -> resultSet [-> resultSet ...]),
            textDocument/hover(resultSet -> hoverResult),
            textDocument/definition(resultSet -> definitionResult),
            item(definitionResult -> ranges, carries `document`)

Line convention: LSIF ranges are 0-based. The CLI / function args
(`start_line`, `end_line`, and the emitted `def_line`) are 1-based, matching
`git grep -n` and editor line numbers. Internally we convert.

Usage:
    python understand_oracle.py <repo_dir> <lsif_path> <file_rel> <start_line> <end_line>
    -> prints the coupling neighborhood as a JSON array.
"""

from __future__ import annotations

import json
import os
import re
import sys
from pathlib import Path
from urllib.parse import unquote

# A Rust declaration "signature" line, as it appears in a rust-analyzer hover's
# first ```rust``` fenced block. We only need to recognise the leading keyword.
_VIS = r"(?:pub(?:\s*\([^)]*\))?\s+)?"  # pub / pub(crate) / pub(in a::b) / (none)
_FN_MODS = r"(?:(?:async|const|unsafe|extern(?:\s+\"[^\"]*\")?|default)\s+)*"
FN_RE = re.compile(r"^" + _VIS + _FN_MODS + r"fn\s")
TYPE_RE = re.compile(r"^" + _VIS + r"(struct|enum|trait|union|type)\b")


def uri_to_path(uri: str) -> str:
    """Convert an LSIF `file://` document uri to an absolute filesystem path."""
    if uri.startswith("file://"):
        return unquote(uri[len("file://") :])
    return unquote(uri)


def extract_hover_text(contents) -> str:
    """Flatten an LSIF hoverResult `result.contents` payload to markdown text.

    `contents` may be a str, a {kind|language, value} object, or a list thereof.
    """
    if contents is None:
        return ""
    if isinstance(contents, str):
        return contents
    if isinstance(contents, dict):
        return contents.get("value", "") or ""
    if isinstance(contents, list):
        return "\n".join(extract_hover_text(c) for c in contents)
    return ""


def signature_of(hover_text: str):
    """Return the declaration signature line from hover markdown, or None.

    rust-analyzer hover markdown often has a leading ```rust``` block with the
    container path, then another with the actual declaration. We scan every
    fenced code line and return the first one that looks like a declaration.
    """
    if not hover_text:
        return None
    code_lines = []
    in_fence = False
    for ln in hover_text.splitlines():
        if ln.strip().startswith("```"):
            in_fence = not in_fence
            continue
        if in_fence:
            code_lines.append(ln)
    candidates = code_lines if code_lines else hover_text.splitlines()
    for ln in candidates:
        st = ln.strip()
        if not st:
            continue
        if FN_RE.match(st) or TYPE_RE.match(st):
            return st
    return None


def classify(signature: str):
    """Map a signature line to (kind, kind_word).

    fn... -> ("call", None); struct/enum/trait/union/type -> ("type", word).
    Returns None for anything else (locals, params, fields, modules, macros).
    """
    if FN_RE.match(signature):
        return ("call", None)
    m = TYPE_RE.match(signature)
    if m:
        return ("type", m.group(1))
    return None


def load_lsif(lsif_path: str) -> dict:
    """Stream-parse an LSIF dump into the maps the algorithm needs.

    Edges are collected independently of vertex ordering (LSIF does not
    guarantee a vertex precedes the edges that reference it), then resolved.
    """
    documents = {}       # doc id  -> uri
    ranges = {}          # range id -> (start_line, start_char, end_line, end_char)
    hovers = {}          # hoverResult id -> raw contents
    contains = []        # [(outV, [inVs])]  (document -> ranges, project -> docs)
    next_map = {}        # range/resultSet id -> resultSet id
    hover_of = {}        # resultSet/range id -> hoverResult id
    def_of = {}          # resultSet/range id -> definitionResult id
    items_by_def = {}    # definitionResult id -> [(range id, doc id)]

    with open(lsif_path, "r", encoding="utf-8", errors="replace") as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            try:
                o = json.loads(line)
            except json.JSONDecodeError:
                continue
            t = o.get("type")
            label = o.get("label")
            if t == "vertex":
                if label == "document":
                    documents[o["id"]] = o.get("uri", "")
                elif label == "range":
                    s = o.get("start", {})
                    e = o.get("end", {})
                    ranges[o["id"]] = (
                        s.get("line"),
                        s.get("character"),
                        e.get("line"),
                        e.get("character"),
                    )
                elif label == "hoverResult":
                    hovers[o["id"]] = o.get("result", {}).get("contents")
            elif t == "edge":
                if label == "contains":
                    contains.append((o.get("outV"), o.get("inVs", [])))
                elif label == "next":
                    next_map[o.get("outV")] = o.get("inV")
                elif label == "textDocument/hover":
                    hover_of[o.get("outV")] = o.get("inV")
                elif label == "textDocument/definition":
                    def_of[o.get("outV")] = o.get("inV")
                elif label == "item":
                    out_v = o.get("outV")
                    doc = o.get("document")
                    bucket = items_by_def.setdefault(out_v, [])
                    for r in o.get("inVs", []):
                        bucket.append((r, doc))

    # range -> its containing document (only for `contains` rooted at a document)
    range_doc = {}
    for out_v, in_vs in contains:
        if out_v in documents:
            for r in in_vs:
                range_doc[r] = out_v

    return {
        "documents": documents,
        "ranges": ranges,
        "hovers": hovers,
        "range_doc": range_doc,
        "next_map": next_map,
        "hover_of": hover_of,
        "def_of": def_of,
        "items_by_def": items_by_def,
    }


def _walk(start, edge_map: dict, next_map: dict, max_hops: int = 6):
    """Follow the `next` chain from `start`, returning the first `edge_map` hit.

    A range links to a resultSet via `next`; resultSets can themselves chain.
    hover/definition edges may sit on the range or any resultSet in the chain.
    """
    cur = start
    seen = set()
    for _ in range(max_hops):
        if cur is None or cur in seen:
            break
        seen.add(cur)
        if cur in edge_map:
            return edge_map[cur]
        cur = next_map.get(cur)
    return None


def coupling_neighborhood(repo_dir, lsif_path, file_rel, start_line, end_line):
    """Compute S's coupling neighborhood.

    Args:
        repo_dir:  path to the repo checkout (root that owns Cargo.toml).
        lsif_path: path to the rust-analyzer LSIF dump for that checkout.
        file_rel:  S's file, relative to repo_dir (e.g. "src/error.rs").
        start_line, end_line: S's inclusive line span, 1-based.

    Returns:
        list of fact dicts, each:
          {kind: "call"|"type", name, def_file, def_line, signature, locality
           [, kind_word]}
        where locality is one of same_file / cross_file_same_crate / cross_crate.
        Facts the oracle cannot resolve (no definition/hover, non-decl hover) are
        excluded rather than guessed.
    """
    repo_dir = os.path.realpath(repo_dir)
    g = load_lsif(lsif_path)

    # doc id -> absolute filesystem path
    doc_path = {did: uri_to_path(uri) for did, uri in g["documents"].items()}

    target_abs = os.path.realpath(os.path.join(repo_dir, file_rel))
    target_docs = {
        did for did, p in doc_path.items() if os.path.realpath(p) == target_abs
    }
    if not target_docs:
        raise SystemExit(
            f"file_rel {file_rel!r} not found among LSIF documents "
            f"(looked for {target_abs})"
        )

    s0 = start_line - 1  # 1-based CLI -> 0-based LSIF
    e0 = end_line - 1

    # All ranges inside S's span, within S's file.
    in_span = []
    for rid, (sl, sc, el, ec) in g["ranges"].items():
        if sl is None:
            continue
        if g["range_doc"].get(rid) in target_docs and s0 <= sl <= e0:
            in_span.append((rid, sl, sc, el, ec))

    # Source lines of S's file, to recover the reference token text (the "name").
    try:
        src_lines = Path(target_abs).read_text(errors="replace").splitlines()
    except OSError:
        src_lines = []

    facts = {}  # (kind, def_file, def_line0) -> fact
    for rid, sl, sc, el, ec in in_span:
        def_id = _walk(rid, g["def_of"], g["next_map"])
        if def_id is None:
            continue
        items = g["items_by_def"].get(def_id)
        if not items:
            continue
        def_range_id, def_doc_id = items[0]
        drange = g["ranges"].get(def_range_id)
        def_p = doc_path.get(def_doc_id)
        if drange is None or def_p is None:
            continue
        def_line0 = drange[0]

        # Locality relative to S's file.
        def_abs = os.path.realpath(def_p)
        try:
            inside = os.path.commonpath([def_abs, repo_dir]) == repo_dir
        except ValueError:
            inside = False
        if inside:
            def_file = os.path.relpath(def_abs, repo_dir)
            locality = "same_file" if def_abs == target_abs else "cross_file_same_crate"
        else:
            def_file = def_abs
            locality = "cross_crate"

        # Skip S's own declaration (the decl name sits on the span's first line).
        if locality == "same_file" and def_line0 == s0:
            continue

        # Hover -> signature -> classification.
        hov_id = _walk(rid, g["hover_of"], g["next_map"])
        signature = signature_of(extract_hover_text(g["hovers"].get(hov_id)))
        if not signature:
            continue
        c = classify(signature)
        if c is None:
            continue
        kind, kind_word = c

        # Reference token text as written in S (the "name").
        name = ""
        if 0 <= sl < len(src_lines):
            row = src_lines[sl]
            name = (row[sc:ec] if ec is not None else row[sc:]).strip()

        key = (kind, def_file, def_line0)
        if key in facts:
            continue
        fact = {
            "kind": kind,
            "name": name,
            "def_file": def_file,
            "def_line": def_line0 + 1,  # 0-based LSIF -> 1-based output
            "signature": signature,
            "locality": locality,
        }
        if kind == "type":
            fact["kind_word"] = kind_word
        facts[key] = fact

    # Stable, human-friendly ordering.
    order = {"same_file": 0, "cross_file_same_crate": 1, "cross_crate": 2}
    return sorted(
        facts.values(),
        key=lambda fdict: (order.get(fdict["locality"], 3), fdict["def_file"], fdict["def_line"]),
    )


def main(argv):
    if len(argv) != 6:
        sys.stderr.write(
            "usage: understand_oracle.py <repo_dir> <lsif_path> <file_rel> "
            "<start_line> <end_line>\n"
        )
        return 2
    repo_dir, lsif_path, file_rel, start_line, end_line = argv[1:]
    facts = coupling_neighborhood(
        repo_dir, lsif_path, file_rel, int(start_line), int(end_line)
    )
    print(json.dumps(facts, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
