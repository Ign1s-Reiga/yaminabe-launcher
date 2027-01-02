use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use log::warn;
use yaminabe_launcher_shared::datamodels::{CloudInstance, InstanceMeta, OTHER_FILES};
use yaminabe_launcher_shared::error::Error;
use super::blocking;
use super::fingerprints::{self, Fingerprints, MOD_RECORDS, records};
use super::folders::{Folders, other_files};
use super::state::{PackState, Revision, SyncState};
use super::swap::{Swap, SwapFolders};
use crate::archive::{self, Archive};
use crate::cloud::registry::{ArchiveRef, CloudFolder, Manifest, archive_name};
use crate::cloud::storage::Target;
use crate::commands::instance::{LAUNCHER_DIR, instance_meta_file};
use crate::commands::launch::now_ms;
use crate::json::{read_json, replace_file, write_json};

/// Gets each step of a sync, in words for the user.
pub type Report<'a> = dyn Fn(&str) + Send + Sync + 'a;

/// What this computer has of an instance.
pub(super) struct Local {
    pub meta: InstanceMeta,
    pub state: SyncState,
    pub current: Fingerprints,
}

/// Moves revisions between the instance in `dir` and the cloud.
#[derive(Clone, Copy)]
pub struct Transfer<'a> {
    pub cloud: &'a CloudFolder<'a>,
    pub dir: &'a Path,
    pub report: &'a Report<'a>,
}

