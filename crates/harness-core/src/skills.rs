//! Skills: named sets of instructions the user runs with a slash command.
//!
//! A skill is a folder holding a `SKILL.md`: YAML-style front matter with a
//! `name` and a `description`, then Markdown instructions. It may hold other
//! files (`REFERENCE.md`, examples) that the instructions point to. This is
//! the same layout Claude Code and other agents use, so skills can be copied
//! between them.
//!
//! Skills come from two places:
//!
//! * **Built-in** skills are compiled in from `crates/harness-core/skills/`.
//!   Today those are `create-skill`, which helps the user write new skills,
//!   and `goal`, which plans with sub-threads and works until a condition
//!   holds (see [`crate::goal`]).
//! * **User** skills live in the `skills/` folder of the app's data directory.
//!   A user skill with a built-in's name takes its place.
//!
//! The user runs a skill by starting a message with `/name` (a backslash works
//! too). The harness keeps the message as typed and records the skill's
//! instructions on it ([`SkillUse`]); when the thread's history goes to the
//! model, [`for_model`] puts the instructions in front of the message. Models
//! can also find skills themselves with the `load_skill` tool, and write one
//! with `save_skill` (see [`crate::tools`]).
//!
//! Models learn which skills exist from a list sent with a user message
//! ([`Message::skills_list`]) whenever it differs from the last one the thread
//! saw. It isn't put in the tool descriptions or the system prompt: reasoning
//! from earlier turns is bound to everything before it, so those must not
//! change during a thread. Adding to the end of the history is always safe.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::thread::{Message, Part};
use crate::{Error, Result};

/// The file that defines a skill, inside the skill's folder.
pub const SKILL_FILE: &str = "SKILL.md";

/// Longest skill name accepted.
pub const MAX_NAME: usize = 64;

/// Skills compiled into the harness: (name, SKILL.md).
const BUILTIN: &[(&str, &str)] = &[
    (
        "create-skill",
        include_str!("../skills/create-skill/SKILL.md"),
    ),
    ("goal", include_str!("../skills/goal/SKILL.md")),
];

/// A skill as listed: what the slash menu and the `load_skill` tool show.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    /// Compiled into the harness rather than saved by the user.
    pub builtin: bool,
    /// Other files in the skill's folder, relative to it (user skills only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
}

/// A skill with its instructions (the body of `SKILL.md`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Skill {
    #[serde(flatten)]
    pub info: SkillInfo,
    pub instructions: String,
}

/// Recorded on a user message that ran a skill: the instructions as they were
/// then, so the thread replays the same text even if the skill changes later.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillUse {
    pub name: String,
    pub instructions: String,
}

#[derive(Debug, Clone)]
pub struct SkillStore {
    dir: PathBuf,
}

