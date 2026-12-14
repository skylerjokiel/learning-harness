# Agent instructions

## Task tracking with beads

This repo uses [beads](https://github.com/gastownhall/beads) (`bd`) as the
shared task graph for every agent and thread that works on it. Use it instead
of markdown TODO lists, so the next agent can see what is open, who has it,
and what blocks what.

**Where the data lives.** `.beads/issues.jsonl`, committed to git, is the
source of truth. Each clone builds a local, git-ignored Dolt database from it.
We do not use `bd dolt push`/`pull` or `refs/dolt/data`: cloud sessions can
only push their own branch, so beads travel with ordinary commits and PRs.

**Start of a session.** The SessionStart hook in `.claude/settings.json` runs
`scripts/beads.sh setup`, which installs `bd` in cloud sessions, loads the
JSONL, and prints `bd prime`. Run it by hand in other tools, or after a
`git pull`/merge that changed `.beads/issues.jsonl`.

**While working.**

```bash
bd ready                          # open work with no blockers
bd show <id>                      # details, deps, history
bd update <id> --claim            # take it (sets you as assignee, in_progress)
bd create "Title" -p 2 -d "..."   # new task; --parent <epic> for subtasks
bd dep add <blocked> <blocker>    # record an ordering
bd comments add <id> "note"       # leave context for whoever picks it up next
bd close <id> --reason "..."      # done
```

Claim a bead before starting on it, and put its id in your branch's commit
messages and PR description. File follow-ups as new beads rather than
leaving them in prose.

**Before every commit** that changed beads, run `scripts/beads.sh save` and
commit `.beads/issues.jsonl` with the code it describes. The file is sorted
by id, one issue per line. `setup` registers a git merge driver
(`.gitattributes`) that merges it by issue id and field (when both sides changed the same field of
the same bead, the newer `updated_at` wins), so a local
`git merge origin/main` resolves it for you. GitHub's web merge does not run
the driver: if a PR shows a conflict there, merge `main` into the branch
locally, then run `scripts/beads.sh setup` to load the result.

**Claims are not atomic across sessions.** Two cloud threads only see each
other's claims after a merge to `main`. If you are dispatching work to
several threads at once, assign the beads up front (`bd update <id>
--assignee <name>`) and merge that first.

Keep project facts and the person's preferences where they already live
(README, project memory); don't use `bd remember` for them.
