use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::ops::Deref;
use std::path::Path;

use serde::{Deserialize, Serialize};
use yaminabe_launcher_shared::datamodels::{InstanceMeta, OTHER_FILES};
use yaminabe_launcher_shared::error::Error;
use crate::archive::is_plain_name;
use crate::commands::instance::{LAUNCHER_DIR, is_launcher_dir};

/// What an instance syncs until the user chooses otherwise: the folders that
/// Minecraft and its mod loaders know by name, and the files beside them.
pub(super) const DEFAULT_FOLDERS: [&str; 8] =
    ["saves", "mods", "config", "resourcepacks", "shaderpacks", "screenshots", "options.txt", OTHER_FILES];

/// Of these, what a modpack's own download brings to each computer.
pub(super) const FROM_PACK: [&str; 2] = ["mods", "resourcepacks"];

/// The same up to 1.7.1, where [`OTHER_FILES`] also stood for all other folders.
pub(super) const OLD_DEFAULT_FOLDERS: [&str; 7] =
    ["saves", "config", "mods", "resourcepacks", "shaderpacks", "options.txt", OTHER_FILES];

/// What no other computer has a use for, so it is not offered. The launcher
/// itself moves an `instance.json` away.
const NEVER_SYNCED: [&str; 6] = ["logs", "crash-reports", ".cache", ".mixin.out", ".fabric", "instance.json"];

/// Files and folders of an instance to sync. None leads out of the instance or
/// into the launcher's own folder, nor do two lead to the same place.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Vec<String>", into = "Vec<String>")]
pub struct Folders(Vec<String>);

impl TryFrom<Vec<String>> for Folders {
    type Error = Error;

    fn try_from(names: Vec<String>) -> Result<Self, Error> {
        let mut seen = HashSet::new();
        let is_bad = |f: &str| f != OTHER_FILES && (!is_plain_name(f) || is_launcher_dir(f));
        match names.iter().find(|f| is_bad(f) || !seen.insert(f.to_lowercase())) {
            Some(name) => Err(Error::Invalid(format!("the list of folders to sync holds '{name}'"))),
            None => Ok(Self(names)),
        }
    }
}

impl From<Folders> for Vec<String> {
    fn from(folders: Folders) -> Self {
        folders.0
    }
}

impl Deref for Folders {
    type Target = [String];

    fn deref(&self) -> &[String] {
        &self.0
    }
}

impl Folders {
    /// What the instance `meta` syncs without a choice of the user. `excluded` is
    /// the launcher's setting.
    pub(super) fn by_default(meta: &InstanceMeta, excluded: &[String]) -> Self {
        let is_excluded = |name: &str| {
            excluded.iter().any(|e| e.eq_ignore_ascii_case(name))
                || (meta.origin.is_managed() && FROM_PACK.contains(&name))
        };
        Self(DEFAULT_FOLDERS.iter().filter(|name| !is_excluded(name)).map(|name| name.to_string()).collect())
    }

    pub(super) fn has(&self, name: &str) -> bool {
        self.0.iter().any(|f| f == name)
    }

    /// The paths to sync, and always the launcher's record of the instance.
    pub(super) fn paths(&self) -> BTreeSet<String> {
        self.0.iter().filter(|f| *f != OTHER_FILES).cloned().chain([LAUNCHER_DIR.to_string()]).collect()
    }

    /// Leave out what is a link here: it leads to files that are not the instance's,
    /// so they are neither uploaded nor replaced.
    pub(super) fn without_links(mut self, dir: &Path) -> Self {
        self.0.retain(|name| !is_link(&dir.join(name)));
        self
    }

    /// With [`OTHER_FILES`], also name those that are in `dir`.
    pub(super) fn with_other_files(mut self, dir: &Path) -> Result<Self, Error> {
        if self.has(OTHER_FILES) {
            self.0.extend(other_files(dir)?);
            drop_repeated(&mut self.0);
            in_order(&mut self.0);
        }
        Ok(self)
    }

    pub(super) fn in_order(mut self) -> Self {
        in_order(&mut self.0);
        self
    }

    /// All names the user can choose from in `dir`: these, the usual ones and the
    /// other folders there. `others` are the files that [`OTHER_FILES`] stands for.
    pub(super) fn offered(&self, dir: &Path, others: &[String]) -> Result<Vec<String>, Error> {
        let mut names = self.0.clone();
        names.extend(DEFAULT_FOLDERS.map(String::from));
        names.extend(names_in(dir, |kind| !kind.is_file())?);
        names.retain(|name| !others.contains(name));
        // The chosen names come first, so a folder in another case is not a second one.
        drop_repeated(&mut names);
        in_order(&mut names);
        // For the user the rest comes last.
        names.sort_by_key(|name| name == OTHER_FILES);
        Ok(names)
    }
}

fn drop_repeated(names: &mut Vec<String>) {
    let mut seen = HashSet::new();
    names.retain(|name| seen.insert(name.to_lowercase()));
}

/// The usual folders first, then by name. Always the same order, as another one
/// would count as a change.
fn in_order(names: &mut [String]) {
    names.sort_by_key(|name| (DEFAULT_FOLDERS.iter().position(|d| d == name).unwrap_or(usize::MAX), name.clone()));
}

/// The names in `dir` of the kind that `wanted` says, without what is never synced.
fn names_in(dir: &Path, wanted: impl Fn(fs::FileType) -> bool) -> Result<Vec<String>, Error> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let never = NEVER_SYNCED.iter().any(|never| never.eq_ignore_ascii_case(&name));
        if !never && is_plain_name(&name) && !is_launcher_dir(&name) && wanted(entry.file_type()?) {
            names.push(name);
        }
    }
    Ok(names)
}

/// The names of the instance's [`OTHER_FILES`]. Logs, as Java writes one when it
/// crashes, are of no use elsewhere.
pub(super) fn other_files(dir: &Path) -> Result<Vec<String>, Error> {
    let mut names = names_in(dir, |kind| kind.is_file())?;
    names.retain(|name| {
        let is_known = DEFAULT_FOLDERS.iter().any(|known| known.eq_ignore_ascii_case(name));
        !is_known && !name.to_ascii_lowercase().ends_with(".log")
    });
    Ok(names)
}

/// Whether `path` leads elsewhere, also as a junction on Windows.
pub(super) fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_symlink())
}

/// The bytes in a file or folder, without what a link in it leads to.
pub(super) fn size(path: &Path) -> Result<Option<u64>, Error> {
    let meta = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        meta => meta?,
    };
    if !meta.is_dir() {
        return Ok(Some(meta.len()));
    }
    let mut total = 0;
    for entry in fs::read_dir(path)? {
        total += size(&entry?.path())?.unwrap_or(0);
    }
    Ok(Some(total))
}
