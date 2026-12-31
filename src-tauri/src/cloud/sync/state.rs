use std::path::{Path, PathBuf};

use log::warn;
use serde::{Deserialize, Serialize};
use yaminabe_launcher_shared::datamodels::{CloudInstance, InstanceMeta, OTHER_FILES, SyncFolder, SyncSettings};
use yaminabe_launcher_shared::error::Error;
use super::fingerprints::{Fingerprints, of_records, of_records_with_sandbox_off};
use super::folders::{DEFAULT_FOLDERS, FROM_PACK, Folders, OLD_DEFAULT_FOLDERS, is_link, other_files, size};
use crate::cloud::registry::{ArchiveRef, Manifest};
use crate::commands::instance::{LAUNCHER_DIR, instance_meta_file};
use crate::commands::launch::now_ms;
use crate::json::{read_json, read_json_or_default, write_json};

/// What this computer knows about an instance's sync.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncState {
    /// Whether the user switched this instance's sync on or off. Without a choice
    /// the launcher's setting for all instances counts.
    pub(super) enabled: Option<bool>,
    /// The files and folders to sync, once the user chose them or they were
    /// synced. With [`OTHER_FILES`] also the names of those files at the last
    /// sync, so that one deleted since is known.
    pub(super) folders: Option<Folders>,
    /// The revision this computer last had in common with the cloud.
    pub(super) synced: Option<Revision>,
    /// The [`CloudFolder::id`] of the cloud that holds `synced`. Up to 1.7.4 none.
    ///
    /// [`CloudFolder::id`]: crate::cloud::registry::CloudFolder::id
    pub(super) cloud: Option<String>,
    /// One being published. It becomes `synced` if the cloud turns out to have
    /// it, as after a crash in between.
    pub(super) publishing: Option<Revision>,
    #[serde(default)]
    pub(super) pack: PackState,
    /// When the user switched the sync on, until the next sync that finds or makes a copy.
    /// One that was deleted before is uploaded again.
    pub(super) switched_on_at: Option<i64>,
}

/// How much this computer has of the modpack's version that a synced instance
/// came with, of what is not synced.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub enum PackState {
    /// All, or the user plays without the rest.
    #[default]
    Complete,
    /// It is still to be downloaded.
    Missing,
    /// Some of its mods could not be downloaded.
    Incomplete,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Revision {
    pub manifest: Manifest,
    pub fingerprints: Fingerprints,
}

impl Revision {
    /// The archive of `path`, if `path` is still as it was in this revision.
    pub fn unchanged(&self, path: &str, current: &Fingerprints) -> Option<&ArchiveRef> {
        let same = current.has(path) && self.fingerprints.get(path) == current.get(path);
        self.manifest.archive_of(path).filter(|_| same)
    }
}

impl SyncState {
    /// Where it is kept, from the instance's folder.
    pub(super) fn path() -> String {
        format!("{LAUNCHER_DIR}/sync.json")
    }

    pub(super) fn file(dir: &Path) -> PathBuf {
        dir.join(Self::path())
    }

    /// The state of the instance in `dir`.
    pub fn load(dir: &Path) -> Result<Self, Error> {
        let mut state: Self = match read_json_or_default(Self::file(dir)) {
            // As if never synced, which asks before it replaces anything.
            Err(Error::ParseJson(e)) => {
                warn!("the sync state of {} is damaged: {e}", dir.display());
                Self::default()
            }
            state => state?,
        };
        // Never synced, so this is only what 1.7.1 began with.
        let is_old = state.folders.as_ref().is_some_and(|folders| **folders == OLD_DEFAULT_FOLDERS);
        if is_old && state.synced.is_none() && state.publishing.is_none() && state.cloud.is_none() {
            state.folders = None;
        }
        Ok(state)
    }

    pub(super) fn save(&self, dir: &Path) -> Result<(), Error> {
        write_json(Self::file(dir), self)
    }

    /// Whether the instance is synced. `sync_all` is the launcher's setting.
    pub fn is_enabled(&self, sync_all: bool) -> bool {
        self.enabled.unwrap_or(sync_all)
    }

    /// No longer sync the instance, whose copy in the cloud was deleted. Switched on
    /// again, it is uploaded as if for the first time.
    pub(super) fn stop(&mut self) {
        self.enabled = Some(false);
        self.synced = None;
        self.publishing = None;
    }

    /// As [`Self::stop`], for the instance in `dir`.
    pub fn stop_in(dir: &Path) -> Result<(), Error> {
        let mut state = Self::load(dir)?;
        state.stop();
        state.save(dir)
    }

    /// Whether the cloud with the ID `cloud` has `there`, a newer revision. What
    /// changed here is not looked for, as that takes long.
    pub fn is_behind(&self, cloud: &str, there: &CloudInstance) -> bool {
        let Some(here) = self.synced.as_ref().map(|synced| &synced.manifest.instance) else { return true };
        if self.cloud.as_deref() == Some(cloud) { here.revision < there.revision } else { here != there }
    }