impl SkillStore {
    pub fn new(dir: impl Into<PathBuf>) -> Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    /// The folder user skills are saved in.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Every skill, sorted by name. Folders without a readable `SKILL.md` are
    /// skipped.
    pub fn list(&self) -> Result<Vec<SkillInfo>> {
        let mut out: Vec<SkillInfo> = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if check_name(&name).is_err() {
                continue;
            }
            if let Ok(skill) = self.load_user(&name) {
                out.push(skill.info);
            }
        }
        for (name, _) in BUILTIN {
            if !out.iter().any(|s| s.name == *name) {
                out.push(builtin(name).expect("built-in skill parses").info);
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    pub fn get(&self, name: &str) -> Result<Skill> {
        check_name(name)?;
        match self.load_user(name) {
            Ok(skill) => Ok(skill),
            Err(Error::SkillNotFound(_)) => {
                builtin(name).ok_or_else(|| Error::SkillNotFound(name.into()))
            }
            Err(e) => Err(e),
        }
    }

    /// Read another file of a user skill, such as `REFERENCE.md`.
    pub fn read_file(&self, name: &str, file: &str) -> Result<String> {
        check_name(name)?;
        let rel = check_rel_path(file)?;
        match std::fs::read_to_string(self.dir.join(name).join(rel)) {
            Ok(text) => Ok(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(Error::InvalidSkill(format!("{name} has no file {file}")))
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Create or replace a user skill. `files` are extra files to write in
    /// its folder (path relative to the folder, content); files already there
    /// and not named are kept.
    pub fn save(
        &self,
        name: &str,
        description: &str,
        instructions: &str,
        files: &[(String, String)],
    ) -> Result<Skill> {
        check_name(name)?;
        let description = description.split_whitespace().collect::<Vec<_>>().join(" ");
        if description.is_empty() {
            return Err(Error::InvalidSkill("the description is empty".into()));
        }
        if instructions.trim().is_empty() {
            return Err(Error::InvalidSkill("the instructions are empty".into()));
        }
        let rels = files
            .iter()
            .map(|(path, _)| {
                let rel = check_rel_path(path)?;
                if rel == Path::new(SKILL_FILE) {
                    return Err(Error::InvalidSkill(format!(
                        "{SKILL_FILE} is written from the instructions; pick another file name"
                    )));
                }
                Ok(rel)
            })
            .collect::<Result<Vec<_>>>()?;
        let dir = self.dir.join(name);
        std::fs::create_dir_all(&dir)?;
        for (rel, (_, content)) in rels.iter().zip(files) {
            let path = dir.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, content)?;
        }
        let md = render(name, &description, instructions);
        let tmp = dir.join(format!("{SKILL_FILE}.tmp"));
        std::fs::write(&tmp, md)?;
        std::fs::rename(&tmp, dir.join(SKILL_FILE))?;
        self.load_user(name)
    }

    /// Delete a user skill's folder. A built-in can't be deleted; deleting a
    /// user skill that replaced one brings the built-in back.
    pub fn delete(&self, name: &str) -> Result<()> {
        check_name(name)?;
        let dir = self.dir.join(name);
        if !dir.join(SKILL_FILE).exists() {
            return Err(if is_builtin(name) {
                Error::InvalidSkill(format!("{name} is built in and can't be deleted"))
            } else {
                Error::SkillNotFound(name.into())
            });
        }
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    fn load_user(&self, name: &str) -> Result<Skill> {
        let dir = self.dir.join(name);
        let text = match std::fs::read_to_string(dir.join(SKILL_FILE)) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(Error::SkillNotFound(name.into()))
            }
            Err(e) => return Err(e.into()),
        };
        let mut skill = parse(name, &text, false);
        skill.info.files = list_files(&dir);
        Ok(skill)
    }
}

fn is_builtin(name: &str) -> bool {
    BUILTIN.iter().any(|(n, _)| *n == name)
}

fn builtin(name: &str) -> Option<Skill> {
    BUILTIN
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(n, md)| parse(n, md, true))
}

/// Other files in a skill's folder, relative to it, sorted. One level of
/// sub-folders is enough for reference files.
fn list_files(dir: &Path) -> Vec<String> {
    fn go(base: &Path, prefix: &str, depth: u8, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(base) else {
            return;
        };
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let rel = format!("{prefix}{name}");
            let path = entry.path();
            if path.is_dir() {
                if depth > 0 {
                    go(&path, &format!("{rel}/"), depth - 1, out);
                }
            } else if rel != SKILL_FILE && !rel.ends_with(".tmp") {
                out.push(rel);
            }
        }
    }
    let mut out = Vec::new();
    go(dir, "", 1, &mut out);
    out.sort();
    out
}

/// Skill names: lowercase letters, digits and hyphens, starting with a letter
/// or digit. They are folder names and slash commands, so nothing else.
pub fn check_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= MAX_NAME
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-');
    if ok {
        Ok(())
    } else {
        Err(Error::InvalidSkill(format!(
            "\"{name}\" is not a valid skill name: use lowercase letters, digits and hyphens \
             (at most {MAX_NAME}), such as release-notes"
        )))
    }
}

/// A path inside a skill's folder: relative, with no `..`.
fn check_rel_path(path: &str) -> Result<PathBuf> {
    let p = Path::new(path);
    let ok = !path.trim().is_empty() && p.components().all(|c| matches!(c, Component::Normal(_)));
    if ok {
        Ok(p.to_path_buf())
    } else {
        Err(Error::InvalidSkill(format!(
            "\"{path}\" must be a relative path inside the skill's folder"
        )))
    }
}