impl Transfer<'_> {
    /// Upload what changed. The result does not count until it is published.
    pub(super) async fn upload(&self, local: &Local, newest: &[Manifest]) -> Result<Revision, Error> {
        let Local { meta, state, current } = local;
        let synced = state.synced.as_ref();
        let last = newest.iter().chain(synced.map(|s| &s.manifest)).map(|m| m.instance.revision).max();
        let revision = last.unwrap_or(0) + 1;
        let folder = self.cloud.instance_folder(&meta.id).await?;
        let mut archives = Vec::new();
        let mut fingerprints = Fingerprints::default();
        let folders = state.folders.clone().unwrap_or_default();
        for path in folders.paths() {
            let Some(fingerprint) = current.get(&path) else { continue };
            // Only the newest revision's archives are sure not to be cleaned away.
            let known = synced
                .and_then(|s| s.unchanged(&path, current))
                .filter(|known| newest.iter().any(|m| m.archives.contains(known)));
            archives.push(match known {
                Some(known) => known.clone(),
                None => self.upload_path(&folder, &path, revision).await?,
            });
            fingerprints.set(&path, Some(fingerprint.clone()));
        }
        let instance = CloudInstance {
            id: meta.id.clone(),
            name: meta.name.clone(),
            game_version: meta.game_version.clone(),
            mod_loader: meta.mod_loader.clone(),
            folders: folders.into(),
            revision,
            synced_at: now_ms(),
            synced_by: crate::computer_name(),
        };
        Ok(Revision { manifest: Manifest::new(instance, archives), fingerprints })
    }

    async fn upload_path(&self, folder: &str, path: &str, revision: u64) -> Result<ArchiveRef, Error> {
        (self.report)(&format!("Packing {}", label(path)));
        let staging = SwapFolders::of(self.dir).staging();
        let packed = staging.join("upload.tar.gz");
        let Archive { size, sha1 } = {
            let (dir, path, packed) = (self.dir.to_path_buf(), path.to_string(), packed.clone());
            blocking(move || {
                fs::create_dir_all(&staging)?;
                archive::pack(&dir, &path, &packed)
            })
            .await?
        };
        // Without the dot, as some systems hide such files.
        let name = archive_name(path.trim_start_matches('.'), revision);
        let mut file = tokio::fs::File::open(&packed).await?;
        let progress = self.percent(format!("Uploading {}", label(path)), size);
        let target = Target::New { folder, name: &name };
        let file_id = self.cloud.storage.upload(target, &mut file, size, &sha1, progress).await?;
        drop(file);
        tokio::fs::remove_file(&packed).await?;
        Ok(ArchiveRef { path: path.to_string(), file_id, size, sha1 })
    }

    /// Make an uploaded revision count. `false` is a conflict.
    pub(super) async fn publish(&self, state: &mut SyncState, revision: Revision) -> Result<bool, Error> {
        let manifest = revision.manifest.clone();
        state.publishing = Some(revision);
        state.save(self.dir)?;
        if !self.cloud.publish(&manifest).await? {
            return Ok(false);
        }
        state.synced = state.publishing.take();
        state.switched_on_at = None;
        state.save(self.dir)?;
        if let Err(e) = self.cloud.clean(&manifest.instance.id).await {
            warn!("cannot delete old revisions of '{}': {e}", manifest.instance.name);
        }
        Ok(true)
    }

    /// Download what `manifest` has different, then swap it in. Until all of it has
    /// arrived, the instance stays as it is.
    pub(super) async fn download(&self, local: &Local, manifest: &Manifest) -> Result<SyncState, Error> {
        let Local { meta: own, state, current } = local;
        if manifest.archive_of(LAUNCHER_DIR).is_none() {
            return Err(no_settings());
        }
        let new = SwapFolders::of(self.dir).staging().join("new");
        fs::create_dir_all(&new)?;
        let mut fingerprints = Fingerprints::default();
        let mut swap = Swap::default();
        let folders = Folders::try_from(manifest.instance.folders.clone())?.without_links(self.dir);
        if folders.has(OTHER_FILES) {
            // The next sync would upload what is only here, although not chosen.
            let only_here = |name: &String| current.has(name) && !folders.iter().any(|f| f.eq_ignore_ascii_case(name));
            swap.removed.extend(other_files(self.dir)?.into_iter().filter(only_here));
        }
        let mut pack = state.pack;
        for path in folders.paths() {
            let Some(archive) = manifest.archive_of(&path) else {
                if current.has(&path) {
                    swap.removed.push(path);
                }
                continue;
            };
            if state.synced.as_ref().and_then(|s| s.unchanged(&path, current)) == Some(archive) {
                let fingerprint = if path == LAUNCHER_DIR {
                    // Another computer may have begun or stopped to sync the mods, and
                    // so whether the records of them count.
                    Some(fingerprints::of_records(self.dir, folders.has("mods"))?)
                } else {
                    current.get(&path).cloned()
                };
                fingerprints.set(&path, fingerprint);
                continue;
            }
            self.download_path(archive).await?;
            if path != LAUNCHER_DIR {
                let (at, name) = (new.join(&path), path.clone());
                let fingerprint = blocking(move || fingerprints::of_path(&at, &name)).await?;
                fingerprints.set(&path, fingerprint);
                swap.replaced.push(path);
                continue;
            }
            // The folder itself stays, as it also holds what is this computer's own.
            let meta = keep_own_settings(own, &new)?;
            if meta.origin.is_managed() && meta.origin != own.origin {
                pack = PackState::Missing;
            }
            if !folders.has("mods") {
                keep_own_mod_records(self.dir, &new)?;
            }
            fingerprints.set(&path, Some(fingerprints::of_records(&new, folders.has("mods"))?));
            let arrived = records(&new)?;
            let outdated = records(self.dir)?.into_iter().filter(|name| !arrived.contains(name));
            swap.removed.extend(outdated.map(|name| format!("{LAUNCHER_DIR}/{name}")));
            swap.replaced.extend(arrived.iter().map(|name| format!("{LAUNCHER_DIR}/{name}")));
        }
        let state = SyncState {
            enabled: state.enabled,
            folders: Some(folders),
            synced: Some(Revision { manifest: manifest.clone(), fingerprints }),
            cloud: Some(self.cloud.id().to_string()),
            publishing: None,
            pack,
            switched_on_at: None,
        };
        write_json(SyncState::file(&new), &state)?;
        let dir = self.dir.to_path_buf();
        blocking(move || SwapFolders::of(&dir).start(&swap)).await?;
        Ok(state)
    }

    /// The instance's settings in the revision `manifest`, without changing anything here.
    pub(super) async fn settings_in(&self, manifest: &Manifest) -> Result<InstanceMeta, Error> {
        let archive = manifest.archive_of(LAUNCHER_DIR).ok_or_else(no_settings)?;
        let new = SwapFolders::of(self.dir).staging().join("new");
        fs::create_dir_all(&new)?;
        self.download_path(archive).await?;
        let own = InstanceMeta { id: manifest.instance.id.clone(), ..Default::default() };
        let meta = keep_own_settings(&own, &new)?;
        let dir = self.dir.to_path_buf();
        blocking(move || SwapFolders::of(&dir).clear()).await?;
        Ok(meta)
    }

    /// Tell the cloud how long the instance was played, and note here what it knows of other
    /// computers. `computer` is the ID of this one. No change of a revision, so that it
    /// never makes the user choose one.
    pub(super) async fn share_play_time(&self, computer: &str) -> Result<(), Error> {
        let file = instance_meta_file(self.dir);
        let mut meta: InstanceMeta = read_json(&file)?;
        let there = self.cloud.share_play_time(&meta.id, computer, &meta.played).await?;
        let before = meta.played.clone();
        meta.add_played(&there);
        if meta.played != before { write_json(file, &meta) } else { Ok(()) }
    }

    /// Put what `archive` holds into the staging folder's `new/`.
    async fn download_path(&self, archive: &ArchiveRef) -> Result<(), Error> {
        let staging = SwapFolders::of(self.dir).staging();
        let packed = staging.join("download.tar.gz");
        let progress = self.percent(format!("Downloading {}", label(&archive.path)), archive.size);
        self.cloud.storage.download(&archive.file_id, archive.size, &packed, progress).await?;
        (self.report)(&format!("Unpacking {}", label(&archive.path)));
        let expected = Archive { size: archive.size, sha1: archive.sha1.clone() };
        let name = archive.path.clone();
        blocking(move || {
            let out = staging.join("out");
            archive::unpack(&packed, &name, &expected, &out)?;
            fs::remove_file(&packed)?;
            replace_file(&out.join(&name), &staging.join("new").join(&name))?;
            Ok(fs::remove_dir(&out)?)
        })
        .await
    }

    /// Report a transfer's progress, but only once for each percent.
    fn percent(&self, step: String, size: u64) -> impl Fn(u64) + Send + Sync {
        let last = AtomicU64::new(u64::MAX);
        move |done| {
            let percent = done * 100 / size.max(1);
            if last.swap(percent, Ordering::Relaxed) != percent {
                (self.report)(&format!("{step}: {percent}%"));
            }
        }
    }
}

