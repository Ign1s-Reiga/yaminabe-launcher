use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::super::backup::{Checksum, PackBackup};
use super::super::overrides::{open_zip, Overrides};
use super::super::pack_files::{
    align_states, failed_entries, installed_entries, owned_names, pack_files_file, path_key, recorded_entry,
    relative_path, remove_dropped, safe_destination, settle_entry, settle_present, settle_retried, target_for,
    toggle_twin, Keep, ModStates,
};
use super::super::site::{PackGame, PackSite, PackTask, StagedZip};
use super::super::download_each;
use super::api::{name_entries_by_project, selected_file, ResolvedFiles, Version};
use super::mrpack::{read_index, read_local_modpack, resolve_loader, MrpackFile, MrpackIndex, INDEX_NAME};
use crate::commands::instance::{
    instance_meta_file, is_bare_file_name, replace_modlist_entries, replace_modlist_entries_for_file_ids,
    upsert_modlist_entries,
};
use crate::http_utils::{download_resource, fetch_json, sha1_hex};
use crate::json::{read_json, write_json};
use log::{info, warn};
use yaminabe_launcher_shared::datamodels::{
    DownloadSource, InstanceMeta, LocalModpackInfo, ModListEntry, ModState, ProjectFileTarget,
};
use yaminabe_launcher_shared::error::Error;

/// Modrinth, whose packs are `.mrpack` files. Each file of one is fetched straight
/// from the URLs that its index lists, so nothing here needs an API key. A file
/// that cannot be fetched is recorded rather than ending the install.
pub struct Modrinth;

impl PackSite for Modrinth {
    fn read_local(zip: &Path) -> Result<LocalModpackInfo, Error> {
        read_local_modpack(zip)
    }

    async fn download_zip(task: &PackTask<'_>, source: &DownloadSource) -> Result<PathBuf, Error> {
        let DownloadSource::Modrinth { version_id, .. } = source else {
            return Err(Error::Unsupported("not a Modrinth modpack source".to_string()));
        };
        let client = &task.state.http_client;
        let url = format!("https://api.modrinth.com/v2/version/{version_id}");
        let version = fetch_json(client, &url).send::<Version>().await?;
        let file = selected_file(&version)
            .ok_or_else(|| Error::NotExists(format!("Modrinth version {version_id} lists no file")))?;

        // The name comes from the API, not from us; refuse one that would stage the
        // zip outside the instance's cache directory.
        if !is_bare_file_name(&file.filename) {
            return Err(Error::Invalid(format!(
                "Modrinth version {version_id} names its file '{}'",
                file.filename
            )));
        }
        let cache_path = task.dir.join(ProjectFileTarget::Modpack.directory()).join(&file.filename);
        download_resource(client, &file.url, &file.hashes.sha1, cache_path.clone()).await?;
        Ok(cache_path)
    }

    async fn install_zip(
        task: &PackTask<'_>,
        zip: &Path,
        source: DownloadSource,
        category: String,
    ) -> Result<InstanceMeta, Error> {
        let PackTask { job, dir, state, .. } = *task;
        let mut pack = Pack::open(task, zip).await?;
        let claimed = pack.claimed(dir);
        let sync = PackSync {
            index: &pack.index,
            instance_path: dir,
            previous: &HashMap::new(),
            states: &ModStates::default(),
            claimed: &claimed,
            client: &state.http_client,
        };
        job.step("Downloading mods");
        let synced = sync.run(|done, total| job.step(&format!("Downloading mods ({done}/{total})"))).await?;

        // After the downloads, not before: the format has overrides win over what a
        // pack lists, and download_resource replaces a file whose hash does not
        // match — so extracting first would let the stock jar overwrite a patched
        // one the pack deliberately ships.
        job.step("Extracting files");
        pack.overrides().extract(dir, task.keep, None, &synced.paths)?;

        job.step("Finalizing");
        let mut entries: Vec<ModListEntry> = synced.entries.into_iter().map(|(_, entry)| entry).collect();
        name_entries_by_project(&mut entries, &state.http_client).await;
        upsert_modlist_entries(dir, entries)?;
        // Also the kept ones, for an upgrade after they are no longer synced.
        let installed_paths = [with_overrides(synced.paths, &pack.shipped_overrides), pack.kept.clone()].concat();
        write_json(pack_files_file(dir), &installed_paths)?;

        let mut meta = InstanceMeta {
            id: job.id.to_string(),
            name: job.name.to_string(),
            description: pack.description(),
            category,
            origin: source,
            ..InstanceMeta::default()
        };
        pack.game.record_in(&mut meta);

        info!(
            "Installed '{}' from {} (MC {}, {})",
            job.name,
            zip.display(),
            pack.game.mc_version,
            pack.game.mod_loader
        );
        Ok(meta)
    }

    /// Files the new version still ships are downloaded, unless their hash says
    /// they are unchanged, and files it no longer ships are deleted. The user's
    /// saves, configs and screenshots stay.
    async fn upgrade_zip(task: &PackTask<'_>, zip: &Path, source: DownloadSource) -> Result<(), Error> {
        let kept = task.keep.all_and_worlds(task.dir);
        let task = &PackTask { keep: Keep { all: &kept, ..task.keep }, ..*task };
        let PackTask { job, dir, state, .. } = *task;
        let mut pack = Pack::open(task, zip).await?;

        // Read before anything is written: this is the record of what the instance
        // had, and it is only replaced once the new files are on disk.
        let previous = installed_entries(dir);
        let mut installed_before = installed_before(dir, &previous)?;
        installed_before.retain(|path| !task.keeps(path));
        let states = ModStates::read(dir, &previous, &installed_before);
        let pack_paths = pack.paths(dir);
        let claimed = pack.claimed(dir);
        // An upgrade that stops partway is tried again, and that try reads off disk
        // which mods are off, so a new file beside its disabled copy is turned off.
        let keep_off = || {
            align_states(dir, pack_paths.iter().map(|path| (path.as_str(), None)), &states, &claimed);
        };

        // A pack can also list settings among its downloads.
        let backup = PackBackup::of(dir);
        for file in pack.index.files.iter().filter(|file| file.wanted_by_client()) {
            backup.save(&file.path, Checksum::Sha1(file.hashes.sha1.clone()))?;
        }

        job.step("Updating mods");
        let sync = PackSync {
            index: &pack.index,
            instance_path: dir,
            previous: &previous,
            states: &states,
            claimed: &claimed,
            client: &state.http_client,
        };
        let synced = sync
            .run(|done, total| job.step(&format!("Updating mods ({done}/{total})")))
            .await
            .inspect_err(|_| keep_off())?;

        // Only now that the new files are down: a failure before this point leaves
        // the old instance intact rather than stripped of mods it still lists.
        // Before the overrides, which may put a folder where a dropped file was.
        let installed_paths = with_overrides(synced.paths.clone(), &pack.shipped_overrides);
        let mut recorded = remove_dropped(dir, &installed_before, installed_paths, &claimed, &synced.kept);
        // They are the pack's too, for an upgrade after they are no longer synced.
        recorded.append(&mut pack.kept);

        job.step("Extracting files");
        let extracted = pack.overrides().extract(dir, task.keep, Some(&backup), &synced.paths);
        keep_off();
        extracted?;

        // The lookup that names the new files also says which project each comes
        // from, which is how a mod's new version, under a new name, is matched to
        // the old one the user turned off.
        job.step("Finalizing");
        let resolved = ResolvedFiles::of(synced.entries.iter().map(|(_, entry)| entry), &state.http_client).await;
        let placed = synced.entries.iter().filter_map(|(relative, entry)| {
            Some((relative.as_deref()?, resolved.project(&entry.sha1)))
        });
        let overridden = pack.shipped_overrides.iter().map(|path| (path.as_str(), None));
        let turned_off = align_states(dir, placed.chain(overridden), &states, &claimed);
        let mut entries: Vec<ModListEntry> = synced
            .entries
            .into_iter()
            .map(|(relative, mut entry)| {
                let project = resolved.project(&entry.sha1);
                settle_entry(&mut entry, relative.as_deref(), project.as_ref(), &turned_off, &states);
                entry
            })
            .collect();
        resolved.name(&mut entries);
        // The new pack defines the mod set outright, so the list is replaced rather
        // than merged — a merge would keep rows for jars just deleted.
        if !task.keeps_mods() {
            replace_modlist_entries(dir, entries)?;
            write_json(pack_files_file(dir), &recorded)?;
        }

        let mut meta: InstanceMeta = read_json(instance_meta_file(dir))?;
        meta.description = pack.description();
        meta.origin = source;
        pack.game.record_in(&mut meta);
        write_json(instance_meta_file(dir), &meta)?;

        info!("Upgraded '{}' (MC {}, {})", job.name, pack.game.mc_version, pack.game.mod_loader);
        Ok(())
    }

