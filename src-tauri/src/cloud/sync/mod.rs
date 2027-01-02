mod fingerprints;
mod folders;
mod state;
mod swap;
#[cfg(test)]
mod tests;
mod transfer;

pub use folders::Folders;
pub use state::{PackState, SyncState};
pub use swap::{finish_swap, finish_swaps};
pub use transfer::Transfer;

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use log::warn;
use yaminabe_launcher_shared::datamodels::{CloudInstance, InstanceMeta, OTHER_FILES, SyncChoice, SyncOutcome};
use yaminabe_launcher_shared::error::Error;
use fingerprints::Fingerprints;
use folders::other_files;
use swap::SwapFolders;
use transfer::Local;
use super::registry::Manifest;
use crate::commands::instance::instance_meta_file;
use crate::commands::launch::now_ms;
use crate::json::read_json;

/// How long a launch waits for each answer of the cloud. A download it then
/// starts may take longer.
pub const LAUNCH_ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, PartialEq)]
enum Step<'a> {
    Nothing,
    Upload,
    Download(&'a Manifest),
    Ask,
}

impl<'a> Step<'a> {
    /// Choose what to do, given whether this computer changed something and the
    /// cloud's newest revision, of which there are several after uploads at once.
    fn choose(
        synced: Option<&Manifest>,
        changed: bool,
        newest: &'a [Manifest],
        keep: Option<&SyncChoice>,
    ) -> Self {
        let in_step = matches!(newest, [only] if Some(only) == synced);
        if in_step && !changed {
            return Step::Nothing;
        }
        // Another computer may have uploaded since the question, which is then asked again.
        match keep {
            Some(SyncChoice::Here(shown)) => {
                let known = newest.iter().all(|m| Some(m) == synced || shown.contains(&m.instance));
                return if known { Step::Upload } else { Step::Ask };
            }
            Some(SyncChoice::Cloud(chosen)) => {
                return newest.iter().find(|m| m.instance == *chosen).map_or(Step::Ask, Step::Download);
            }
            None => {}
        }
        match newest {
            // Never uploaded, or gone without the launcher's note that it was deleted.
            [] => Step::Upload,
            _ if in_step => Step::Upload,
            // An older one than before is the storage not showing the newest yet, or the
            // user having deleted that.
            [only] if !changed && synced.is_some_and(|s| s.instance.revision < only.instance.revision) => Step::Download(only),
            _ => Step::Ask,
        }
    }
}

/// One sync of an instance, whose activity slot the caller holds.
pub struct SyncRun<'a> {
    pub transfer: Transfer<'a>,
    /// The launcher's setting.
    pub excluded: &'a [String],
    /// Answers an earlier [`SyncOutcome::Conflict`].
    pub keep: Option<&'a SyncChoice>,
    /// Whether the game waits for this. Changes made only here then wait for a later
    /// sync, as uploading them would hold up the game, and count as up to date.
    pub launching: bool,
}