/// Another computer's Java path and memory may not fit this one, and it may have
/// been played there earlier than here. Returns the settings with these kept.
fn keep_own_settings(own: &InstanceMeta, new: &Path) -> Result<InstanceMeta, Error> {
    let mut meta: InstanceMeta = read_json(instance_meta_file(new))?;
    if meta.id != own.id {
        return Err(Error::Invalid(format!("the cloud's copy belongs to another instance, '{}'", meta.name)));
    }
    meta.jre_path = own.jre_path.clone();
    meta.ram_mb = own.ram_mb;
    meta.last_played = meta.last_played.max(own.last_played);
    meta.add_played(&own.played);
    write_json(instance_meta_file(new), &meta)?;
    Ok(meta)
}

/// Without the mods themselves, another computer's list of them would be wrong here.
fn keep_own_mod_records(dir: &Path, new: &Path) -> Result<(), Error> {
    for name in MOD_RECORDS {
        let (own, new) = (dir.join(LAUNCHER_DIR).join(name), new.join(LAUNCHER_DIR).join(name));
        if own.try_exists()? {
            fs::copy(own, new)?;
        } else if new.try_exists()? {
            fs::remove_file(new)?;
        }
    }
    Ok(())
}

fn no_settings() -> Error {
    Error::Invalid("the cloud's revision has no instance settings".into())
}

fn label(path: &str) -> &str {
    if path == LAUNCHER_DIR { "settings" } else { path }
}
