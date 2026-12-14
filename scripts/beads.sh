#!/usr/bin/env bash
# Beads (bd) helper for agents working on this repo.
#
#   scripts/beads.sh setup   install bd if needed, load .beads/issues.jsonl,
#                            and print the bd workflow primer
#   scripts/beads.sh save    write the task graph back to .beads/issues.jsonl
#                            (run before every commit that changes beads)
#   scripts/beads.sh merge-driver BASE OURS THEIRS
#                            git merge driver for .beads/issues.jsonl (set up
#                            by `setup`, declared in .gitattributes)
#
# The committed .beads/issues.jsonl is the shared source of truth. Each clone
# keeps its own local Dolt database (git-ignored) built from that file.
set -euo pipefail

BD_VERSION="1.4.0"
cd "$(git rev-parse --show-toplevel)"

ensure_bd() {
  if command -v bd >/dev/null 2>&1; then return 0; fi
  if [ -n "${CLAUDE_CODE_REMOTE:-}" ] && command -v npm >/dev/null 2>&1; then
    npm install -g --silent "@beads/bd@${BD_VERSION}" >&2
  else
    echo "bd is not installed. Install it with 'brew install beads' or 'npm install -g @beads/bd'." >&2
    return 1
  fi
}

# Three-way merge of issues.jsonl by issue id, field by field: a field changed
# on one side only takes that side's value; a field changed on both sides
# takes the value from the side with the newer updated_at. An issue deleted
# on one side and untouched on the other is dropped. Output is sorted by id,
# like `save`.
merge_jsonl() {
  python3 - "$1" "$2" "$3" <<'PYEOF'
import json, sys
from datetime import datetime, timedelta, timezone
FMT = "%Y-%m-%dT%H:%M:%SZ"
def bump(*stamps):
    # One second past both sides and now, so bd import sees it as newer.
    t = datetime.now(timezone.utc).replace(microsecond=0, tzinfo=None)
    for st in stamps:
        try:
            t = max(t, datetime.strptime(st or "", FMT))
        except ValueError:
            pass
    return (t + timedelta(seconds=1)).strftime(FMT)
def load(path):
    out = {}
    with open(path, encoding="utf-8") as f:
        for line in f:
            if line.strip():
                rec = json.loads(line)
                out[rec["id"]] = rec
    return out
base, ours, theirs = (load(p) for p in sys.argv[1:4])
def merge(o, a, b):
    newer, older = (a, b) if a.get("updated_at", "") >= b.get("updated_at", "") else (b, a)
    out = {}
    for k in list(newer) + [k for k in older if k not in newer]:
        va, vb, vo = a.get(k), b.get(k), o.get(k)
        if va == vb or vb == vo:
            v = va
        elif va == vo:
            v = vb
        else:
            v = newer.get(k)
        if v is not None:
            out[k] = v
    out["updated_at"] = newer.get("updated_at")
    if out != a and out != b:
        # A blend of both sides: stamp it so `bd import` treats it as
        # newer than either clone's local copy.
        out["updated_at"] = bump(a.get("updated_at"), b.get("updated_at"))
    return out
merged = {}
for i in set(ours) | set(theirs):
    a, b, o = ours.get(i), theirs.get(i), base.get(i)
    if a and b:
        merged[i] = merge(o or {}, a, b)
    elif a or b:
        kept = a or b
        if o is None or kept != o:  # added, or changed on the side that kept it
            merged[i] = kept
with open(sys.argv[2], "w", encoding="utf-8") as f:
    for i in sorted(merged):
        f.write(json.dumps(merged[i], ensure_ascii=False, separators=(",", ":")) + "\n")
PYEOF
}

case "${1:-}" in
  merge-driver)
    merge_jsonl "$2" "$3" "$4"
    ;;
  setup)
    git config merge.beads-jsonl.name "beads issues.jsonl merge"
    git config merge.beads-jsonl.driver 'bash scripts/beads.sh merge-driver %O %A %B'
    ensure_bd || exit 0
    chmod 700 .beads
    if [ -d .beads/embeddeddolt ]; then
      # Existing clone: pick up beads that arrived through git pull/merge.
      bd import .beads/issues.jsonl >/dev/null
    else
      bd bootstrap >/dev/null
    fi
    if [ "${2:-}" = "--hook" ]; then bd prime --hook-json; else bd prime; fi
    ;;
  save)
    ensure_bd
    chmod 700 .beads
    # Sorted by id so diffs stay small and concurrent edits rarely touch
    # neighbouring lines.
    bd export | LC_ALL=C sort > .beads/issues.jsonl.tmp
    mv -f .beads/issues.jsonl.tmp .beads/issues.jsonl
    echo "Saved $(wc -l < .beads/issues.jsonl | tr -d ' ') beads to .beads/issues.jsonl" >&2
    ;;
  *)
    echo "usage: scripts/beads.sh setup|save" >&2
    exit 2
    ;;
esac