    async fn retry(task: &PackTask<'_>, source: DownloadSource) -> Result<(), Error> {
        let zip = StagedZip(Self::download_zip(task, &source).await?);
        let mut archive = open_zip(&zip.0)?;
        let mut index = read_index(&mut archive)?;
        let mut overrides = Overrides::new(&mut archive, &OVERRIDE_TREES).paths(task.dir)?;
        leave_out_kept(&mut index, &mut overrides, task.dir, task.keep);
        retry_failed(index, task.dir, &overrides, &task.state.http_client).await
    }
}

/// Download the files of `index` again whose row in the mod list says that they did
/// not arrive. What the user has linked or put there since stays as it is.
async fn retry_failed(
    mut index: MrpackIndex,
    dir: &Path,
    overrides: &[String],
    client: &reqwest::Client,
) -> Result<(), Error> {
    let failed = failed_entries(dir);
    let claimed = claimed_paths(&index, dir, overrides);
    let mut settled = Vec::new();
    index.files.retain(|file| {
        let row = failed.get(&file_name_of(Path::new(&file.path)));
        let did_not_arrive = |row: &&ModListEntry| {
            row.sha1 == file.hashes.sha1 && Some(row.target) == target_for(&file.path) && file.wanted_by_client()
        };
        let Some(row) = row.filter(did_not_arrive) else { return false };
        let present = settle_present(dir, &file.path, row, &claimed);
        let is_missing = present.is_none();
        settled.extend(present);
        is_missing && !file.downloads.is_empty()
    });
    let mut done: Vec<String> = index.files.iter().map(|file| file_name_of(Path::new(&file.path))).collect();
    done.extend(settled.iter().map(|entry| entry.file_name.clone()));
    let (previous, states) = (HashMap::new(), ModStates::default());
    let sync = PackSync { index: &index, instance_path: dir, previous: &previous, states: &states, claimed: &claimed, client };
    let (paths, mut entries): (Vec<Option<String>>, Vec<ModListEntry>) =
        sync.run(|_, _| {}).await?.entries.into_iter().unzip();
    name_entries_by_project(&mut entries, client).await;
    for (relative, entry) in paths.iter().zip(&mut entries) {
        if let (Some(relative), Some(before)) = (relative, failed.get(&entry.file_name)) {
            settle_retried(dir, relative, before, entry);
        }
    }
    entries.extend(settled.into_iter().filter(|entry| entry.target.tracks_modlist()));
    replace_modlist_entries_for_file_ids(dir, &[], &done, entries)
}

/// The trees a pack's overrides ship in, in the order they are applied:
/// `client-overrides/` exists precisely to win on a client.
const OVERRIDE_TREES: [&str; 2] = ["overrides/", "client-overrides/"];

/// An opened `.mrpack` with its game and loader already installed.
struct Pack {
    archive: zip::ZipArchive<std::fs::File>,
    index: MrpackIndex,
    game: PackGame,
    /// What the overrides write into the directories a pack owns. Known before the
    /// downloads, as it is part of what this version claims, which is what tells a
    /// `.disabled` file of the pack's own from a mod's twin.
    shipped_overrides: Vec<String>,
    /// What the pack ships but the instance keeps its own of. Neither the index
    /// nor the overrides above still name it.
    kept: Vec<String>,
}

impl Pack {
    async fn open(task: &PackTask<'_>, zip: &Path) -> Result<Self, Error> {
        let mut archive = open_zip(zip)?;
        let mut index = read_index(&mut archive)?;
        let mc_version = index
            .dependencies
            .get("minecraft")
            .cloned()
            .ok_or_else(|| Error::Invalid(format!("{INDEX_NAME} names no Minecraft version")))?;
        let (mod_loader, loader_version) = resolve_loader(&index.dependencies);
        let game = task.ensure_game(mc_version, mod_loader, loader_version).await?;
        let mut shipped_overrides = Overrides::new(&mut archive, &OVERRIDE_TREES).paths(task.dir)?;
        let kept = leave_out_kept(&mut index, &mut shipped_overrides, task.dir, task.keep);
        Ok(Self { archive, index, game, shipped_overrides, kept })
    }

    fn overrides(&mut self) -> Overrides<'_, std::fs::File> {
        Overrides::new(&mut self.archive, &OVERRIDE_TREES)
    }

    fn paths(&self, instance_path: &Path) -> Vec<String> {
        pack_paths(&self.index, instance_path, &self.shipped_overrides)
    }

    fn claimed(&self, instance_path: &Path) -> HashSet<String> {
        claimed_paths(&self.index, instance_path, &self.shipped_overrides)
    }

    /// The pack's own blurb where it ships one; its name is all a pack without a
    /// summary offers.
    fn description(&self) -> String {
        let MrpackIndex { name, summary, .. } = &self.index;
        if summary.is_empty() { name.clone() } else { summary.clone() }
    }
}

