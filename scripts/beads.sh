#!/usr/bin/env bash
# Beads (bd) helper for agents working on this repo.
#
#   scripts/beads.sh setup   install bd if needed, load .beads/issues.jsonl,
#                            and print the bd workflow primer
#   scripts/beads.sh save    write the task graph back to .beads/issues.jsonl
#                            (run before every commit that changes beads)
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

case "${1:-}" in
  setup)
    ensure_bd || exit 0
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
    bd export -o .beads/issues.jsonl
    ;;
  *)
    echo "usage: scripts/beads.sh setup|save" >&2
    exit 2
    ;;
esac