impl SyncRun<'_> {
    /// Bring the instance and the cloud in step.
    pub async fn run(&self) -> Result<SyncOutcome, Error> {
        let dir = self.transfer.dir.to_path_buf();
        blocking(move || {
            finish_swap(&dir)?;
            SwapFolders::of(&dir).clear()
        })
        .await?;
        let outcome = self.sync().await;
        let dir = self.transfer.dir.to_path_buf();
        if let Err(e) = blocking(move || SwapFolders::of(&dir).clear()).await {
            warn!("cannot remove what a sync left behind: {e}");
        }
        // A launch only waits for it if the instance was played elsewhere.
        let shares = match &outcome {
            Ok(SyncOutcome::Downloaded) => true,
            Ok(SyncOutcome::UpToDate | SyncOutcome::Uploaded) => !self.launching,
            _ => false,
        };
        if shares && let Err(e) = self.in_time(self.transfer.share_play_time(&crate::computer_name())).await {
            warn!("cannot share the play time of {}: {e}", self.transfer.dir.display());
        }
        outcome
    }

    async fn sync(&self) -> Result<SyncOutcome, Error> {
        let Transfer { cloud, dir, .. } = self.transfer;
        let meta: InstanceMeta = read_json(instance_meta_file(dir))?;
        let mut state = SyncState::load(dir)?;
        let newest = self.in_time(cloud.newest(&meta.id)).await?;
        if state.settle_cloud(cloud.id(), &newest) {
            state.save(dir)?;
        }
        self.settle_publishing(&mut state, &newest).await?;
        // Any deletion of what is there now comes after the switch.
        if !newest.is_empty() && state.switched_on_at.take().is_some() {
            state.save(dir)?;
        }
        // Without a common revision, the user has switched the sync on again since.
        if newest.is_empty()
            && state.synced.is_some()
            && let Some(deleted_at) = self.in_time(cloud.deleted_at(&meta.id)).await?
        {
            state.stop();
            // shortcut: compares the clocks of two computers, use the storage's times if they differ too much.
            if state.switched_on_at.is_none_or(|at| at <= deleted_at) {
                state.save(dir)?;
                return Ok(SyncOutcome::Removed);
            }
            state.enabled = Some(true);
        }

        let folders = state.folders_of(&meta, self.excluded).without_links(dir).with_other_files(dir)?;
        let paths = compared_paths(dir, &folders, &newest, &meta.id)?;
        let current = {
            let (dir, paths, with_mods) = (dir.to_path_buf(), paths.clone(), folders.has("mods"));
            blocking(move || Fingerprints::of(&dir, &paths, with_mods)).await?
        };
        if state.settle_records(dir, &current, folders.has("mods"))? {
            state.save(dir)?;
        }
        // A folder new in the cloud also counts as changed if this computer has one.
        let changed = state.synced.as_ref().is_none_or(|synced| {
            !Folders::try_from(synced.manifest.instance.folders.clone()).is_ok_and(|before| {
                before.paths() == folders.paths() && before.has(OTHER_FILES) == folders.has(OTHER_FILES)
            }) || paths.iter().any(|path| current.get(path) != synced.fingerprints.get(path))
        });
        state.folders = Some(folders);
        let local = Local { meta, state, current };

        match Step::choose(local.state.synced.as_ref().map(|s| &s.manifest), changed, &newest, self.keep) {
            Step::Nothing => Ok(SyncOutcome::UpToDate),
            Step::Ask => Ok(conflict(&newest, &local.state)),
            // One the user chose is uploaded, or the question would come back.
            Step::Upload if self.launching && self.keep.is_none() => Ok(SyncOutcome::UpToDate),
            Step::Upload => self.upload(local, &newest).await,
            Step::Download(manifest) => self.download(&local, manifest, newest.len() > 1).await,
        }
    }

    /// Await the cloud's answer, but not for long while a game waits.
    async fn in_time<T>(&self, work: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
        answer_within(if self.launching { LAUNCH_ANSWER_TIMEOUT } else { Duration::MAX }, work).await
    }

    /// Find out whether a revision whose publishing broke off arrived after all.
    async fn settle_publishing(&self, state: &mut SyncState, newest: &[Manifest]) -> Result<(), Error> {
        let Transfer { cloud, dir, .. } = self.transfer;
        // Another computer may have uploaded a later one since.
        if let Some(p) = &state.publishing
            && (newest.contains(&p.manifest) || self.in_time(cloud.has(&p.manifest)).await?)
        {
            state.synced = state.publishing.take();
            state.save(dir)?;
            if let [only] = newest {
                self.in_time(cloud.save_entry(&only.instance)).await?;
            }
        }
        Ok(())
    }

    async fn upload(&self, mut local: Local, newest: &[Manifest]) -> Result<SyncOutcome, Error> {
        let cloud = self.transfer.cloud;
        let (id, computer) = (local.meta.id.clone(), crate::computer_name());
        // It stays if the upload breaks off, as this computer then has what the others lack.
        if let Err(e) = cloud.set_uploading(&id, &computer, true).await {
            warn!("cannot tell other computers that '{}' is being uploaded: {e}", local.meta.name);
        }
        let work = async {
            if let Err(e) = cloud.remove_left_overs(&id).await {
                warn!("cannot remove what broken uploads left in the cloud: {e}");
            }
            let revision = self.transfer.upload(&local, newest).await?;
            self.transfer.publish(&mut local.state, revision).await
        };
        if cloud.locked(&id, &computer, work).await? {
            return Ok(SyncOutcome::Uploaded);
        }
        Ok(conflict(&cloud.newest(&id).await?, &local.state))
    }

    /// `settles` says that the user chose `manifest` among several newest ones.
    async fn download(&self, local: &Local, manifest: &Manifest, settles: bool) -> Result<SyncOutcome, Error> {
        let cloud = self.transfer.cloud;
        let InstanceMeta { id, name, .. } = &local.meta;
        let computer = crate::computer_name();
        let mut state = self.transfer.download(local, manifest).await?;
        // An upload that broke off earlier is given up for this version.
        if let Err(e) = self.in_time(cloud.set_uploading(id, &computer, false)).await {
            warn!("cannot tell other computers that '{name}' is not being uploaded: {e}");
        }
        if settles {
            // Published again as the only newest one, so that no other
            // computer has to choose as well.
            let mut revision = state.synced.clone().expect("a download sets it");
            let instance = CloudInstance {
                revision: manifest.instance.revision + 1,
                synced_at: now_ms(),
                synced_by: computer.clone(),
                ..manifest.instance.clone()
            };
            // Not in the format of an older launcher that uploaded the chosen one.
            revision.manifest = Manifest::new(instance, revision.manifest.archives);
            // The files are swapped in already, so this is no failure. The next sync asks again.
            match cloud.locked(id, &computer, self.transfer.publish(&mut state, revision)).await {
                Ok(true) => {}
                Ok(false) => warn!("another computer has uploaded '{name}' meanwhile"),
                Err(e) => warn!("cannot make the chosen version of '{name}' the only one: {e}"),
            }
        }
        Ok(SyncOutcome::Downloaded)
    }
}

