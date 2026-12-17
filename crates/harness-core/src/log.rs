//! The shared log of a thread family: a primary thread and its sub-threads.
//!
//! Each family has one append-only log, stored as JSON Lines in
//! `logs/<primary id>.jsonl`, so it can be read with any text tool. Threads
//! write to it with `post_to_log` and read it with `read_log`; the harness
//! also writes an entry when a sub-thread is started, finishes a turn, or
//! asks its primary for something. Nothing outside the family can see it.

use std::io::Write;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogKind {
    /// Written by a thread with `post_to_log`.
    Post,
    /// A primary started a sub-thread; the text is its task.
    Spawned,
    /// A sub-thread finished a turn; the text is its reply.
    Result,
    /// A sub-thread asked its primary for something.
    Ask,
    /// A thread changed its status line.
    Status,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogEntry {
    /// Position in the log, from 1. `read_log(since)` returns entries after it.
    pub seq: u64,
    pub at: DateTime<Utc>,
    pub thread_id: String,
    pub thread_title: String,
    /// The writer's role when it wrote: "Orchestrator" or "Sub-thread N".
    /// Empty in entries written before roles existed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub thread_role: String,
    pub kind: LogKind,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct LogStore {
    dir: PathBuf,
}

impl LogStore {
    pub fn new(dir: impl Into<PathBuf>) -> Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    fn path(&self, primary_id: &str) -> Result<PathBuf> {
        if primary_id.is_empty()
            || !primary_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            return Err(Error::ThreadNotFound(primary_id.to_string()));
        }
        Ok(self.dir.join(format!("{primary_id}.jsonl")))
    }

    /// Every entry of a family's log, oldest first. Empty if there is none.
    pub fn read(&self, primary_id: &str) -> Result<Vec<LogEntry>> {
        let text = match std::fs::read_to_string(self.path(primary_id)?) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        Ok(text
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect())
    }

    /// Append an entry and return it with its sequence number. Callers
    /// serialise appends (the harness holds its write lock).
    pub fn append(
        &self,
        primary_id: &str,
        thread_id: &str,
        thread_title: &str,
        thread_role: &str,
        kind: LogKind,
        text: &str,
    ) -> Result<LogEntry> {
        let seq = self.read(primary_id)?.last().map_or(1, |e| e.seq + 1);
        let entry = LogEntry {
            seq,
            at: Utc::now(),
            thread_id: thread_id.to_string(),
            thread_title: thread_title.to_string(),
            thread_role: thread_role.to_string(),
            kind,
            text: text.to_string(),
        };
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path(primary_id)?)?;
        writeln!(file, "{}", serde_json::to_string(&entry)?)?;
        Ok(entry)
    }

    pub fn delete(&self, primary_id: &str) -> Result<()> {
        match std::fs::remove_file(self.path(primary_id)?) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_and_read() {
        let dir = tempfile::tempdir().unwrap();
        let logs = LogStore::new(dir.path()).unwrap();
        assert!(logs.read("p1").unwrap().is_empty());
        let a = logs
            .append("p1", "t1", "One", "Orchestrator", LogKind::Post, "hello")
            .unwrap();
        let b = logs
            .append("p1", "t2", "Two", "Sub-thread 1", LogKind::Result, "done")
            .unwrap();
        assert_eq!((a.seq, b.seq), (1, 2));
        assert_eq!(logs.read("p1").unwrap(), vec![a, b]);
        assert!(logs.read("p2").unwrap().is_empty());
        assert!(logs.read("../x").is_err());
        logs.delete("p1").unwrap();
        assert!(logs.read("p1").unwrap().is_empty());
    }
}
