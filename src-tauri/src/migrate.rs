//! One-time move of the app's data folder after the rename from
//! "Simple AI Harness" to "Learning Harness".
//!
//! Tauri puts app data in a folder named after the bundle identifier
//! (on macOS `~/Library/Application Support/<identifier>`). The identifier
//! changed from `dev.simpleharness.app` to `dev.learningharness.app`, so
//! without this step threads, settings, skills and logs would seem to vanish.
//! Safe to run on every start: once the old folder is gone it does nothing.

use std::path::Path;

/// The bundle identifier the app used before the rename.
const OLD_IDENTIFIER: &str = "dev.simpleharness.app";

/// Move everything from the old app's folder (a sibling of `data_dir` named
/// after the old identifier) into `data_dir`, entry by entry.
///
/// Works entry by entry rather than renaming the whole folder because the
/// webview can create `data_dir` (for its own cache) before this runs. An
/// entry is moved only if `data_dir` has nothing by that name, or only an
/// empty folder, so nothing written under the new name is ever overwritten.
/// The old folder is removed once it is empty.
pub fn move_old_data_dir(data_dir: &Path) {
    let Some(parent) = data_dir.parent() else { return };
    let old = parent.join(OLD_IDENTIFIER);
    let Ok(entries) = std::fs::read_dir(&old) else { return };
    if let Err(e) = std::fs::create_dir_all(data_dir) {
        eprintln!("could not create {}: {e}", data_dir.display());
        return;
    }
    for entry in entries.flatten() {
        let from = entry.path();
        let to = data_dir.join(entry.file_name());
        if to.is_dir() && is_empty_dir(&to) {
            let _ = std::fs::remove_dir(&to);
        }
        if to.exists() {
            continue;
        }
        match std::fs::rename(&from, &to) {
            Ok(()) => eprintln!("moved {} to {}", from.display(), to.display()),
            Err(e) => eprintln!("could not move {}: {e}", from.display()),
        }
    }
    // Only succeeds when everything was moved.
    let _ = std::fs::remove_dir(&old);
}

fn is_empty_dir(dir: &Path) -> bool {
    std::fs::read_dir(dir).map(|mut d| d.next().is_none()).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moves_old_data_and_never_overwrites() {
        let root = std::env::temp_dir().join(format!("lh-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let old = root.join(OLD_IDENTIFIER);
        let new = root.join("dev.learningharness.app");
        std::fs::create_dir_all(old.join("threads")).unwrap();
        std::fs::write(old.join("settings.json"), "{}").unwrap();

        // The webview may already have made the new folder, with an empty
        // threads/ in it.
        std::fs::create_dir_all(new.join("threads")).unwrap();
        std::fs::write(old.join("threads").join("t.json"), "{}").unwrap();

        move_old_data_dir(&new);
        assert!(new.join("settings.json").exists());
        assert!(new.join("threads").join("t.json").exists());
        assert!(new.join("threads").is_dir());
        assert!(!old.exists());

        // A later old folder must not clobber the new one.
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("settings.json"), "old").unwrap();
        move_old_data_dir(&new);
        assert_eq!(std::fs::read_to_string(new.join("settings.json")).unwrap(), "{}");
        assert!(old.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