/// Take what the instance keeps out of what the pack ships, and return its paths.
fn leave_out_kept(
    index: &mut MrpackIndex,
    overrides: &mut Vec<String>,
    instance_path: &Path,
    keep: Keep<'_>,
) -> Vec<String> {
    let mut kept = pack_paths(index, instance_path, overrides);
    kept.retain(|path| keep.holds(instance_path, path));
    index.files.retain(|file| !keep.holds(instance_path, &file.path));
    overrides.retain(|path| !keep.holds(instance_path, path));
    kept
}

/// What this version installs through its index or its overrides. The index is
/// resolved as [`PackSync`] resolves each path, so the spellings compare.
fn pack_paths(index: &MrpackIndex, instance_path: &Path, overrides: &[String]) -> Vec<String> {
    index
        .files
        .iter()
        .filter(|file| file.wanted_by_client())
        .filter_map(|file| safe_destination(instance_path, &file.path))
        .filter_map(|dest| relative_path(instance_path, &dest))
        .chain(overrides.iter().cloned())
        .collect()
}

/// The [`pack_paths`], keyed by [`path_key`].
fn claimed_paths(index: &MrpackIndex, instance_path: &Path, overrides: &[String]) -> HashSet<String> {
    pack_paths(index, instance_path, overrides).iter().map(|path| path_key(path)).collect()
}

/// `paths` and those of the `overrides` that are not among them.
fn with_overrides(mut paths: Vec<String>, overrides: &[String]) -> Vec<String> {
    for path in overrides {
        if !paths.contains(path) {
            paths.push(path.clone());
        }
    }
    paths
}

/// What the previous version of the pack put on disk.
///
/// Absence of the record is the test, not emptiness: a pack that ships nothing a
/// client wants writes `[]`, and reading that as "no record" would fall back to
/// the mod list and delete mods the user added themselves. A record that cannot be
/// read is an error, as taking it for empty would orphan everything it named.
fn installed_before(instance_path: &Path, previous: &HashMap<String, ModListEntry>) -> Result<Vec<String>, Error> {
    let record = pack_files_file(instance_path);
    if record.exists() { read_json(record) } else { Ok(paths_from_modlist(previous)) }
}

/// The mod list read as pack paths, for an instance predating `pack_files.json`.
/// This is the last moment to read it, as the upgrade replaces the list.
///
/// A mod list holds bare file names, so the directory is the one its target
/// names. That is exact for the mods it tracks, which live flat under `mods/`.
fn paths_from_modlist(previous: &HashMap<String, ModListEntry>) -> Vec<String> {
    previous
        .values()
        .map(|entry| format!("{}/{}", entry.target.directory(), entry.file_name))
        .collect()
}

/// The name a path ends in, for the modlist.
fn file_name_of(dest: &Path) -> String {
    dest.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Whether `previous` is the same file the index now lists. Compared by hash,
/// not by name: a pack can ship a different jar under a name it used before.
fn is_unchanged(previous: &ModListEntry, file: &MrpackFile) -> bool {
    !previous.sha1.is_empty() && previous.sha1.eq_ignore_ascii_case(&file.hashes.sha1)
}

/// Remove what the previous version left at a path this run claims but could
/// not write. Left there it loads against the upgraded pack while the mod list
/// reports the file missing, so disk and record would disagree.
///
/// A failure here stops the upgrade. Reporting the file missing while it is
/// still on disk and still loading is the mismatch this exists to prevent, so
/// there is nothing useful to do but leave the instance as it was and let the
/// user retry once whatever holds the file has let go.
fn clear_stale(
    dest: &Path,
    relative: &str,
    target: Option<ProjectFileTarget>,
    claimed: &HashSet<String>,
) -> Result<(), Error> {
    for path in owned_names(dest, relative, target, claimed) {
        if path.exists() {
            std::fs::remove_file(&path)
                .map_err(|e| Error::Invalid(format!("cannot remove the superseded {}: {e}", path.display())))?;
        }
    }
    Ok(())
}

/// One file's worth of work, owned so it can be handed to a task of its own.
struct PlannedDownload {
    /// The index's own path, for logging.
    path: String,
    /// Where it goes, spelled as [`claimed_paths`] spells it.
    relative: String,
    dest: PathBuf,
    /// `None` when the mod list does not model where this file goes.
    target: Option<ProjectFileTarget>,
    sha1: String,
    downloads: Vec<String>,
    file_size: u64,
}

impl PlannedDownload {
    /// Try each URL the index lists in turn. They are mirrors of one file, so the
    /// first that works wins and only the last error is worth reporting.
    async fn fetch(&self, client: &reqwest::Client) -> Result<(), Error> {
        let mut last = Error::Invalid(format!("no download URL for {}", self.path));
        for url in &self.downloads {
            match download_resource(client, url, &self.sha1, self.dest.clone()).await {
                Ok(()) => return Ok(()),
                Err(e) => {
                    warn!("mirror {url} failed for {}: {e}", self.path);
                    last = e;
                }
            }
        }
        Err(last)
    }
}

/// What one pass over a pack's index put on disk.
#[derive(Default)]
struct SyncedPack {
    /// Mod-list rows — the mods, plus any file awaiting a hand-supplied copy —
    /// each with the path its file was put at, `None` for one never placed.
    entries: Vec<(Option<String>, ModListEntry)>,
    /// Instance-relative path of every file installed, which is what tells a later
    /// upgrade that a version has dropped one: the mod list holds only mods, keyed
    /// on bare names that two directories can share.
    paths: Vec<String>,
    /// The `.disabled` paths of unchanged mods kept where they sat, which no
    /// clean-up may take for a file the old version dropped.
    kept: Vec<String>,
}

impl SyncedPack {
    /// Record a file that cannot even be attempted the same way as a failed
    /// download, so the Mods tab offers to link it rather than the install
    /// reporting success with the file quietly absent.
    fn record_unfetched(&mut self, file: &MrpackFile, reason: &str) {
        warn!("{}: {reason}", file.path);
        let Some(target) = target_for(&file.path) else { return };
        let (name, sha1) = (file_name_of(Path::new(&file.path)), file.hashes.sha1.clone());
        self.entries.push((None, unnamed_entry(name, sha1, target, file.file_size, ModState::DownloadFailed)));
    }
}

/// A mod-list row for a file whose project is not looked up yet.
fn unnamed_entry(file_name: String, sha1: String, target: ProjectFileTarget, size: u64, state: ModState) -> ModListEntry {
    ModListEntry {
        file_name,
        project_name: String::new(),
        icon_url: None,
        sha1,
        source: DownloadSource::Manual,
        target,
        size,
        state,
        disabled_when_linked: false,
    }
}

/// Puts the files the index lists into the instance under their plain names, and
/// tells what a mod list should say about them. Turning mods off is left to
/// [`align_states`], once the old version is gone — except that a mod `states`
/// has off whose hash has not changed is kept where it sits, under its
/// `.disabled` name, rather than fetched again beside it.
struct PackSync<'a> {
    index: &'a MrpackIndex,
    instance_path: &'a Path,
    /// The mod list before, by file name.
    previous: &'a HashMap<String, ModListEntry>,
    states: &'a ModStates,
    /// The [`claimed_paths`].
    claimed: &'a HashSet<String>,
    client: &'a reqwest::Client,
}