/// Parse a `SKILL.md`. Front matter is optional: without a `description`,
/// the first line of the body is used.
pub fn parse(folder_name: &str, text: &str, builtin: bool) -> Skill {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let (front, body) = split_front_matter(text);
    let mut description = None;
    if let Some(front) = front {
        let lines: Vec<&str> = front.lines().collect();
        let mut i = 0;
        while i < lines.len() {
            let line = lines[i];
            i += 1;
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            if line.starts_with(char::is_whitespace) {
                continue;
            }
            let mut value = value.trim().to_string();
            // Block scalars (`>` or `|`): the indented lines that follow.
            if value.starts_with('>') || value.starts_with('|') {
                let mut parts = Vec::new();
                while i < lines.len()
                    && (lines[i].starts_with(char::is_whitespace) || lines[i].trim().is_empty())
                {
                    parts.push(lines[i].trim());
                    i += 1;
                }
                value = parts.join(" ").trim().to_string();
            }
            let value = unquote(&value);
            // `name` is not read: the folder decides the command, so `/name`
            // always matches what the list shows.
            if key.trim() == "description" {
                description = Some(value);
            }
        }
    }
    let instructions = body.trim().to_string();
    let description = description.filter(|d| !d.is_empty()).unwrap_or_else(|| {
        instructions
            .lines()
            .map(|l| l.trim_start_matches('#').trim())
            .find(|l| !l.is_empty())
            .unwrap_or("")
            .to_string()
    });
    Skill {
        info: SkillInfo {
            name: folder_name.to_string(),
            description,
            builtin,
            files: Vec::new(),
        },
        instructions,
    }
}

fn split_front_matter(text: &str) -> (Option<&str>, &str) {
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return (None, text);
    };
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return (Some(&rest[..offset]), &rest[offset + line.len()..]);
        }
        offset += line.len();
    }
    (None, text)
}

fn unquote(value: &str) -> String {
    let v = value.trim();
    for q in ['"', '\''] {
        if v.len() >= 2 && v.starts_with(q) && v.ends_with(q) {
            return v[1..v.len() - 1].replace("\\\"", "\"");
        }
    }
    v.to_string()
}

/// The `SKILL.md` text for a skill.
pub fn render(name: &str, description: &str, instructions: &str) -> String {
    let description = serde_json::to_string(description).expect("string serializes");
    format!(
        "---\nname: {name}\ndescription: {description}\n---\n\n{}\n",
        instructions.trim()
    )
}

/// If `text` starts with a slash command (`/name` or `\name`, then a space or
/// the end), the skill name and the rest of the text.
pub fn parse_command(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start();
    let rest = text.strip_prefix('/').or_else(|| text.strip_prefix('\\'))?;
    let end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
    let name = &rest[..end];
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    Some((name, rest[end..].trim()))
}

/// The list of skills as models see it.
pub fn list_text(skills: &[SkillInfo]) -> String {
    let mut out = String::from(
        "<available-skills>\nSkills the user can run by typing /name, and that you can load with \
         load_skill when a request matches one. This list replaces any earlier one.",
    );
    if skills.is_empty() {
        out.push_str("\n(none)");
    }
    for s in skills {
        out.push_str(&format!("\n- {}: {}", s.name, s.description));
        if !s.files.is_empty() {
            out.push_str(&format!(" (files: {})", s.files.join(", ")));
        }
    }
    out.push_str("\n</available-skills>");
    out
}

/// Attach `list` to `message` (a new user message for `history`) if it
/// differs from the last list the thread was sent.
pub fn attach_list(history: &[Message], message: &mut Message, list: &str) {
    let last = history.iter().rev().find_map(|m| m.skills_list.as_deref());
    if last != Some(list) {
        message.skills_list = Some(list.to_string());
    }
}

/// A history message as the model should see it: a message that ran a skill
/// gets the skill's instructions in front of what the user typed, and a
/// message that carries the list of skills gets it in front of that.
pub fn for_model(message: &Message) -> Message {
    let mut m = expand_skill(message);
    if let Some(list) = &message.skills_list {
        m.parts.insert(0, Part::Text { text: list.clone() });
    }
    m
}

