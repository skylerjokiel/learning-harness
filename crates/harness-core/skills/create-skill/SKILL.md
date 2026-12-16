---
name: create-skill
description: Writes a new skill (a reusable set of instructions the user runs with /name) or improves an existing one, then saves it with save_skill. Use when the user asks to create, write, add, turn something into, or fix a skill, or runs /create-skill.
---

# Create a skill

A skill is a folder in the harness's skills directory holding `SKILL.md`
(front matter with `name` and `description`, then Markdown instructions) and,
optionally, reference files. The user runs it by starting a message with
`/name`. Models see every skill's name and description in the `load_skill`
tool and load the body only when a request matches, so the description decides
whether the skill is ever used.

## Workflow

Copy this checklist into your reply and keep it updated:

```
- [ ] 1. Understand the task
- [ ] 2. Draft name and description
- [ ] 3. Draft the instructions
- [ ] 4. Review the draft with the user
- [ ] 5. Save with save_skill
```

### 1. Understand the task

Start from what is already here. If this conversation just did the task, the
skill should capture what the user had to explain: their preferences,
corrections, rules, formats and the steps that worked. To improve an existing
skill, load it with `load_skill` first.

Ask only for what you can't infer, in one short message, then wait:

- What should trigger the skill? Two or three example requests.
- What does a good result look like? An example output helps most.
- What does the model get wrong today without it?
- Rules, references or templates it must follow?

### 2. Name and description

**Name**: lowercase letters, digits and hyphens, at most 64 characters. Prefer
an action or gerund that says what it does: `writing-release-notes`,
`review-pr`. Avoid vague names such as `helper`, `utils` or `docs`.

**Description**: at most 1024 characters, third person, two parts:

1. What it does, with the key terms a user would type.
2. `Use when ...` with concrete triggers: phrases, file types, situations.

Describe *when* to use the skill, not *how* it works. A description that
summarizes the steps tempts the model to follow the summary and skip the body.

- Good: `Drafts release notes from merged PRs, grouped by feature, fix and breaking change. Use when the user asks for release notes, a changelog or "what shipped".`
- Bad: `Helps with release notes.` (no triggers, nothing to tell it apart)
- Bad: `I can help you write notes by reading PRs, grouping them, then formatting.` (first person, summarizes the workflow)

### 3. Instructions

Write for a capable model: add only what it wouldn't know or do by itself.
Every line should earn its place.

- **Lead with the procedure.** Numbered steps for anything with an order; a
  copyable checklist for long or multi-step tasks.
- **Match strictness to risk.** Give general direction where many approaches
  work; give an exact template or sequence where mistakes are costly, and say
  it must be followed.
- **Show, don't describe.** One or two concrete input and output examples beat
  paragraphs about style.
- **Pick one default.** Don't list five ways to do something; name one and the
  exception that calls for another.
- **Add a check.** For quality-critical output, end with a self-review step:
  check against the rules, fix, check again.
- **One term per concept**, used the same way throughout.
- **Nothing that goes stale**: no "until next month", no version claims that
  will age.
- **Instructions, not narrative.** A skill is a reusable technique, not a
  story of how a problem was solved once.

Suggested shape (adapt it; drop empty sections):

```md
# <Title>

## Quick start
<the smallest complete example of doing the task>

## Workflow
1. ...
2. ...

## Rules
- ...

## Examples
Input: ...
Output: ...
```

**Keep SKILL.md short**: under about 150 lines. Move long or rarely needed
material (schemas, style guides, many examples) into reference files passed in
`files`, such as `REFERENCE.md` or `examples.md`. Name files by content, link
each one directly from SKILL.md (one level deep, never file to file), and say
when to read it: "For the full schema, load REFERENCE.md." Give a reference
file over 100 lines a contents list at the top.

### 4. Review with the user

Show the name, description and instructions (and any files). Before asking,
check the draft yourself:

- [ ] The description says what it does and `Use when ...`, in third person
- [ ] Two or three realistic requests would clearly trigger it, and nearby
      requests that shouldn't, don't
- [ ] No step explains something the model already knows
- [ ] Concrete example included where output format matters
- [ ] Reference files linked from SKILL.md and one level deep
- [ ] No secrets, keys or personal data

Then ask whether it covers their cases and what is missing or too detailed.
Revise until they agree.

### 5. Save

Call `save_skill` with `name`, `description`, `instructions` (the body, without
front matter) and any `files`. Saving under an existing name replaces it.
Tell the user they can run it with `/<name>`, and suggest trying it on a real
request: the best improvements come from watching where it falls short.