    /// Forget the common revision if it is from another cloud than `cloud`, whose
    /// `newest` revisions are counted anew. An older world there could otherwise
    /// have the higher number. Returns whether the state is to be saved.
    pub(super) fn settle_cloud(&mut self, cloud: &str, newest: &[Manifest]) -> bool {
        if self.cloud.as_deref() == Some(cloud) {
            return false;
        }
        self.synced.take_if(|synced| !newest.contains(&synced.manifest));
        self.cloud = Some(cloud.to_string());
        true
    }

    /// 1.7.1 also compared the records of mods that it did not sync, and 2.0 to 2.1.1
    /// that a sandbox is off. Compare without them from now on, if nothing has
    /// changed since. Returns whether it did so.
    pub(super) fn settle_records(&mut self, dir: &Path, current: &Fingerprints, with_mods: bool) -> Result<bool, Error> {
        let Some(synced) = &mut self.synced else { return Ok(false) };
        let (before, now) = (synced.fingerprints.get(LAUNCHER_DIR), current.get(LAUNCHER_DIR));
        if before == now {
            return Ok(false);
        }
        let as_before = [of_records(dir, true)?, of_records_with_sandbox_off(dir, with_mods)?];
        if !before.is_some_and(|before| as_before.contains(before)) {
            return Ok(false);
        }
        synced.fingerprints.set(LAUNCHER_DIR, now.cloned());
        Ok(true)
    }

    pub fn pack(&self) -> PackState {
        self.pack
    }

    /// Whether the modpack's download still has to bring the mods, without which
    /// the instance's worlds would lose what these had added.
    pub fn are_mods_missing(&self) -> bool {
        self.pack == PackState::Missing && !self.folders.as_ref().is_some_and(|folders| folders.has("mods"))
    }

    /// Note how much of its modpack the instance in `dir` has now.
    pub fn set_pack(dir: &Path, pack: PackState) -> Result<(), Error> {
        let state = Self::load(dir)?;
        if state.pack != pack { Self { pack, ..state }.save(dir) } else { Ok(()) }
    }

    /// What is synced, which the modpack's download for the sync leaves alone.
    pub fn synced_folders(&self) -> Vec<String> {
        self.folders.iter().flat_map(|folders| folders.iter().cloned()).collect()
    }

    /// Where that download only adds new files, if it is not synced, as what is there
    /// stays as each computer has it.
    pub fn usual_folders() -> Vec<String> {
        DEFAULT_FOLDERS.iter().filter(|name| !FROM_PACK.contains(name)).map(|name| name.to_string()).collect()
    }

    /// The files and folders of the instance `meta` to sync. `excluded` is the
    /// launcher's setting.
    pub(super) fn folders_of(&self, meta: &InstanceMeta, excluded: &[String]) -> Folders {
        self.folders.clone().unwrap_or_else(|| Folders::by_default(meta, excluded))
    }

    /// Whether and what the instance in `dir` syncs, for the user to change.
    /// `sync_all` and `excluded` are the launcher's settings.
    pub fn settings(dir: &Path, sync_all: bool, excluded: &[String]) -> Result<SyncSettings, Error> {
        let state = Self::load(dir)?;
        let chosen = state.folders_of(&read_json(instance_meta_file(dir))?, excluded);
        let others = other_files(dir)?;
        let mut others_size = None;
        for name in &others {
            *others_size.get_or_insert(0) += size(&dir.join(name))?.unwrap_or(0);
        }
        let row = |name: String| {
            let link = is_link(&dir.join(&name));
            let size = match name.as_str() {
                OTHER_FILES => others_size,
                _ if link => None,
                name => size(&dir.join(name))?,
            };
            Ok(SyncFolder { chosen: !link && chosen.has(&name), link, size, name })
        };
        Ok(SyncSettings {
            enabled: state.is_enabled(sync_all),
            folders: chosen.offered(dir, &others)?.into_iter().map(row).collect::<Result<_, Error>>()?,
            last: state.synced.map(|s| s.manifest.instance),
        })
    }

    /// Save what `Some` holds. Switching the sync off leaves the cloud's copy.
    pub fn save_settings(dir: &Path, enabled: Option<bool>, folders: Option<Vec<String>>) -> Result<(), Error> {
        let mut state = Self::load(dir)?;
        if enabled.is_some() && enabled != state.enabled {
            state.switched_on_at = (enabled == Some(true)).then(now_ms);
            state.enabled = enabled;
        }
        if let Some(folders) = folders {
            state.folders = Some(Folders::try_from(folders)?.in_order());
        }
        state.save(dir)
    }
}
