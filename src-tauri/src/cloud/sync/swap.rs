use std::fs;
use std::path::{Path, PathBuf};

use log::{info, warn};
use serde::{Deserialize, Serialize};
use yaminabe_launcher_shared::error::Error;
use super::state::SyncState;
use crate::archive::{is_instance_record, is_plain_name};
use crate::commands::instance::{LAUNCHER_DIR, is_launcher_dir};
use crate::json::{read_json, replace_file, write_json};

/// All of these are in `.launcher/`, so on the instance's drive, where moving a
/// folder is one step. Here are files on their way up or down. Worthless after a
/// sync that failed.
pub(super) const STAGING_DIR: &str = "sync-staging";
/// A download that is complete, and is being swapped with the instance's files.
pub(super) const READY_DIR: &str = "sync-ready";
/// What the last download replaced.
pub(super) const BACKUP_DIR: &str = "sync-backup";

pub(super) const SWAP_FILE: &str = "swap.json";

/// What a finished download still has to do. Kept beside it, so that a swap cut
/// short by a crash can be finished. `new/` also holds the state to save.
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Swap {
    /// Paths that `new/` holds.
    pub replaced: Vec<String>,
    /// Paths that the revision no longer has.
    pub removed: Vec<String>,
}

/// Where a sync of the instance in `dir` keeps its files.
pub(super) struct SwapFolders<'a> {
    dir: &'a Path,
    launcher: PathBuf,
    ready: PathBuf,
}

impl<'a> SwapFolders<'a> {
    pub fn of(dir: &'a Path) -> Self {
        let launcher = dir.join(LAUNCHER_DIR);
        Self { dir, ready: launcher.join(READY_DIR), launcher }
    }

    pub fn staging(&self) -> PathBuf {
        self.launcher.join(STAGING_DIR)
    }

    /// Do `swap` with the complete download in the staging folder.
    pub fn start(&self, swap: &Swap) -> Result<(), Error> {
        let staging = self.staging();
        write_json(staging.join(SWAP_FILE), swap)?;
        replace_file(&staging, &self.ready)?;
        self.finish()
    }

    /// Delete what the last download replaced.
    pub fn drop_backup(&self) -> Result<(), Error> {
        match fs::remove_dir_all(self.launcher.join(BACKUP_DIR)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Swap a complete download with the instance's files, and keep those as the
    /// backup. Does nothing without one. If a step fails, as while a program has a
    /// file open, the instance gets its files back and the download is dropped. Each
    /// step can be done again, so this also finishes a swap that a crash cut short.
    /// Nothing may use the instance before.
    pub fn finish(&self) -> Result<(), Error> {
        if self.ready.try_exists()? {
            let swap: Swap = read_json(self.ready.join(SWAP_FILE))?;
            // The instance's folder can be shared or copied, so its files are not trusted.
            if let Some(path) = swap.replaced.iter().chain(&swap.removed).find(|path| !is_swap_path(path)) {
                return Err(Error::Invalid(format!("an unfinished sync holds the path '{path}'")));
            }
            if let Err(e) = self.apply(&swap) {
                if let Err(undo) = self.undo(&swap) {
                    warn!("cannot undo the failed sync of {}, so it is finished later: {undo}", self.dir.display());
                }
                return Err(e);
            }
            info!("swapped in the synced files of {}", self.dir.display());
        }
        if let Err(e) = self.clear() {
            warn!("cannot remove what a sync left in {}: {e}", self.dir.display());
        }
        Ok(())
    }

    fn apply(&self, swap: &Swap) -> Result<(), Error> {
        let (new, old) = (self.ready.join("new"), self.ready.join("old"));
        // Made only once needed, as its absence says that there is nothing to back up.
        let set_aside = |path: &str| {
            let to = old.join(path);
            fs::create_dir_all(to.parent().unwrap_or(&old)).map(|()| to)
        };
        for path in &swap.removed {
            if self.dir.join(path).try_exists()? {
                replace_file(&self.dir.join(path), &set_aside(path)?)?;
            }
        }
        // The state comes last, as it says that the instance has the revision.
        for path in swap.replaced.iter().chain([&SyncState::path()]) {
            let (from, to) = (new.join(path), self.dir.join(path));
            // Already moved, before the swap was cut short.
            if !from.try_exists()? {
                continue;
            }
            if to.is_file() && from.is_file() {
                // Copied, so that instance.json is never missing.
                fs::copy(&to, set_aside(path)?)?;
            } else if to.try_exists()? {
                replace_file(&to, &set_aside(path)?)?;
            }
            replace_file(&from, &to)?;
        }
        // From here on the swap is done, and only its backup and leftovers remain.
        Ok(replace_file(&self.ready, &self.staging())?)
    }

    /// Put everything back as it was before [`Self::apply`], and drop the download.
    /// After each step the swap could also still be finished.
    fn undo(&self, swap: &Swap) -> Result<(), Error> {
        let (new, old) = (self.ready.join("new"), self.ready.join("old"));
        let state = SyncState::path();
        for path in swap.replaced.iter().chain([&state]) {
            if !new.join(path).try_exists()? && self.dir.join(path).try_exists()? {
                replace_file(&self.dir.join(path), &new.join(path))?;
            }
        }
        for path in swap.replaced.iter().chain(&swap.removed).chain([&state]) {
            // One still in place was at most copied, maybe not to its end.
            if !self.dir.join(path).try_exists()? && old.join(path).try_exists()? {
                replace_file(&old.join(path), &self.dir.join(path))?;
            }
        }
        // Or it would count as a backup.
        remove_dir(&old)?;
        replace_file(&self.ready, &self.staging())?;
        self.clear()
    }

    /// Remove what a sync left behind, once the files that it replaced are the backup.
    pub fn clear(&self) -> Result<(), Error> {
        let old = self.staging().join("old");
        if old.try_exists()? {
            let backup = self.launcher.join(BACKUP_DIR);
            remove_dir(&backup)?;
            replace_file(&old, &backup)?;
        }
        remove_dir(&self.staging())
    }
}

/// Finish the swap in the instance's folder `dir`, if one was cut short. Nothing
/// may use the instance before.
pub fn finish_swap(dir: &Path) -> Result<(), Error> {
    SwapFolders::of(dir).finish()
}

/// Finish the swaps that a crash or shutdown cut short in the instances under
/// `root`.
pub fn finish_swaps(root: &Path) {
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        if let Err(e) = finish_swap(&entry.path()) {
            warn!("cannot finish the sync of {}: {e}", entry.path().display());
        }
    }
}

/// Whether a swap may touch `path`: a file or folder of the instance, or one of
/// the launcher's records.
fn is_swap_path(path: &str) -> bool {
    match path.split_once('/') {
        Some((dir, record)) => dir == LAUNCHER_DIR && is_plain_name(record) && is_instance_record(record),
        None => is_plain_name(path) && !is_launcher_dir(path),
    }
}

fn remove_dir(path: &Path) -> Result<(), Error> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}
