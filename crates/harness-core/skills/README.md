# Built-in skills

Skills compiled into the harness (see `src/skills.rs`). A user skill with the
same name, in the app's `skills/` data folder, takes its place.

- `create-skill` writes and saves new skills. It follows common practice from
  Anthropic's [skill authoring best practices](https://platform.claude.com/docs/en/agents-and-tools/agent-skills/best-practices),
  the Gemini CLI [skills best practices](https://geminicli.com/docs/cli/skills-best-practices/),
  and community skill-writing skills such as `writing-skills` in obra/superpowers
  and `write-a-skill` in mattpocock/skills.
- `goal` runs when the user types `/goal <condition>`. It plans with
  sub-threads (a survey and a planner), records the plan with
  `update_goal_plan`, hands each step to an executor sub-thread, and checks
  their reports. The harness keeps the loop going (see `src/goal.rs`): after
  every turn an evaluator model judges the condition met, not met or
  impossible. The shape follows what Claude Code's
  [`/goal`](https://code.claude.com/docs/en/goal) and Codex's
  [goals](https://developers.openai.com/cookbook/examples/codex/using_goals_in_codex)
  have in common.