fn expand_skill(message: &Message) -> Message {
    let Some(skill) = &message.skill else {
        return message.clone();
    };
    let typed = message.text();
    let input = parse_command(&typed).map(|(_, rest)| rest).unwrap_or("");
    let mut text = format!(
        "The user ran the skill /{name}. Follow its instructions below.\n\n\
         <skill name=\"{name}\">\n{instructions}\n</skill>\n\n",
        name = skill.name,
        instructions = skill.instructions,
    );
    if input.is_empty() {
        text.push_str("The user gave no other input with the command.");
    } else {
        text.push_str(&format!("The user's input:\n\n{input}"));
    }
    let mut m = message.clone();
    m.parts = vec![Part::Text { text }];
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands() {
        assert_eq!(parse_command("/create-skill"), Some(("create-skill", "")));
        assert_eq!(
            parse_command("  \\review  the diff\nplease"),
            Some(("review", "the diff\nplease"))
        );
        assert_eq!(parse_command("/usr/bin is a path"), None);
        assert_eq!(parse_command("hello /x"), None);
        assert_eq!(parse_command("/"), None);
    }

    #[test]
    fn front_matter() {
        let s = parse(
            "pdf",
            "---\nname: pdf\ndescription: >\n  Extract text.\n  Use when PDFs.\nother: x\n---\n\n# PDF\n\nDo it.\n",
            false,
        );
        assert_eq!(s.info.description, "Extract text. Use when PDFs.");
        assert_eq!(s.instructions, "# PDF\n\nDo it.");

        let s = parse("plain", "# Release notes\n\nWrite them.", false);
        assert_eq!(s.info.description, "Release notes");

        let s = parse(
            "q",
            "---\ndescription: \"Say \\\"hi\\\"\"\n---\nbody",
            false,
        );
        assert_eq!(s.info.description, "Say \"hi\"");
    }

    #[test]
    fn store() {
        let dir = tempfile::tempdir().unwrap();
        let store = SkillStore::new(dir.path()).unwrap();
        let names = |s: &SkillStore| {
            s.list()
                .unwrap()
                .into_iter()
                .map(|i| i.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&store), vec!["create-skill", "goal"]);
        assert!(store.get("create-skill").unwrap().info.builtin);
        assert!(store.delete("create-skill").is_err());

        let saved = store
            .save(
                "release-notes",
                "Write release notes.\n Use when shipping.",
                "# Notes\n\nList changes. For style, load STYLE.md.",
                &[("STYLE.md".into(), "Short.".into())],
            )
            .unwrap();
        assert_eq!(
            saved.info.description,
            "Write release notes. Use when shipping."
        );
        assert_eq!(saved.info.files, vec!["STYLE.md"]);
        assert_eq!(
            store.read_file("release-notes", "STYLE.md").unwrap(),
            "Short."
        );
        assert!(store.read_file("release-notes", "../x").is_err());
        assert_eq!(names(&store), vec!["create-skill", "goal", "release-notes"]);

        // A user skill replaces the built-in of the same name, and deleting it
        // brings the built-in back.
        store.save("create-skill", "Mine.", "Custom.", &[]).unwrap();
        assert!(!store.get("create-skill").unwrap().info.builtin);
        assert_eq!(names(&store), vec!["create-skill", "goal", "release-notes"]);
        store.delete("create-skill").unwrap();
        assert!(store.get("create-skill").unwrap().info.builtin);

        assert!(store.save("Bad Name", "d", "i", &[]).is_err());
        assert!(store
            .save("x", "d", "i", &[("/etc/passwd".into(), "".into())])
            .is_err());
        assert!(store
            .save("x", "d", "i", &[("SKILL.md".into(), "".into())])
            .is_err());
        assert!(matches!(store.get("nope"), Err(Error::SkillNotFound(_))));
        store.delete("release-notes").unwrap();
        assert_eq!(names(&store), vec!["create-skill", "goal"]);
    }

    #[test]
    fn expands_for_model() {
        let mut m = Message::user("/greet Ada");
        assert_eq!(for_model(&m), m);
        m.skill = Some(SkillUse {
            name: "greet".into(),
            instructions: "Say hello by name.".into(),
        });
        let text = for_model(&m).text();
        assert!(text.contains("<skill name=\"greet\">\nSay hello by name.\n</skill>"));
        assert!(text.ends_with("The user's input:\n\nAda"));
        assert_eq!(m.text(), "/greet Ada");
    }

    #[test]
    fn list_is_sent_when_it_changes() {
        let info = |n: &str| SkillInfo {
            name: n.into(),
            description: format!("{n} things"),
            builtin: false,
            files: vec![],
        };
        let one = list_text(&[info("a")]);
        let two = list_text(&[info("a"), info("b")]);
        let mut history = Vec::new();
        let mut m = Message::user("hi");
        attach_list(&history, &mut m, &one);
        assert_eq!(m.skills_list.as_deref(), Some(one.as_str()));
        history.push(m);
        let mut m = Message::user("again");
        attach_list(&history, &mut m, &one);
        assert_eq!(m.skills_list, None);
        history.push(m);
        let mut m = Message::user("new skill");
        attach_list(&history, &mut m, &two);
        assert!(m.skills_list.as_deref().unwrap().contains("- b: b things"));
        let sent = for_model(&m);
        assert!(
            matches!(&sent.parts[0], Part::Text { text } if text.starts_with("<available-skills>"))
        );
        assert_eq!(sent.parts.len(), 2);
    }
}
