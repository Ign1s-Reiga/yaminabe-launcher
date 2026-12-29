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

/// The links in `dir`, relative to it, and where each leads. Also the first folder
/// that could not be searched, as the others are searched all the same.
fn links(dir: &Path) -> (HashSet<(PathBuf, PathBuf)>, Result<(), Error>) {
    let (mut found, mut result) = (HashSet::new(), Ok(()));
    let mut folders = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        if let Err(e) = links_in(dir, &folder, &mut found, &mut folders) {
            result = result.and(Err(cannot("search", &dir.join(folder), e)));
        }
    }
    (found, result)
}

fn cannot(what: &str, path: &Path, e: std::io::Error) -> Error {
    std::io::Error::new(e.kind(), format!("cannot {what} {}: {e}", path.display())).into()
}

fn links_in(
    dir: &Path, folder: &Path, found: &mut HashSet<(PathBuf, PathBuf)>, folders: &mut Vec<PathBuf>,
) -> std::io::Result<()> {
    for entry in fs::read_dir(dir.join(folder))? {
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
    Ok(())
}

/// Note the links of the instance in `dir`, just before its game starts, and return
/// their paths.
pub fn remember(dir: &Path) -> Result<Vec<PathBuf>, Error> {
    let (links, searched) = links(dir);
    searched?;
    write_json(record_file(dir, &crate::computer_name()), &links)?;
    Ok(links.into_iter().map(|(path, _)| path).collect())
}

/// Forget what [`remember`] noted, as the game did not start.
pub fn forget(dir: &Path) -> Result<(), Error> {
    Ok(crate::json::remove_file(&record_file(dir, &crate::computer_name()))?)
}

/// The links that are not in the record of 2.0.0-beta.1, which stayed if the launcher
/// ended together with a sandboxed game. They can be a mod's, but also the user's, or
/// those of a computer that shares the instance, so the user has to decide.
pub fn unknown_since_beta_1(dir: &Path) -> Result<Vec<PathBuf>, Error> {
    let before: HashSet<(PathBuf, PathBuf)> = match read_json(record_of_beta_1(dir)) {
        Ok(before) => before,
        Err(Error::IO(e)) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        // Nothing is known then.
        Err(Error::ParseJson(_)) => HashSet::new(),
        Err(e) => return Err(e),
    };
    let (links, searched) = links(dir);
    searched?;
    let mut unknown: Vec<PathBuf> = links.difference(&before).map(|(path, _)| path.clone()).collect();
    unknown.sort();
    Ok(unknown)
}

/// The user has looked at what [`unknown_since_beta_1`] found.
pub fn forget_beta_1(dir: &Path) -> Result<(), Error> {
    Ok(crate::json::remove_file(&record_of_beta_1(dir))?)
}

fn record_of_beta_1(dir: &Path) -> PathBuf {
    dir.join(LAUNCHER_DIR).join("sandbox-links.json")
}

/// Remove the links that a sandboxed game made in its instance `dir`. The launcher
/// has the user's rights and would follow them to where the game may not write.
/// Does nothing if none ran since the last time. What cannot be removed does not keep
/// the rest, and is tried again the next time.
pub fn remove_new(dir: &Path) -> Result<(), Error> {
    let record = record_file(dir, &crate::computer_name());
    let before: HashSet<(PathBuf, PathBuf)> = match read_json(&record) {
        Ok(before) => before,
        Err(Error::IO(e)) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let (links, mut result) = links(dir);
    for (path, target) in links.difference(&before) {
        // Escaped, as the game chose both names.
        log::warn!("removing the link {path:?} to {target:?}, made by a sandboxed game");
        let path = dir.join(path);
        if let Err(e) = remove_link(&path) {
            result = result.and(Err(cannot("remove the link", &path, e)));
        }
    }
    result?;
    crate::json::remove_file(&record)?;
    Ok(())
}

/// Remove only the link itself. One to a folder is removed as a folder.
fn remove_link(path: &Path) -> std::io::Result<()> {
    // Windows keeps what is read-only.
    let mut permissions = fs::symlink_metadata(path)?.permissions();
    if permissions.readonly() {
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions)?;
    }
    fs::remove_dir(path).or_else(|_| fs::remove_file(path))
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

        let locked = dir.join("config").join("deep").join("new");
        link(&locked, &outside);
        let made = std::process::Command::new("attrib").args(["+R", "/L"]).arg(&locked).output().unwrap();
        assert!(made.status.success() && fs::symlink_metadata(&locked).unwrap().permissions().readonly());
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

        // Left by a game that 2.0.0-beta.1 started.
        remember(&dir).unwrap();
        fs::rename(record_file(&dir, &crate::computer_name()), record_of_beta_1(&dir)).unwrap();
        assert!(unknown_since_beta_1(&dir).unwrap().is_empty());
        link(&dir.join("planted"), &outside);
        for _ in 0..2 {
            assert_eq!(unknown_since_beta_1(&dir).unwrap(), [PathBuf::from("planted")], "until the user has seen it");
        }
        fs::write(record_of_beta_1(&dir), "{").unwrap();
        assert_eq!(unknown_since_beta_1(&dir).unwrap().len(), 3);
        forget_beta_1(&dir).unwrap();
        assert!(unknown_since_beta_1(&dir).unwrap().is_empty() && dir.join("planted/file").exists());
        fs::remove_dir_all(&root).unwrap();
    }
}
