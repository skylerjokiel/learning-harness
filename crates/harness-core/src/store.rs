//! Thread persistence: one pretty-printed JSON file per thread, so the data
//! is easy to inspect and diff while learning how the harness works.

use std::path::{Path, PathBuf};

use crate::settings::write_atomic;
use crate::thread::{Thread, ThreadSummary};
use crate::{Error, Result};

#[derive(Debug, Clone)]
pub struct ThreadStore {
    dir: PathBuf,
}

impl ThreadStore {
    pub fn new(dir: impl Into<PathBuf>) -> Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, id: &str) -> Result<PathBuf> {
        // Ids are UUIDs; refuse anything that could escape the directory.
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(Error::ThreadNotFound(id.to_string()));
        }
        Ok(self.dir.join(format!("{id}.json")))
    }

    pub fn save(&self, thread: &Thread) -> Result<()> {
        write_atomic(&self.path(&thread.id)?, &serde_json::to_vec_pretty(thread)?)
    }

    pub fn load(&self, id: &str) -> Result<Thread> {
        match std::fs::read(self.path(id)?) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(Error::ThreadNotFound(id.to_string()))
            }
            Err(e) => Err(e.into()),
        }
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        match std::fs::remove_file(self.path(id)?) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// All threads, most recently updated first. Unreadable files are skipped.
    pub fn list(&self) -> Result<Vec<ThreadSummary>> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            if let Ok(thread) = serde_json::from_slice::<Thread>(&bytes) {
                out.push(thread.summary());
            }
        }
        out.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thread::Message;

    #[test]
    fn save_load_list_delete() {
        let dir = tempfile::tempdir().unwrap();
        let store = ThreadStore::new(dir.path()).unwrap();
        let mut a = Thread::new("anthropic", "m");
        a.messages.push(Message::user("hello"));
        store.save(&a).unwrap();
        let mut b = Thread::new("anthropic", "m");
        b.updated_at = a.updated_at + chrono::Duration::seconds(5);
        store.save(&b).unwrap();

        assert_eq!(store.load(&a.id).unwrap(), a);
        let list = store.list().unwrap();
        assert_eq!(
            list.iter().map(|s| s.id.clone()).collect::<Vec<_>>(),
            vec![b.id.clone(), a.id.clone()]
        );

        store.delete(&a.id).unwrap();
        assert!(matches!(store.load(&a.id), Err(Error::ThreadNotFound(_))));
        assert!(matches!(
            store.load("../etc/passwd"),
            Err(Error::ThreadNotFound(_))
        ));
    }
}