impl PackSync<'_> {
    /// `report` gets how many of how many files are downloaded.
    ///
    /// Only the network work is concurrent. What each result then does to the
    /// instance stays in order, so two files never race over the same directory
    /// and a failure still stops the run.
    async fn run(&self, report: impl Fn(usize, usize)) -> Result<SyncedPack, Error> {
        let mut synced = SyncedPack::default();
        let mut planned = Vec::new();
        // Planned first, so every file that will not be fetched is settled before
        // any is, and each task owns what it needs.
        for file in self.index.files.iter().filter(|file| file.wanted_by_client()) {
            planned.extend(self.plan(file, &mut synced)?);
        }
        let fetch = |file: PlannedDownload| {
            let client = self.client.clone();
            async move {
                let outcome = file.fetch(&client).await;
                (file, outcome)
            }
        };
        for (file, outcome) in download_each(planned, fetch, report).await? {
            self.record(file, outcome, &mut synced)?;
        }
        Ok(synced)
    }

    /// The download that `file` needs, or `None` once it is settled without one.
    fn plan(&self, file: &MrpackFile, synced: &mut SyncedPack) -> Result<Option<PlannedDownload>, Error> {
        let target = target_for(&file.path);
        let placed = safe_destination(self.instance_path, &file.path)
            .and_then(|dest| relative_path(self.instance_path, &dest).map(|relative| (dest, relative)));
        let Some((dest, relative)) = placed else {
            synced.record_unfetched(file, "unusable path");
            return Ok(None);
        };

        // Recorded here rather than after a successful fetch, so that no branch
        // below can drop it. A path missing from this list reads as "the new
        // version dropped that file" and gets deleted — which for an unchanged
        // disabled mod would mean deleting the very file being kept.
        //
        // A file this run could not fetch is recorded too: the user may supply
        // it by hand later, and it is the pack's file either way.
        synced.paths.push(relative.clone());

        // `download_resource` treats an absent hash as "whatever is there is
        // fine" and skips the fetch, so a previous version's jar sitting at
        // this name would be kept and reported as the new one. Clearing it first
        // is what makes the fetch happen, and keeps disk and record agreeing.
        if file.downloads.is_empty() || file.hashes.sha1.is_empty() {
            clear_stale(&dest, &relative, target, self.claimed)?;
        }
        if file.downloads.is_empty() {
            synced.record_unfetched(file, "no download URL");
            return Ok(None);
        }

        if let Some(entry) = self.unchanged_off(file, &dest, &relative) {
            synced.kept.push(format!("{relative}.disabled"));
            let entry = ModListEntry { state: ModState::Disabled, ..entry.clone() };
            synced.entries.push((Some(relative), entry));
            return Ok(None);
        }

        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        Ok(Some(PlannedDownload {
            path: file.path.clone(),
            relative,
            dest,
            target,
            sha1: file.hashes.sha1.clone(),
            downloads: file.downloads.clone(),
            file_size: file.file_size,
        }))
    }

    /// The row of a mod that is turned off and has not changed. It sits under its
    /// twin, and that one's bytes have to match too: a failed upgrade may have left
    /// another build under the name.
    fn unchanged_off(&self, file: &MrpackFile, dest: &Path, relative: &str) -> Option<&ModListEntry> {
        let entry = recorded_entry(self.previous, relative)?;
        if !is_unchanged(entry, file) || !self.states.was_disabled(relative, None) {
            return None;
        }
        let twin = std::fs::read(toggle_twin(dest, relative, target_for(&file.path), self.claimed)?).ok()?;
        sha1_hex(&twin).eq_ignore_ascii_case(&file.hashes.sha1).then_some(entry)
    }

    /// Note how a download went, and clear what a failed one was to replace.
    fn record(&self, file: PlannedDownload, outcome: Result<(), Error>, synced: &mut SyncedPack) -> Result<(), Error> {
        let state = match outcome {
            Ok(()) => ModState::Enabled,
            Err(e) => {
                warn!("download failed for {}: {e}; marking for manual install", file.path);
                clear_stale(&file.dest, &file.relative, file.target, self.claimed)?;
                ModState::DownloadFailed
            }
        };
        // Only mods are tracked once installed; anything else is tracked solely
        // to drive the link prompt when it could not be fetched.
        let is_tracked = |target: &ProjectFileTarget| target.tracks_modlist() || state == ModState::DownloadFailed;
        let Some(target) = file.target.filter(is_tracked) else { return Ok(()) };
        // The index states a size; fall back to the file itself when it does
        // not, so a mod never lists as 0 B once it is on disk.
        let size = match (file.file_size, state) {
            (0, ModState::DownloadFailed) => 0,
            (0, _) => std::fs::metadata(&file.dest).map(|m| m.len()).unwrap_or(0),
            (size, _) => size,
        };
        let entry = unnamed_entry(file_name_of(&file.dest), file.sha1, target, size, state);
        synced.entries.push((Some(file.relative), entry));
        Ok(())
    }
}

