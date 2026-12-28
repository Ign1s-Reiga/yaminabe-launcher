use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use yaminabe_launcher_shared::error::Error;

use crate::commands::instance::LAUNCHER_DIR;
use crate::json::{read_json, write_json};

/// Kept in the launcher's folder while a sandboxed game runs: the links that the
/// instance had before. Each computer has its own, as the links of one that shares the
/// instance through a synced folder are not those of another.
fn record_file(dir: &Path, computer: &str) -> PathBuf {
    dir.join(LAUNCHER_DIR).join(format!("sandbox-links-{computer}.json"))
}

/// The links in `dir`, relative to it, and where each leads.
fn links(dir: &Path) -> std::io::Result<HashSet<(PathBuf, PathBuf)>> {
    let mut found = HashSet::new();
    let mut folders = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(dir.join(&folder))? {
            let entry = entry?;
            let path = folder.join(entry.file_name());
            // The game cannot get into it.
            if path == Path::new(LAUNCHER_DIR) {
                continue;
            }
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                found.insert((path, fs::read_link(entry.path()).unwrap_or_default()));
            } else if kind.is_dir() {
                folders.push(path);
            }
        }
    }
    Ok(found)
}

/// Note the links of the instance in `dir`, just before its game starts, and return
/// their paths.
pub fn remember(dir: &Path) -> Result<Vec<PathBuf>, Error> {
    let links = links(dir)?;
    write_json(record_file(dir, &crate::computer_name()), &links)?;
    Ok(links.into_iter().map(|(path, _)| path).collect())
}

/// Forget what [`remember`] noted, as the game did not start.
pub fn forget(dir: &Path) -> Result<(), Error> {
    Ok(crate::json::remove_file(&record_file(dir, &crate::computer_name()))?)
}

/// Remove the links that a sandboxed game made in its instance `dir`. The launcher
/// has the user's rights and would follow them to where the game may not write.
/// Does nothing if none ran since the last time.
pub fn remove_new(dir: &Path) -> Result<(), Error> {
    let record = record_file(dir, &crate::computer_name());
    let before: HashSet<(PathBuf, PathBuf)> = match read_json(&record) {
        Ok(before) => before,
        Err(Error::IO(e)) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for (path, target) in links(dir)?.difference(&before) {
        log::warn!("removing the link {} to {}, made by a sandboxed game", path.display(), target.display());
        let path = dir.join(path);
        // Only the link itself. A link to a folder is removed as a folder.
        fs::remove_dir(&path).or_else(|_| fs::remove_file(&path))?;
    }
    crate::json::remove_file(&record)?;
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn link(at: &Path, to: &Path) {
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(at).arg(to).output().unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    #[test]
    fn only_the_links_made_since_are_removed_and_never_what_they_lead_to() {
        let root = std::env::temp_dir().join(format!("yaminabe-links-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let (dir, outside, other) = (root.join("instance"), root.join("outside"), root.join("other"));
        for folder in [dir.join(LAUNCHER_DIR), dir.join("config/deep"), outside.clone(), other.clone()] {
            fs::create_dir_all(folder).unwrap();
        }
        fs::write(outside.join("file"), "mine").unwrap();
        link(&dir.join("saves"), &outside);
        link(&dir.join("resourcepacks"), &outside);
        assert_eq!(remember(&dir).unwrap().len(), 2);

        link(&dir.join("config").join("deep").join("new"), &outside);
        fs::remove_dir(dir.join("resourcepacks")).unwrap();
        link(&dir.join("resourcepacks"), &other);
        remove_new(&dir).unwrap();

        assert!(dir.join("saves/file").exists());
        assert!(!dir.join("config/deep/new").exists() && !dir.join("resourcepacks").exists());
        assert!(outside.join("file").exists() && other.exists());
        // A game that did not start made none.
        remember(&dir).unwrap();
        forget(&dir).unwrap();
        // Without a game in between, new links are the user's, also while one runs on
        // another computer.
        let elsewhere = record_file(&dir, "another");
        write_json(&elsewhere, &HashSet::<(PathBuf, PathBuf)>::new()).unwrap();
        link(&dir.join("mine"), &outside);
        remove_new(&dir).unwrap();
        assert!(dir.join("mine/file").exists() && elsewhere.exists());
        fs::remove_dir_all(&root).unwrap();
    }
}