impl Transfer<'_> {
    /// The revision to download of an instance this computer does not have, and its
    /// settings, which say what modpack to install first. Its new folder stays as it is.
    pub async fn find_new(&self, id: &str) -> Result<(Manifest, InstanceMeta), Error> {
        // Of several after uploads at once, the next sync asks which to keep.
        let manifest = self.cloud.newest(id).await?.into_iter().max_by_key(|m| m.instance.synced_at);
        let manifest = manifest.ok_or_else(|| Error::Cloud("this instance is not there any more.".into()))?;
        folders_in(&manifest, id)?;
        let meta = self.settings_in(&manifest).await?;
        Ok((manifest, meta))
    }

    /// Download the revision `manifest` over what its modpack put into the new folder,
    /// and keep the instance synced. `own` is what this computer decides itself, with
    /// the origin of that modpack, and `pack` how much of it arrived.
    pub async fn download_new(&self, manifest: &Manifest, own: InstanceMeta, pack: PackState) -> Result<(), Error> {
        let state = SyncState { enabled: Some(true), pack, ..Default::default() };
        self.download(&Local { meta: own, state, current: Fingerprints::default() }, manifest).await?;
        if let Err(e) = self.share_play_time(&crate::computer_name()).await {
            warn!("cannot get the play time of {}: {e}", self.dir.display());
        }
        // Only what the modpack had just brought, and nothing of the user. The instance
        // is complete, so this is no failure.
        let dir = self.dir.to_path_buf();
        if let Err(e) = blocking(move || SwapFolders::of(&dir).drop_backup()).await {
            warn!("cannot remove what the cloud's files replaced in {}: {e}", self.dir.display());
        }
        Ok(())
    }
}

/// The paths in which the instance `id` may differ from the cloud's `newest`
/// revisions, given the `folders` that this computer syncs.
fn compared_paths(dir: &Path, folders: &Folders, newest: &[Manifest], id: &str) -> Result<BTreeSet<String>, Error> {
    let mut paths = folders.paths();
    for manifest in newest {
        let there = folders_in(manifest, id)?;
        let has_others = there.has(OTHER_FILES);
        paths.extend(there.without_links(dir).paths());
        // Also those that only this computer has, or a download would mix them in unasked.
        if has_others {
            let mut here = other_files(dir)?;
            here.retain(|name| !paths.iter().any(|path| path.eq_ignore_ascii_case(name)));
            paths.extend(here);
        }
    }
    Ok(paths)
}

/// The folders of a manifest, which has to be about the instance `id`.
fn folders_in(manifest: &Manifest, id: &str) -> Result<Folders, Error> {
    let CloudInstance { id: found, name, folders, .. } = &manifest.instance;
    if found != id {
        return Err(Error::Invalid(format!("the cloud's copy belongs to another instance, '{name}'")));
    }
    folders.clone().try_into()
}

/// The question for the user, without the revision this computer has itself.
fn conflict(newest: &[Manifest], state: &SyncState) -> SyncOutcome {
    let own = [&state.synced, &state.publishing].map(|r| r.as_ref().map(|r| &r.manifest));
    SyncOutcome::Conflict(newest.iter().filter(|m| !own.contains(&Some(*m))).map(|m| m.instance.clone()).collect())
}

/// Do `work` in the cloud, but give up after `limit`, before all the repeats.
pub async fn answer_within<T>(limit: Duration, work: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
    let answer = tokio::time::timeout(limit, work).await;
    answer.unwrap_or_else(|_| Err(Error::Cloud("the storage did not answer in time.".into())))
}

/// Run file work that takes long off the async threads.
pub(super) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, Error> + Send + 'static) -> Result<T, Error> {
    tokio::task::spawn_blocking(work).await.map_err(std::io::Error::other)?
}
