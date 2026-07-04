#!/usr/bin/env python3
"""Pre-flight API verifier for inner-loop phase briefs.

The phase specs were authored BEFORE the code existed, so a task's example code
can reference a module/path that the built crates do not actually expose (e.g.
`codedb_memory::tier::Tier` when the ladder was built into `belief::Tier`). Left
unchecked, an implementer agent thrashes trying to make a wrong reference compile
and can stall for hours.

This script extracts every `use codedb_<crate>::...` from a brief's code and
checks that the DEEPEST MODULE in each path actually exists in the codedb source
(as a file, a `mod.rs`, or a `[pub] mod` declaration). It prints OK / FLAG per
distinct module path. Run it before launching a phase build and correct the brief
for anything FLAGGED.

Usage:  python3 verify_brief_api.py <brief.md> [<codedb_repo_root>]
Exit:   0 if all module paths resolve, 1 if any are FLAGGED.
"""
import os
import re
import sys


def crate_src_dir(root, crate_underscored):
    """codedb_memory -> <root>/crates/codedb-memory/src (or None if absent)."""
    d = os.path.join(root, "crates", crate_underscored.replace("_", "-"), "src")
    return d if os.path.isdir(d) else None


def module_exists(src_dir, mods):
    """True if the module chain `mods` (e.g. ['gate','evaluate']) resolves under src_dir.

    Accepts any of: a file <src>/m1/.../mk.rs, a <src>/m1/.../mk/mod.rs, or a
    `mod mk` / `pub mod mk` declaration anywhere in the crate (covers inline mods).
    """
    if not mods:
        return True  # `use crate::Type` — crate root item, nothing to check here
    leaf = mods[-1]
    # 1) direct file path for the full chain
    if os.path.isfile(os.path.join(src_dir, *mods) + ".rs"):
        return True
    # 2) mod.rs for the full chain
    if os.path.isfile(os.path.join(src_dir, *mods, "mod.rs")):
        return True
    # 3) a `mod <leaf>` declaration anywhere (inline or re-exported module)
    pat = re.compile(r"\bmod\s+" + re.escape(leaf) + r"\b")
    for dirpath, _dirs, files in os.walk(src_dir):
        for f in files:
            if f.endswith(".rs"):
                try:
                    if pat.search(open(os.path.join(dirpath, f), encoding="utf-8", errors="ignore").read()):
                        return True
                except OSError:
                    pass
    return False


def main():
    if len(sys.argv) < 2:
        print("usage: verify_brief_api.py <brief.md> [<codedb_repo_root>]")
        return 2
    brief = sys.argv[1]
    root = sys.argv[2] if len(sys.argv) > 2 else "/path/to/codedb"
    text = open(brief, encoding="utf-8", errors="ignore").read()

    # Collect every `use codedb_...;` (possibly spanning the `{...}` group).
    uses = re.findall(r"use\s+(codedb_[a-z_]+::[^;]+);", text)
    seen = set()
    flags = []
    checked = 0
    for u in uses:
        # Strip a trailing `::{ ... }` group; whatever precedes it is all modules.
        m = re.match(r"([a-zA-Z0-9_:]+)::\{", u)
        if m:
            path = m.group(1)          # everything before ::{ = module chain
            has_group = True
        else:
            path = u.strip()            # `crate::a::b::Item`
            has_group = False
        segs = path.split("::")
        crate = segs[0]
        rest = segs[1:]
        # If no `{...}`, the last segment is the imported ITEM; its module is the rest.
        mods = rest if has_group else rest[:-1]
        # Drop trailing PascalCase segments — those are types/consts, not modules
        # (Rust modules are snake_case). This avoids flagging `classify::Freshness`.
        while mods and mods[-1][:1].isupper():
            mods = mods[:-1]
        key = crate + "::" + "::".join(mods)
        if key in seen:
            continue
        seen.add(key)
        checked += 1
        src = crate_src_dir(root, crate)
        if src is None:
            flags.append(f"FLAG  {key}  (crate {crate} not found under {root}/crates)")
        elif not module_exists(src, mods):
            flags.append(f"FLAG  {key}  (module '{'::'.join(mods)}' not found in {crate})")
        else:
            print(f"OK    {key}")
    print(f"\nchecked {checked} distinct module paths; {len(flags)} flagged.")
    for f in flags:
        print("  " + f)
    return 1 if flags else 0


if __name__ == "__main__":
    sys.exit(main())
