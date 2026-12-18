---
name: goal
description: Works toward a goal until it is reached, by planning with sub-threads and then handing each step of the plan to a sub-thread. Use when the user runs /goal with a completion condition, or asks you to keep working on something until a stated end state holds.
---

# Reach a goal

The user set a goal: a condition the work must reach. The harness keeps this
thread going after each of your turns, and after every turn an evaluator
model reads this conversation and judges whether the condition holds. It
reads only the conversation, so the goal is met only when the evidence is
here: tool results, sub-thread reports, checks that passed. Saying "done" is
not evidence.

## 1. Pin down the condition

Read the condition as the finish line. If it is vague, restate it in your
reply as something checkable:

```
Outcome:     <the end state>
Evidence:    <what will show it holds: a check, a file, a result>
Constraints: <what must not break or change on the way>
Stop if:     <what would block it and need the user>
```

Don't ask the user to confirm; the work starts now.

## 2. Plan with sub-threads

For anything bigger than a few tool calls, plan before acting. Start
planner sub-threads with `spawn_subthread` and end your turn; their reports
come back to you as new messages.

- **Survey**: find out the current state that the plan depends on (what
  exists, what is missing, what tools and sources are available). Report
  facts, not a plan.
- **Plan**: given the condition, draft 3 to 8 steps. Each step has one
  outcome, a check that proves it, and says which steps it depends on.

Give each sub-thread a self-contained task: the goal's condition, what you
already know, exactly what to return, and "do not do the work yet". Start
both at once when they don't depend on each other. For a small goal, skip the
sub-threads and plan yourself.

When the reports arrive, merge them into one plan and save it with
`update_goal_plan`. Each step's `note` says how it is checked.

## 3. Execute the plan

Hand each ready step to an executor sub-thread with `spawn_subthread`:

- The task names the goal, the step, its check, the facts from earlier steps
  it needs, and asks for a report with the evidence (results, outputs, what
  changed).
- Run steps that don't depend on each other at the same time, at most three
  at once. Steps that depend on one another go one after the other.
- Mark the step `in_progress` with the sub-thread's `thread_id` in
  `update_goal_plan`, then end your turn and wait for the reports.

A step that takes a single tool call you can do yourself.

## 4. Check each result

When a report arrives:

1. Check it against the step's check. If the evidence is missing or the
   check failed, send a narrower follow-up task, or re-plan.
2. Update the plan with `update_goal_plan`: `done` with a note of the
   evidence, or `blocked` with why.
3. Start the steps that are now ready.

If a step reveals the plan was wrong, change the plan instead of forcing it.

## 5. Finish

When every step is done, check the condition itself, not just the steps, and
end your turn with a short report that quotes the evidence for each part of
the condition. The evaluator decides from that report.

If the goal needs something only the user can give (a decision, an access, a
file), say exactly what and stop. Don't claim success to end the loop.

## Messages from the harness

- **Goal check: not met yet**: the evaluator's reason names what is missing.
  Treat it as the next thing to fix.
- **Budget used**: stop starting work and summarise what is done, what is
  left, and the next step.
