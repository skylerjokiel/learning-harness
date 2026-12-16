# Built-in skills

Skills compiled into the harness (see `src/skills.rs`). A user skill with the
same name, in the app's `skills/` data folder, takes its place.

- `create-skill` writes and saves new skills. It follows common practice from
  Anthropic's [skill authoring best practices](https://platform.claude.com/docs/en/agents-and-tools/agent-skills/best-practices),
  the Gemini CLI [skills best practices](https://geminicli.com/docs/cli/skills-best-practices/),
  and community skill-writing skills such as `writing-skills` in obra/superpowers
  and `write-a-skill` in mattpocock/skills.