#[cfg(test)]
mod upgrade_tests {
    use super::super::super::pack_files::{
        align_states, disabled_path, path_key, remove_pack_file, ModStates,
    };
    use super::super::mrpack::{MrpackFile, MrpackHashes};
    use super::is_unchanged;
    use std::collections::{HashMap, HashSet};
    use std::path::{Path, PathBuf};
    use yaminabe_launcher_shared::datamodels::{
        DownloadSource, ModListEntry, ModState, ProjectFileTarget, ProjectId,
    };
    use yaminabe_launcher_shared::error::Error;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("yaminabe-upgrade-{name}"));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(dir.join("mods")).expect("create mods dir");
        dir
    }

    fn entry(file_name: &str, sha1: &str, state: ModState) -> ModListEntry {
        ModListEntry {
            file_name: file_name.to_string(),
            project_name: String::new(),
            icon_url: None,
            sha1: sha1.to_string(),
            source: DownloadSource::Manual,
            target: ProjectFileTarget::Mod,
            size: 0,
            state,
            disabled_when_linked: false,
        }
    }

    /// `entry`, as the mod list records it once Modrinth has named its project.
    fn of_project(entry: ModListEntry, project_id: &str) -> ModListEntry {
        ModListEntry {
            source: DownloadSource::Modrinth {
                project_id: project_id.to_string(),
                version_id: String::new(),
            },
            ..entry
        }
    }

    async fn sync(
        index: &super::MrpackIndex,
        dir: &Path,
        previous: &HashMap<String, ModListEntry>,
        states: &ModStates,
        claimed: &HashSet<String>,
    ) -> Result<super::SyncedPack, Error> {
        let client = &reqwest::Client::new();
        super::PackSync { index, instance_path: dir, previous, states, claimed, client }.run(|_, _| {}).await
    }

    /// Nothing listens on the port of the URL, so each download fails.
    #[tokio::test]
    async fn a_retry_leaves_what_the_user_linked_alone() {
        let dir = temp_dir("retry");
        let file = |path: &str, sha1: &str, downloads: &[&str]| MrpackFile {
            path: path.to_string(),
            downloads: downloads.iter().map(|url| url.to_string()).collect(),
            ..indexed(sha1)
        };
        let dead = ["http://127.0.0.1:9/x.jar"];
        let arrived = crate::http_utils::sha1_hex(b"here");
        let mut index = index_with(file("mods/linked.jar", "", &[]));
        index.files.extend([
            file("mods/linked-too.jar", "", &dead),
            file("mods/missing.jar", "aa", &dead),
            file("mods/off.jar", &arrived, &dead),
            file("mods/by-hand.jar", "", &dead),
            file("mods/patched.jar", "bb", &dead),
            file("mods/sub/nested.jar", "cc", &dead),
        ]);
        std::fs::create_dir(dir.join("mods/sub")).unwrap();
        for name in ["linked.jar", "linked-too.jar", "off.jar", "by-hand.jar", "patched.jar", "sub/nested.jar"] {
            std::fs::write(dir.join("mods").join(name), "here").unwrap();
        }
        let failed = ModState::DownloadFailed;
        let rows = vec![
            entry("linked.jar", "", ModState::Enabled),
            entry("linked-too.jar", "", ModState::Enabled),
            entry("missing.jar", "aa", failed),
            ModListEntry { disabled_when_linked: true, ..entry("off.jar", &arrived, failed) },
            entry("by-hand.jar", "", failed),
            entry("patched.jar", "bb", failed),
            ModListEntry { disabled_when_linked: true, ..entry("nested.jar", "cc", failed) },
        ];
        crate::commands::instance::replace_modlist_entries(&dir, rows).unwrap();
        super::retry_failed(index, &dir, &["mods/patched.jar".to_string()], &reqwest::Client::new()).await.unwrap();

        let states = super::installed_entries(&dir);
        let state = |name: &str| states[name].state;
        assert_eq!([state("linked.jar"), state("linked-too.jar"), state("missing.jar")], [ModState::Enabled, ModState::Enabled, failed]);
        assert!(dir.join("mods/linked.jar").exists() && dir.join("mods/linked-too.jar").exists());
        assert_eq!(state("off.jar"), ModState::Disabled, "the user had it off");
        assert!(dir.join("mods/off.jar.disabled").exists() && !dir.join("mods/off.jar").exists());
        for name in ["by-hand.jar", "patched.jar"] {
            assert!(dir.join("mods").join(name).exists(), "{name}");
            assert_eq!((state(name), &states[name].sha1), (ModState::Enabled, &arrived), "{name}");
        }
        assert_eq!(state("nested.jar"), ModState::Disabled);
        assert!(dir.join("mods/sub/nested.jar.disabled").exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    fn index_with(file: MrpackFile) -> super::MrpackIndex {
        super::MrpackIndex {
            name: String::new(),
            version_id: String::new(),
            summary: String::new(),
            files: vec![file],
            dependencies: HashMap::new(),
        }
    }

    fn indexed(sha1: &str) -> MrpackFile {
        MrpackFile {
            path: "mods/a.jar".to_string(),
            hashes: MrpackHashes { sha1: sha1.to_string() },
            env: None,
            downloads: vec![],
            file_size: 0,
        }
    }

    /// Neither fetched nor cleared, not even where the pack has no way to fetch it.
    #[tokio::test]
    async fn a_file_in_a_synced_folder_is_left_alone() {
        let dir = temp_dir("synced");
        std::fs::write(dir.join("mods/a.jar"), "synced").unwrap();
        let mut index = index_with(indexed("abc"));
        index.files.push(MrpackFile { path: "resourcepacks/a.zip".to_string(), ..indexed("abc") });
        let mut overrides = vec!["mods/core.jar".to_string(), "shaderpacks/a.zip".to_string()];
        let kept = super::leave_out_kept(&mut index, &mut overrides, &dir, super::Keep { all: &["Mods".to_string()], present: &[] });
        assert_eq!(kept, ["mods/a.jar", "mods/core.jar"]);
        assert_eq!(overrides, ["shaderpacks/a.zip"]);

        let synced = sync(&index, &dir, &HashMap::new(), &ModStates::default(), &HashSet::new()).await.unwrap();
        assert_eq!(synced.paths, ["resourcepacks/a.zip"]);
        assert_eq!(std::fs::read_to_string(dir.join("mods/a.jar")).unwrap(), "synced");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_file_is_unchanged_only_when_its_hash_matches() {
        let installed = entry("a.jar", "ABC123", ModState::Enabled);
        assert!(is_unchanged(&installed, &indexed("abc123")));
        assert!(!is_unchanged(&installed, &indexed("def456")));

        // Nothing to compare against is not a match: re-fetching is the safe
        // reading, since the alternative is keeping a file that may differ.
        let unhashed = entry("a.jar", "", ModState::Enabled);
        assert!(!is_unchanged(&unhashed, &indexed("")));
    }

    /// A dropped mod the user had disabled is on disk under its `.disabled`
    /// name, so deleting only the plain name would leave it loading against the
    /// upgraded pack.
    #[test]
    fn dropping_a_disabled_mod_removes_the_file_it_really_has() {
        let dir = temp_dir("disabled");
        let disabled = dir.join("mods").join("old.jar.disabled");
        std::fs::write(&disabled, b"jar").expect("write disabled jar");

        assert!(!remove_pack_file(&dir, "mods/old.jar", &HashSet::new()));
        assert!(!disabled.exists(), "the .disabled file should be gone");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A mirror failure leaves the previous jar at that name on disk.
    /// `download_resource` only replaces a file once it has verified bytes, so
    /// the upgrade has to clear it: the pack no longer ships that build, and
    /// the mod list already calls the file missing.
    #[tokio::test]
    async fn a_failed_replacement_does_not_leave_the_old_jar_behind() {
        let dir = temp_dir("failed-replacement");
        let jar = dir.join("mods").join("a.jar");
        std::fs::write(&jar, b"the previous version").expect("write old jar");

        // No mirrors reachable: the index points at a host that cannot serve it.
        let index = index_with(MrpackFile {
            path: "mods/a.jar".to_string(),
            hashes: MrpackHashes { sha1: "0000000000000000000000000000000000000000".to_string() },
            env: None,
            downloads: vec!["http://127.0.0.1:1/nope.jar".to_string()],
            file_size: 0,
        });
        let previous = HashMap::from([(
            "a.jar".to_string(),
            entry("a.jar", "aaaa", ModState::Enabled),
        )]);

        let synced = sync(&index, &dir, &previous, &ModStates::default(), &HashSet::new())
            .await
            .expect("sync");

        assert!(!jar.exists(), "the superseded jar must not survive a failed fetch");
        assert_eq!(synced.entries.len(), 1);
        assert_eq!(synced.entries[0].1.state, ModState::DownloadFailed);
        // Recorded even though the fetch failed: the file is the pack's, and the
        // user may supply it by hand before the next upgrade.
        assert_eq!(synced.paths, vec!["mods/a.jar".to_string()]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A new version of a mod the user turned off is fetched, not kept. When it
    /// cannot be, the old disabled copy goes too: it is the build the pack no
    /// longer ships, and left there it would read as the new one.
    #[tokio::test]
    async fn a_failed_new_version_leaves_no_old_disabled_copy() {
        let dir = temp_dir("changed-disabled");
        let disabled = dir.join("mods").join("a.jar.disabled");
        std::fs::write(&disabled, b"the previous version").expect("write disabled jar");

        let index = index_with(MrpackFile {
            path: "mods/a.jar".to_string(),
            hashes: MrpackHashes { sha1: "a1b2c3".to_string() },
            env: None,
            downloads: vec![String::new()],
            file_size: 0,
        });
        // Recorded under a different hash, so this is a new build of it.
        let previous = HashMap::from([(
            "a.jar".to_string(),
            entry("a.jar", "0ld0ld", ModState::Disabled),
        )]);
        let states = ModStates::read(&dir, &previous, &[]);

        let synced = sync(&index, &dir, &previous, &states, &HashSet::new())
            .await
            .expect("sync");

        assert!(!disabled.exists(), "the superseded disabled copy must not survive");
        assert!(!dir.join("mods").join("a.jar").exists(), "and it must not come back enabled");
        assert_eq!(synced.entries.len(), 1);
        assert_eq!(synced.entries[0].1.state, ModState::DownloadFailed);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// An unchanged disabled mod is kept without being fetched, and its path
    /// still has to reach the record: a path missing from it reads as dropped,
    /// so the upgrade would delete the very file it just decided to keep.
    #[tokio::test]
    async fn a_kept_disabled_mod_is_still_recorded_as_installed() {
        let dir = temp_dir("kept-disabled");
        let disabled = dir.join("mods").join("a.jar.disabled");
        std::fs::write(&disabled, b"jar").expect("write disabled jar");
        let sha1 = crate::http_utils::sha1_hex(b"jar");

        let index = index_with(MrpackFile {
            path: "mods/a.jar".to_string(),
            hashes: MrpackHashes { sha1: sha1.clone() },
            env: None,
            downloads: vec!["http://127.0.0.1:1/nope.jar".to_string()],
            file_size: 0,
        });
        let previous = HashMap::from([(
            "a.jar".to_string(),
            entry("a.jar", &sha1, ModState::Disabled),
        )]);
        let states = ModStates::read(&dir, &previous, &[]);

        let synced = sync(&index, &dir, &previous, &states, &HashSet::new())
            .await
            .expect("sync");

        assert!(disabled.exists(), "the kept file must be left where it is");
        assert_eq!(synced.entries.len(), 1);
        assert_eq!(synced.entries[0].1.state, ModState::Disabled);
        assert_eq!(synced.paths, vec!["mods/a.jar".to_string()]);
        assert_eq!(synced.kept, vec!["mods/a.jar.disabled".to_string()]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Two directories can hold the same file name — a pack shipping a matching
    /// resource pack and data pack is the ordinary case. The record keeps the
    /// whole path, so dropping one does not read as dropping the other.
    #[test]
    fn a_name_two_directories_share_is_recorded_once_per_directory() {
        let dir = temp_dir("same-name");
        assert_eq!(
            super::relative_path(&dir, &dir.join("resourcepacks").join("extras.zip")),
            Some("resourcepacks/extras.zip".to_string())
        );
        assert_eq!(
            super::relative_path(&dir, &dir.join("datapacks").join("extras.zip")),
            Some("datapacks/extras.zip".to_string())
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Removal follows the recorded path rather than rebuilding one from the
    /// target directory, so a file the pack nests is still found.
    #[test]
    fn a_dropped_file_is_removed_from_where_the_pack_put_it() {
        let dir = temp_dir("nested");
        let nested = dir.join("mods").join("sub");
        std::fs::create_dir_all(&nested).expect("create nested dir");
        let jar = nested.join("a.jar");
        std::fs::write(&jar, b"jar").expect("write nested jar");

        assert!(!remove_pack_file(&dir, "mods/sub/a.jar", &HashSet::new()));
        assert!(!jar.exists(), "a nested file must be removed where it actually is");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `<name>.disabled` is a legal path for a pack to ship. When the new
    /// version ships it and the old one shipped `<name>`, removing the old file
    /// must not take the new one with it as though it were a disabled twin.
    #[test]
    fn removal_keeps_a_disabled_suffix_path_the_new_version_ships() {
        let dir = temp_dir("alias");
        let shipped_file = dir.join("mods").join("a.jar.disabled");
        std::fs::write(&shipped_file, b"the new pack's own file").expect("write shipped file");

        let shipped = HashSet::from([super::path_key("mods/a.jar.disabled")]);
        assert!(!remove_pack_file(&dir, "mods/a.jar", &shipped));

        assert!(shipped_file.exists(), "a path the new version ships is not an alias to delete");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Without a hash there is nothing to check bytes against, and
    /// `download_resource` reads an absent hash as "whatever is there will do"
    /// — so the previous version's jar would pass and be reported as the new
    /// one. It has to be refused before it gets that far.
    #[tokio::test]
    async fn a_file_with_no_hash_is_not_taken_on_trust() {
        let dir = temp_dir("no-hash");
        let jar = dir.join("mods").join("a.jar");
        std::fs::write(&jar, b"the previous version").expect("write old jar");

        let index = index_with(MrpackFile {
            path: "mods/a.jar".to_string(),
            hashes: MrpackHashes { sha1: String::new() },
            env: None,
            downloads: vec!["http://127.0.0.1:1/nope.jar".to_string()],
            file_size: 0,
        });

        let synced = sync(&index, &dir, &HashMap::new(), &ModStates::default(), &HashSet::new())
            .await
            .expect("sync");

        // Never adopted: whatever the outcome, the previous version's jar is
        // not reported as the new one.
        assert_eq!(synced.entries.len(), 1);
        assert_eq!(synced.entries[0].1.state, ModState::DownloadFailed);
        // Cleared before the fetch, because `download_resource` skips a file
        // that is already there when it has no hash to judge it by. The fetch
        // then fails here, so nothing replaces it — and disk agrees with the
        // mod list, which says the file is missing.
        assert!(!jar.exists(), "the superseded jar must not be left behind");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A pack listing a file it supplies no URL for is the same situation as one
    /// whose every mirror failed: the name is claimed, nothing was written, and
    /// the previous version's copy must not be left to load in its place.
    #[tokio::test]
    async fn a_file_with_no_url_does_not_leave_the_old_one_behind() {
        let dir = temp_dir("no-url");
        let jar = dir.join("mods").join("a.jar");
        std::fs::write(&jar, b"the previous version").expect("write old jar");

        let index = index_with(MrpackFile {
            path: "mods/a.jar".to_string(),
            hashes: MrpackHashes { sha1: "a1b2c3".to_string() },
            env: None,
            downloads: vec![],
            file_size: 0,
        });

        let synced = sync(&index, &dir, &HashMap::new(), &ModStates::default(), &HashSet::new())
            .await
            .expect("sync");

        assert!(!jar.exists(), "the superseded jar must not survive");
        assert_eq!(synced.paths, vec!["mods/a.jar".to_string()]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The launcher only toggles mods, so only there does `.disabled` name a
    /// file the pack owns. A backup the user made beside a config file is
    /// theirs, whatever it is called.
    #[test]
    fn removal_leaves_a_disabled_suffix_outside_mods_alone() {
        let dir = temp_dir("alias-nonmod");
        std::fs::create_dir_all(dir.join("resourcepacks")).expect("create dir");
        let backup = dir.join("resourcepacks").join("theme.zip.disabled");
        std::fs::write(&backup, b"the user's own copy").expect("write backup");

        assert!(!remove_pack_file(&dir, "resourcepacks/theme.zip", &HashSet::new()));
        assert!(backup.exists(), "only mods use the .disabled suffix");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A nested mod shares a name with a flat one the user turned off. The mod
    /// list holds bare names, so it can only speak for the flat file; inheriting
    /// its state would keep a mod the pack means to be on.
    #[tokio::test]
    async fn a_nested_mod_does_not_inherit_a_flat_one_s_state() {
        let dir = temp_dir("nested-state");
        std::fs::write(dir.join("mods").join("a.jar.disabled"), b"the flat one").expect("write twin");
        let index = index_with(MrpackFile {
            path: "mods/sub/a.jar".to_string(),
            hashes: MrpackHashes { sha1: "a1b2c3".to_string() },
            env: None,
            downloads: vec!["http://127.0.0.1:1/nope.jar".to_string()],
            file_size: 0,
        });
        let previous = HashMap::from([(
            "a.jar".to_string(),
            entry("a.jar", "a1b2c3", ModState::Disabled),
        )]);
        let states = ModStates::read(&dir, &previous, &[]);

        let synced = sync(&index, &dir, &previous, &states, &HashSet::new())
            .await
            .expect("sync");

        assert_eq!(synced.paths, vec!["mods/sub/a.jar".to_string()]);
        assert_ne!(synced.entries[0].1.state, ModState::Disabled);
        assert!(synced.kept.is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Clearing a mod's path takes the `.disabled` copy with it, since both
    /// names are the pack's file under the launcher's own rule. That is why the
    /// disable has to be read before any clear: read afterwards, the disk says
    /// nothing and a mod the user turned off is planned as enabled.
    #[test]
    fn clearing_a_mod_takes_its_disabled_copy_too() {
        let dir = temp_dir("clear-takes-disabled");
        let dest = dir.join("mods").join("a.jar");
        let disabled = disabled_path(&dest);
        std::fs::write(&dest, b"the version on disk").expect("write dest");
        std::fs::write(&disabled, b"the version the user turned off").expect("write disabled");

        super::clear_stale(&dest, "mods/a.jar", Some(ProjectFileTarget::Mod), &HashSet::new())
            .expect("clear");

        assert!(!dest.exists());
        assert!(
            !disabled.exists(),
            "the disabled copy survives, so reading the disable after a clear would still work"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A pack may ship `a.jar` and `a.jar.disabled` side by side. When only
    /// `a.jar` fails to arrive, clearing what stood at its name must not take
    /// the other with it: that file is the pack's own, just verified, and the
    /// mod list records it as installed.
    #[tokio::test]
    async fn a_failed_mod_does_not_clear_a_twin_the_pack_ships() {
        let dir = temp_dir("shipped-twin");
        let twin = dir.join("mods").join("a.jar.disabled");
        std::fs::write(&twin, b"the pack's alternate build").expect("write twin");
        let unreachable = vec!["http://127.0.0.1:1/nope.jar".to_string()];
        let mut index = index_with(MrpackFile {
            path: "mods/a.jar".to_string(),
            hashes: MrpackHashes { sha1: "a1b2c3".to_string() },
            env: None,
            downloads: unreachable.clone(),
            file_size: 0,
        });
        // Already on disk under the hash the index names, so it arrives without
        // a fetch while `a.jar` cannot.
        index.files.push(MrpackFile {
            path: "mods/a.jar.disabled".to_string(),
            hashes: MrpackHashes { sha1: crate::http_utils::sha1_hex(b"the pack's alternate build") },
            env: None,
            downloads: unreachable,
            file_size: 0,
        });
        let claimed = super::claimed_paths(&index, &dir, &[]);

        let synced = sync(&index, &dir, &HashMap::new(), &ModStates::default(), &claimed)
            .await
            .expect("sync");

        assert!(twin.exists(), "the pack's own file is not a.jar's toggle to clear");
        let twin_state = synced
            .entries
            .iter()
            .find(|(_, entry)| entry.file_name == "a.jar.disabled")
            .map(|(_, entry)| entry.state);
        assert_eq!(twin_state, Some(ModState::Enabled));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A new version of a mod usually arrives under a new file name. The user's
    /// choice is about the mod, so it follows the project across the rename:
    /// read first, the old version deleted, then the new one turned off.
    #[test]
    fn a_mod_renamed_by_its_new_version_stays_off() {
        let dir = temp_dir("renamed");
        let old_twin = dir.join("mods").join("a-1.0.jar.disabled");
        let new = dir.join("mods").join("a-2.0.jar");
        std::fs::write(&old_twin, b"1.0").expect("write old");
        let previous = HashMap::from([(
            "a-1.0.jar".to_string(),
            of_project(entry("a-1.0.jar", "1010", ModState::Disabled), "P"),
        )]);
        let installed_before = vec!["mods/a-1.0.jar".to_string()];
        let states = ModStates::read(&dir, &previous, &installed_before);
        // The new version, fetched under its plain name.
        std::fs::write(&new, b"2.0").expect("write new");
        let installed_paths = vec!["mods/a-2.0.jar".to_string()];
        let claimed = HashSet::from([path_key("mods/a-2.0.jar")]);

        let record = super::remove_dropped(&dir, &installed_before, installed_paths.clone(), &claimed, &[]);
        let project = Some(ProjectId::Modrinth("P".to_string()));
        let off = align_states(&dir, [("mods/a-2.0.jar", project)], &states, &claimed);

        assert!(!old_twin.exists(), "the old version is gone");
        assert!(!new.exists() && disabled_path(&new).exists(), "and the new one is off");
        assert!(off.contains(&path_key("mods/a-2.0.jar")));
        assert_eq!(record, installed_paths);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Turning `a.jar` off renamed it over the alternate build the old version
    /// shipped as `a.jar.disabled`, and the new version drops that alternate.
    /// The bytes there are `a.jar`'s, so the file is the user's choice: it is
    /// kept rather than fetched again, survives the clean-up of the dropped
    /// path, and the mod is still off at the end.
    #[tokio::test]
    async fn a_mod_the_user_turned_off_over_an_old_twin_stays_off() {
        let dir = temp_dir("toggled-over-twin");
        let twin = dir.join("mods").join("a.jar.disabled");
        std::fs::write(&twin, b"the pack's mod").expect("write twin");
        let sha1 = crate::http_utils::sha1_hex(b"the pack's mod");
        let previous = HashMap::from([
            ("a.jar".to_string(), entry("a.jar", &sha1, ModState::Disabled)),
            ("a.jar.disabled".to_string(), entry("a.jar.disabled", "0ld0ld", ModState::Enabled)),
        ]);
        let installed_before = vec!["mods/a.jar".to_string(), "mods/a.jar.disabled".to_string()];
        // Unchanged, so the kept copy is all there is: a fetch here would fail.
        let index = index_with(MrpackFile {
            path: "mods/a.jar".to_string(),
            hashes: MrpackHashes { sha1 },
            env: None,
            downloads: vec!["http://127.0.0.1:1/nope.jar".to_string()],
            file_size: 0,
        });
        let states = ModStates::read(&dir, &previous, &installed_before);
        let claimed = super::claimed_paths(&index, &dir, &[]);

        let synced = sync(&index, &dir, &previous, &states, &claimed)
            .await
            .expect("sync");
        let record = super::remove_dropped(&dir, &installed_before, synced.paths.clone(), &claimed, &synced.kept);
        let off = align_states(&dir, [("mods/a.jar", None)], &states, &claimed);

        assert_eq!(synced.entries[0].1.state, ModState::Disabled);
        assert!(twin.exists(), "the user's disabled copy is kept");
        assert!(!dir.join("mods").join("a.jar").exists(), "and not switched back on");
        assert!(off.contains(&path_key("mods/a.jar")));
        assert_eq!(record, vec!["mods/a.jar".to_string()], "the mod's own path answers for it");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A failed upgrade may have turned a newer build off under the old name,
    /// while the mod list kept the old hash. A version that lists that hash
    /// again must not keep the newer build as if it were unchanged.
    #[tokio::test]
    async fn a_disabled_copy_of_another_build_is_not_kept_as_unchanged() {
        let dir = temp_dir("disabled-other-build");
        std::fs::write(dir.join("mods").join("a.jar.disabled"), b"the newer build").expect("write twin");
        let sha1 = crate::http_utils::sha1_hex(b"the pack's mod");
        let previous = HashMap::from([("a.jar".to_string(), entry("a.jar", &sha1, ModState::Disabled))]);
        let installed_before = vec!["mods/a.jar".to_string()];
        let index = index_with(MrpackFile {
            path: "mods/a.jar".to_string(),
            hashes: MrpackHashes { sha1 },
            env: None,
            downloads: vec!["http://127.0.0.1:1/nope.jar".to_string()],
            file_size: 0,
        });
        let states = ModStates::read(&dir, &previous, &installed_before);
        let claimed = super::claimed_paths(&index, &dir, &[]);

        let synced = sync(&index, &dir, &previous, &states, &claimed)
            .await
            .expect("sync");

        assert!(synced.kept.is_empty(), "the newer build is not kept");
        assert_eq!(synced.entries[0].1.state, ModState::DownloadFailed, "the listed build is fetched instead");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// An upgrade that failed after removing a renamed mod's old version is
    /// tried again. Both of the old files are gone, but the mod list, replaced
    /// only when an upgrade succeeds, still says the mod was off.
    #[test]
    fn a_renamed_mod_stays_off_when_a_failed_upgrade_is_tried_again() {
        let dir = temp_dir("renamed-retry");
        let new = dir.join("mods").join("a-2.0.jar");
        let previous = HashMap::from([(
            "a-1.0.jar".to_string(),
            of_project(entry("a-1.0.jar", "1010", ModState::Disabled), "P"),
        )]);
        let installed_before = vec!["mods/a-1.0.jar".to_string()];
        // What the failed try left: the new version on, the old one removed.
        std::fs::write(&new, b"2.0").expect("write new");
        let states = ModStates::read(&dir, &previous, &installed_before);
        let claimed = HashSet::from([path_key("mods/a-2.0.jar")]);

        let project = Some(ProjectId::Modrinth("P".to_string()));
        let off = align_states(&dir, [("mods/a-2.0.jar", project)], &states, &claimed);

        assert!(!new.exists() && disabled_path(&new).exists(), "the new version is off");
        assert!(off.contains(&path_key("mods/a-2.0.jar")));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// An instance from before the record exists still has a mod list, and
    /// dropping back to it beats never removing anything again — the list is
    /// overwritten moments later, so this is the last chance to read it.
    #[test]
    fn a_legacy_instance_falls_back_to_its_mod_list() {
        let previous = HashMap::from([
            ("a.jar".to_string(), entry("a.jar", "aaa", ModState::Enabled)),
        ]);
        assert_eq!(
            super::paths_from_modlist(&previous),
            vec!["mods/a.jar".to_string()]
        );
    }

    /// The record is ours, but it is a file on disk that could be edited. A path
    /// climbing out of the instance is refused rather than followed.
    #[test]
    fn removal_refuses_a_path_outside_the_instance() {
        let dir = temp_dir("escape");
        let outside = dir.parent().expect("temp parent").join("yaminabe-not-mine.jar");
        std::fs::write(&outside, b"someone else's file").expect("write outside file");

        assert!(!remove_pack_file(&dir, "../yaminabe-not-mine.jar", &HashSet::new()),
            "a path that is not the pack's is dropped, not retried forever");
        assert!(outside.exists(), "a path climbing out must not be followed");
        std::fs::remove_file(&outside).ok();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn dropping_an_enabled_mod_removes_its_jar() {
        let dir = temp_dir("enabled");
        let jar = dir.join("mods").join("old.jar");
        std::fs::write(&jar, b"jar").expect("write jar");

        assert!(!remove_pack_file(&dir, "mods/old.jar", &HashSet::new()));
        assert!(!jar.exists(), "the jar should be gone");
        std::fs::remove_dir_all(&dir).ok();
    }
}
