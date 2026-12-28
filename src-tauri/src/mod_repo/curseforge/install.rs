use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::super::download_project_files;
use super::super::backup::PackBackup;
use super::super::overrides::{open_zip, Overrides};
use super::super::pack_files::{
    align_states, disabled_path, failed_entries, installed_entries, pack_files_file, path_key, remove_dropped,
    safe_destination, settle_entry, settle_present, settle_retried, untracked_files, write_untracked_files, Keep,
    ModStates,
};
use super::super::site::{PackGame, PackSite, PackTask};
use super::api::{fetch_project_summaries, resolve_project_files, ProjectSummary};
use super::manifest::{
    manifest_file_ids, read_local_modpack, read_manifest, resolve_loader, ManifestFilesItem, ModpackManifest,
};
use crate::commands::instance::{
    instance_meta_file, is_bare_file_name, replace_modlist_entries_for_file_ids, upsert_modlist_entries,
};
use crate::http_utils::download_resource;
use crate::json::{read_json, read_json_or_default, write_json};
use log::{info, warn};
use yaminabe_launcher_shared::datamodels::{
    DownloadSource, InstanceMeta, LocalModpackInfo, ModListEntry, ModState, ProjectFileInfo,
    ProjectFileReleaseType, ProjectFileTarget, ProjectId,
};
use yaminabe_launcher_shared::error::Error;

/// CurseForge, whose packs are zips with a `manifest.json`. The manifest names the
/// mods only by their ids, so installing one needs the API key.
pub struct CurseForge;

impl PackSite for CurseForge {
    fn read_local(zip: &Path) -> Result<LocalModpackInfo, Error> {
        read_local_modpack(zip)
    }

    async fn download_zip(task: &PackTask<'_>, source: &DownloadSource) -> Result<PathBuf, Error> {
        let (_, file_id) = source
            .curseforge_ids()
            .ok_or_else(|| Error::Unsupported("not a CurseForge modpack source".to_string()))?;
        let client = &task.state.http_client;
        let file = resolve_project_files(&[file_id], &task.state.curseforge_api_key(), client)
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| Error::NotExists(format!("CurseForge file {file_id}")))?;
        let download_url = file.download_url.as_deref().ok_or_else(|| {
            Error::Invalid(format!("CurseForge modpack file {} has no download URL", file.file_name))
        })?;
        // The name comes from the API, not from us; refuse one that would stage the
        // zip outside the instance's cache directory.
        if !is_bare_file_name(&file.file_name) {
            return Err(Error::Invalid(format!("CurseForge file {file_id} names itself '{}'", file.file_name)));
        }
        let cache_path = task.dir.join(file.target.directory()).join(&file.file_name);
        download_resource(client, download_url, &file.sha1, cache_path.clone()).await?;
        Ok(cache_path)
    }

    async fn install_zip(
        task: &PackTask<'_>,
        zip: &Path,
        source: DownloadSource,
        category: String,
    ) -> Result<InstanceMeta, Error> {
        let PackTask { job, dir, state, .. } = *task;
        let api_key = state.curseforge_api_key();
        let client = &state.http_client;
        let pack = Pack::extract(task, zip, None).await?;
        // A manifest does not say which project the pack itself is, so for a zip
        // off disk the pack's own name is the best description there is.
        let description = match source.curseforge_ids() {
            Some((project_id, _)) => project_summary(project_id, &api_key, client).await,
            None => pack.manifest.name.clone(),
        };

        job.step("Downloading mods");
        let mut files = resolve_project_files(&manifest_file_ids(&pack.manifest), &api_key, client).await?;
        let unserved = unserved_files(&pack.manifest, &files, &api_key, client).await;
        files.extend(unserved);
        files.retain(|file| !task.keeps(&relative_of(file)));
        let entries = download_project_files(files.clone(), dir, client).await?;

        job.step("Finalizing");
        write_untracked_files(dir, &untracked_arrivals(&files, &entries))?;
        upsert_modlist_entries(dir, entries)?;
        // Also the kept ones, for an upgrade after they are no longer synced.
        write_json(pack_files_file(dir), &[pack.shipped_overrides, pack.kept_overrides].concat())?;

        let mut meta = InstanceMeta {
            id: job.id.to_string(),
            name: job.name.to_string(),
            description,
            category,
            origin: source,
            ..InstanceMeta::default()
        };
        pack.game.record_in(&mut meta);

        info!(
            "Installed '{}' (MC {}, {}) → {}",
            job.name,
            pack.game.mc_version,
            pack.game.mod_loader,
            dir.display()
        );
        Ok(meta)
    }

    /// Lay the new overrides over the instance and compare its mod list with the
    /// new manifest, to download only new mods and remove only mods the pack
    /// dropped. What the user added (saves, screenshots, own mods) stays.
    async fn upgrade_zip(task: &PackTask<'_>, zip: &Path, source: DownloadSource) -> Result<(), Error> {
        let PackTask { job, dir, state, .. } = *task;
        let api_key = state.curseforge_api_key();
        let client = &state.http_client;

        // Read before the overrides are extracted over the instance: they and the
        // downloads both rewrite the files that say which mods are off.
        let before = Installed::read(dir, task.keep)?;
        let pack = Pack::extract(task, zip, Some(&PackBackup::of(dir))).await;
        // Also where that failed, which may have been halfway through extracting.
        if !task.keeps_mods() {
            keep_overrides_off(dir, &before.states)?;
        }
        let pack = pack?;

        job.step("Updating mods");
        let new_ids = manifest_file_ids(&pack.manifest);
        let new_set: HashSet<u32> = new_ids.iter().copied().collect();
        // One resolve for the whole new file set, of which the files to download are
        // a part: asking for those again would count against the API's rate limit.
        let mut new_files = resolve_project_files(&new_ids, &api_key, client).await?;
        new_files.extend(installed_unserved(&before.modlist, &new_set, &new_files));
        let mut unserved = unserved_files(&pack.manifest, &new_files, &api_key, client).await;
        unserved.retain(|file| !before.holds(file) && !already_linked(dir, file));
        new_files.extend(unserved);
        new_files.retain(|file| !task.keeps(&relative_of(file)));
        let added = new_files.iter().filter(|file| before.lacks(file)).cloned().collect();
        let downloaded = download_project_files(added, dir, client).await?;

        // Everything the new pack ships is now on disk, so the old versions can go,
        // and only then does each new one take the state its old one was left in.
        // A mod that moved into the overrides was just extracted, not dropped.
        let dropped = before.dropped(&new_set);
        let arrived = arrived_paths(&new_files, &downloaded);
        remove_dropped_mods(dir, &dropped, &[arrived.as_slice(), &pack.shipped_overrides].concat());
        let claimed: HashSet<String> = new_files
            .iter()
            .map(relative_of)
            .chain(pack.shipped_overrides.iter().cloned())
            .map(|path| path_key(&path))
            .collect();
        let mut overrides_after =
            remove_dropped(dir, &before.overrides, pack.shipped_overrides, &claimed, &arrived);
        let mut untracked = untracked_arrivals(&new_files, &downloaded);
        let still_held = before.untracked.into_iter().filter(|(file_id, _)| new_set.contains(file_id));
        untracked.extend(still_held);
        let entries = settle_states(dir, &new_files, downloaded, &before.states, &overrides_after);

        job.step("Finalizing");
        if !task.keeps_mods() {
            write_untracked_files(dir, &untracked)?;
            let old_ids: Vec<u32> = before.files.keys().copied().collect();
            replace_modlist_entries_for_file_ids(dir, &old_ids, &dropped, entries)?;
            // They are the pack's too, for an upgrade after they are no longer synced.
            overrides_after.extend(pack.kept_overrides);
            write_json(pack_files_file(dir), &overrides_after)?;
        }

        let mut meta: InstanceMeta = read_json(instance_meta_file(dir))?;
        pack.game.record_in(&mut meta);
        meta.origin = source;
        write_json(instance_meta_file(dir), &meta)?;

        info!("Upgraded '{}' (MC {}, {})", job.name, pack.game.mc_version, pack.game.mod_loader);
        Ok(())
    }

    async fn retry(task: &PackTask<'_>, _source: DownloadSource) -> Result<(), Error> {
        let PackTask { dir, state, .. } = *task;
        let mut failed: HashMap<u32, ModListEntry> = failed_entries(dir)
            .into_values()
            .filter_map(|entry| Some((entry.source.curseforge_ids()?.1, entry)))
            .collect();
        let Settled { entries: settled, untracked: present, ids: mut done } = settle_failed(task, &mut failed)?;
        let ids: Vec<u32> = failed.keys().copied().collect();
        // One that CurseForge no longer serves is not among them, and keeps its row.
        let mut files = resolve_project_files(&ids, &state.curseforge_api_key(), &state.http_client).await?;
        files.retain(|file| !task.keeps(&relative_of(file)));
        let mut entries = download_project_files(files.clone(), dir, &state.http_client).await?;

        let mut untracked = untracked_files(dir);
        untracked.extend(present);
        untracked.extend(untracked_arrivals(&files, &entries));
        write_untracked_files(dir, &untracked)?;
        for entry in &mut entries {
            if let Some(before) = entry.source.curseforge_ids().and_then(|(_, id)| failed.get(&id)) {
                let relative = format!("{}/{}", entry.target.directory(), entry.file_name);
                settle_retried(dir, &relative, before, entry);
            }
        }
        entries.extend(settled);
        done.extend(files.iter().filter_map(|file| Some(file.source.curseforge_ids()?.1)));
        replace_modlist_entries_for_file_ids(dir, &done, &[], entries)
    }
}

/// The failed files that are there by now, by their CurseForge file ids.
#[derive(Default)]
struct Settled {
    entries: Vec<ModListEntry>,
    /// Those that get no row, as file id → path.
    untracked: HashMap<u32, String>,
    ids: Vec<u32>,
}

/// Take the files out of `failed` that the user has put into the instance since.
fn settle_failed(task: &PackTask<'_>, failed: &mut HashMap<u32, ModListEntry>) -> Result<Settled, Error> {
    let recorded: Vec<String> = read_json_or_default(pack_files_file(task.dir))?;
    let claimed: HashSet<String> = recorded.iter().map(|path| path_key(path)).collect();
    let mut settled = Settled::default();
    failed.retain(|id, row| {
        let relative = format!("{}/{}", row.target.directory(), row.file_name);
        if task.keeps(&relative) {
            return true;
        }
        let present = settle_present(task.dir, &relative, row, &claimed);
        let is_overridden = claimed.contains(&path_key(&relative));
        let Some(entry) = present.filter(|entry| is_overridden || !is_old_version(row, entry)) else { return true };
        settled.ids.push(*id);
        if entry.target.tracks_modlist() {
            settled.entries.push(entry);
        } else {
            settled.untracked.insert(*id, relative);
        }
        false
    });
    Ok(settled)
}

/// Whether `present`, at the path of the `failed` file, can be its old version. An
/// upgrade removes that of a mod, but not of a resource pack.
fn is_old_version(failed: &ModListEntry, present: &ModListEntry) -> bool {
    !failed.target.tracks_modlist() && !failed.sha1.is_empty() && !failed.sha1.eq_ignore_ascii_case(&present.sha1)
}

/// The pack's own blurb. It is cosmetic, so a failed lookup leaves it empty
/// instead of failing the install.
async fn project_summary(project_id: u32, api_key: &str, client: &reqwest::Client) -> String {
    match fetch_project_summaries(&[project_id], api_key, client).await {
        Ok(mut projects) => projects.remove(&project_id).map(|project| project.summary).unwrap_or_default(),
        Err(e) => {
            warn!("no description for CurseForge project {project_id}: {e}");
            String::new()
        }
    }
}

/// A pack whose game is installed and whose overrides are in the instance.
struct Pack {
    manifest: ModpackManifest,
    /// What the overrides wrote into the directories a pack owns.
    shipped_overrides: Vec<String>,
    /// What they hold there but the instance keeps its own of.
    kept_overrides: Vec<String>,
    game: PackGame,
}

impl Pack {
    async fn extract(task: &PackTask<'_>, zip: &Path, backup: Option<&PackBackup<'_>>) -> Result<Self, Error> {
        let mut archive = open_zip(zip)?;
        let manifest = read_manifest(&mut archive)?;
        let (mod_loader, loader_version) = resolve_loader(&manifest)?;
        let kept = task.keep.all_and_worlds(task.dir);
        let keep = Keep { all: &kept, ..task.keep };
        let game = task.ensure_game(manifest.minecraft.version.clone(), mod_loader, loader_version).await?;

        task.job.step("Extracting files");
        let tree = format!("{}/", manifest.overrides.trim_end_matches('/'));
        let trees = [tree.as_str()];
        let mut overrides = Overrides::new(&mut archive, &trees);
        let (kept_overrides, shipped_overrides): (Vec<String>, Vec<String>) =
            overrides.paths(task.dir)?.into_iter().partition(|path| keep.holds(task.dir, path));
        if !task.keeps_mods() {
            record_overrides(task.dir, &shipped_overrides)?;
        }
        overrides.extract(task.dir, keep, backup, &[])?;
        Ok(Self { manifest, shipped_overrides, kept_overrides, game })
    }
}

/// What the instance held before an upgrade.
struct Installed {
    /// The mod list, by file name. It is the source of truth for what is installed,
    /// and only rewritten when an upgrade finalizes, so one that failed and is
    /// tried again still compares with the previous set.
    modlist: HashMap<String, ModListEntry>,
    /// The mod list's CurseForge files, by file id. Empty without a mod list,
    /// which means "download everything, remove nothing".
    files: HashMap<u32, InstalledFile>,
    /// What the overrides installed. An instance from before that record has none,
    /// and keeps the override files a new version drops.
    overrides: Vec<String>,
    /// The files that get no mod-list row, as file id → path.
    untracked: HashMap<u32, String>,
    states: ModStates,
}

/// What the modlist records for one CurseForge file the instance holds.
struct InstalledFile {
    state: ModState,
    file_name: String,
}

impl Installed {
    /// Without what the pack is to `keep`.
    fn read(instance_path: &Path, keep: Keep<'_>) -> Result<Self, Error> {
        let modlist = installed_entries(instance_path);
        let files = modlist
            .values()
            .filter(|entry| !keep.holds(instance_path, &format!("{}/{}", entry.target.directory(), entry.file_name)))
            .filter_map(|entry| {
                let (_, file_id) = entry.source.curseforge_ids()?;
                Some((file_id, InstalledFile { state: entry.state, file_name: entry.file_name.clone() }))
            })
            .collect();
        let mut overrides: Vec<String> = read_json_or_default(pack_files_file(instance_path))?;
        overrides.retain(|path| !keep.holds(instance_path, path));
        let states = ModStates::read(instance_path, &modlist, &overrides);
        Ok(Self { files, untracked: untracked_files(instance_path), states, overrides, modlist })
    }

    /// Whether `file` is here without a mod-list row.
    fn holds(&self, file: &ProjectFileInfo) -> bool {
        file.source.curseforge_ids().is_some_and(|(_, file_id)| self.untracked.contains_key(&file_id))
    }

    /// Whether `file` of the new version is to be downloaded: one that is new, or
    /// whose download failed before, or a resource pack, as the mod list does not
    /// say whether those are here. One held without a hash cannot be downloaded,
    /// only supplied by the user once.
    fn lacks(&self, file: &ProjectFileInfo) -> bool {
        let Some((_, file_id)) = file.source.curseforge_ids() else { return false };
        let state = self.files.get(&file_id).map(|installed| installed.state);
        matches!(state, None | Some(ModState::DownloadFailed)) && !(file.sha1.is_empty() && self.holds(file))
    }

    /// The names of the mods that a version with the files `new` drops. Taken from
    /// the modlist, as an id that CurseForge no longer serves would otherwise be
    /// skipped, leaving its jar loading against the upgraded pack.
    // TODO: a resource pack that the new version drops is not found this way, as
    // the modlist tracks mods. The Modrinth path records what a pack installed.
    fn dropped(&self, new: &HashSet<u32>) -> Vec<String> {
        let dropped = self.files.iter().filter(|(file_id, _)| !new.contains(*file_id));
        dropped.map(|(_, file)| file.file_name.clone()).collect()
    }
}

/// Where a mod the manifest lists sits in the instance.
fn relative_of(file: &ProjectFileInfo) -> String {
    format!("{}/{}", file.target.directory(), file.file_name)
}

/// The mods already installed whose file the API no longer returns. Their jars
/// are still on disk and still wanted, so each keeps what the mod list says.
fn installed_unserved(
    previous: &HashMap<String, ModListEntry>,
    wanted: &HashSet<u32>,
    served: &[ProjectFileInfo],
) -> Vec<ProjectFileInfo> {
    let file_id = |source: &DownloadSource| source.curseforge_ids().map(|(_, file_id)| file_id);
    let served: HashSet<u32> = served.iter().filter_map(|file| file_id(&file.source)).collect();
    previous
        .values()
        .filter(|entry| entry.state != ModState::DownloadFailed)
        .filter(|entry| file_id(&entry.source).is_some_and(|id| wanted.contains(&id) && !served.contains(&id)))
        .map(|entry| ProjectFileInfo {
            source: entry.source.clone(),
            target: entry.target,
            release_type: ProjectFileReleaseType::Unknown,
            file_name: entry.file_name.clone(),
            download_url: None,
            display_name: String::new(),
            project_name: entry.project_name.clone(),
            icon_url: entry.icon_url.clone(),
            sha1: entry.sha1.clone(),
            size: entry.size,
        })
        .collect()
}

/// The files the manifest wants that the API did not return: CurseForge drops
/// a file its author deleted from the answer without saying so.
fn unserved<'a>(manifest: &'a ModpackManifest, served: &[ProjectFileInfo]) -> Vec<&'a ManifestFilesItem> {
    let served: HashSet<u32> = served
        .iter()
        .filter_map(|file| file.source.curseforge_ids())
        .map(|(_, file_id)| file_id)
        .collect();
    manifest
        .files
        .iter()
        .filter(|file| file.required && !served.contains(&file.file_id))
        .collect()
}

/// Stand-ins for the [`unserved`] files. Each has no hash, so it downloads as
/// failed, and the mod list shows the mod missing instead of the install
/// finishing without it.
async fn unserved_files(
    manifest: &ModpackManifest,
    served: &[ProjectFileInfo],
    api_key: &str,
    client: &reqwest::Client,
) -> Vec<ProjectFileInfo> {
    let missing = unserved(manifest, served);
    if missing.is_empty() {
        return Vec::new();
    }
    // The project usually outlives its deleted file, and its name is what the
    // user needs to find a replacement; without it the row shows only ids.
    let project_ids: Vec<u32> = missing.iter().map(|file| file.project_id).collect();
    let projects = fetch_project_summaries(&project_ids, api_key, client)
        .await
        .unwrap_or_else(|e| {
            warn!("no names for the files CurseForge no longer serves: {e}");
            HashMap::new()
        });
    missing
        .into_iter()
        .map(|file| {
            warn!("CurseForge no longer serves file {} of project {}", file.file_id, file.project_id);
            stand_in(file, projects.get(&file.project_id))
        })
        .collect()
}

/// Whether the user already supplied the file `stand_in` is for. Only a mod keeps
/// a mod-list row that says so. For anything else the file itself does, since
/// the name of a stand-in holds its file id.
fn already_linked(instance_path: &Path, stand_in: &ProjectFileInfo) -> bool {
    !stand_in.target.tracks_modlist() && instance_path.join(relative_of(stand_in)).exists()
}

/// The stand-in for one unserved file, of the kind its project is. A project
/// that could not be looked up counts as a mod, like most files a pack lists.
fn stand_in(file: &ManifestFilesItem, project: Option<&ProjectSummary>) -> ProjectFileInfo {
    let target = project.map_or(ProjectFileTarget::Mod, |p| p.target);
    let extension = if target == ProjectFileTarget::Mod { "jar" } else { "zip" };
    ProjectFileInfo {
        source: DownloadSource::CurseForge { project_id: file.project_id, file_id: file.file_id },
        target,
        release_type: ProjectFileReleaseType::Unknown,
        file_name: format!("curseforge-{}-{}.{extension}", file.project_id, file.file_id),
        download_url: None,
        display_name: String::new(),
        project_name: project.map(|p| p.name.clone()).unwrap_or_default(),
        icon_url: project.and_then(|p| p.icon_url.clone()),
        sha1: String::new(),
        size: 0,
    }
}

/// Delete the jars the new version dropped, under either name: a mod the user
/// turned off sits under `<name>.disabled`.
///
/// A path in `kept` belongs to the file the new version just wrote there, so it
/// is left alone and its old disabled copy is [`settle_states`]'s to replace.
/// `kept` is the overrides and the [`arrived_paths`]: under the name of a failed
/// download sits the old build, which would load while the mod list calls the
/// new version missing.
fn remove_dropped_mods(instance_path: &Path, old_file_names: &[String], kept: &[String]) {
    let kept: HashSet<String> = kept.iter().map(|path| path_key(path)).collect();
    for file_name in old_file_names {
        let relative = format!("mods/{file_name}");
        if kept.contains(&path_key(&relative)) {
            continue;
        }
        // The name is the modlist's, which is a file on disk that could have been
        // edited; one that climbs out of the instance is not the pack's to delete.
        let Some(dest) = safe_destination(instance_path, &relative) else {
            warn!("refusing to remove '{file_name}': not inside the instance");
            continue;
        };
        // The new version may ship `<name>.disabled` itself, as an optional mod.
        let twin_shipped = kept.contains(&path_key(&format!("{relative}.disabled")));
        let twin = (!twin_shipped).then(|| disabled_path(&dest));
        for path in twin.into_iter().chain([dest]) {
            if path.exists() {
                if let Err(e) = std::fs::remove_file(&path) {
                    warn!("failed to remove old mod {}: {e}", path.display());
                }
            }
        }
    }
}

/// Where the new version's files sit, without the ones that failed to download:
/// what is under such a name is still the old version's, and must not stay.
fn arrived_paths(new_files: &[ProjectFileInfo], downloaded: &[ModListEntry]) -> Vec<String> {
    let failed: HashSet<String> = downloaded
        .iter()
        .filter(|entry| entry.state == ModState::DownloadFailed)
        .map(|entry| format!("{}/{}", entry.target.directory(), entry.file_name))
        .collect();
    new_files.iter().map(relative_of).filter(|path| !failed.contains(path)).collect()
}

/// The files that arrived and get no mod-list row, as CurseForge file id → path.
fn untracked_arrivals(files: &[ProjectFileInfo], downloaded: &[ModListEntry]) -> HashMap<u32, String> {
    let arrived: HashSet<String> = arrived_paths(files, downloaded).into_iter().collect();
    files
        .iter()
        .filter(|file| !file.target.tracks_modlist())
        .filter_map(|file| Some((file.source.curseforge_ids()?.1, relative_of(file))))
        .filter(|(_, path)| arrived.contains(path))
        .collect()
}

/// The new version's mod-list rows, each in the state the user left its old
/// version in. Run last, once the old versions are gone, so nothing after it
/// removes what it renames.
///
/// A row comes from the download where one ran, and is built from the file
/// otherwise, since an unchanged mod is not fetched again. Its state is what
/// disk says once [`align_states`] has run, which matches each mod to its old
/// version by path, or failing that by its CurseForge project. A mod from
/// `overrides` gets no row, but is turned off again all the same.
fn settle_states(
    instance_path: &Path,
    new_files: &[ProjectFileInfo],
    downloaded: Vec<ModListEntry>,
    states: &ModStates,
    overrides: &[String],
) -> Vec<ModListEntry> {
    let mods: Vec<&ProjectFileInfo> = new_files
        .iter()
        .filter(|file| file.target.tracks_modlist())
        .collect();
    let claimed: HashSet<String> = new_files
        .iter()
        .map(relative_of)
        .chain(overrides.iter().cloned())
        .map(|path| path_key(&path))
        .collect();
    let placed: Vec<(String, Option<ProjectId>)> = mods
        .iter()
        .map(|file| (relative_of(file), file.source.project_id()))
        .chain(overrides.iter().map(|path| (path.clone(), None)))
        .collect();
    let turned_off = align_states(
        instance_path,
        placed.iter().map(|(relative, project)| (relative.as_str(), project.clone())),
        states,
        &claimed,
    );

    let mut entries: Vec<ModListEntry> = mods
        .iter()
        .map(|file| file.to_modlist_entry(ModState::Enabled))
        .collect();
    for entry in downloaded {
        entries.retain(|existing| existing.file_name != entry.file_name);
        entries.push(entry);
    }
    for entry in &mut entries {
        let relative = format!("{}/{}", entry.target.directory(), entry.file_name);
        let project = entry.source.project_id();
        settle_entry(entry, Some(&relative), project.as_ref(), &turned_off, states);
    }
    entries
}

/// Add `paths` to the record of what the pack's overrides installed. Done before
/// they are written, so that after an upgrade that fails partway the next one
/// still knows these files are the pack's.
fn record_overrides(instance_path: &Path, paths: &[String]) -> Result<(), Error> {
    let record = pack_files_file(instance_path);
    let mut recorded: Vec<String> = read_json_or_default(&record)?;
    for path in paths {
        if !recorded.contains(path) {
            recorded.push(path.clone());
        }
    }
    write_json(&record, &recorded)
}

/// Turn off again the override mods `states` says the user had off. Done right
/// after they are extracted: an upgrade that fails later is tried again, and
/// that try reads off disk which mods are off.
fn keep_overrides_off(instance_path: &Path, states: &ModStates) -> Result<(), Error> {
    let recorded: Vec<String> = read_json_or_default(pack_files_file(instance_path))?;
    let claimed: HashSet<String> = recorded.iter().map(|path| path_key(path)).collect();
    align_states(instance_path, recorded.iter().map(|path| (path.as_str(), None)), states, &claimed);
    Ok(())
}

#[cfg(test)]
mod shipped_twin_tests {
    use super::remove_dropped_mods;

    /// A pack can stop listing `Core.jar` and ship `Core.jar.disabled` instead, as a
    /// mod to turn on by choice. That file is the new version's, not a leftover.
    #[test]
    fn a_disabled_copy_the_new_version_ships_is_kept() {
        let dir = std::env::temp_dir().join("yaminabe-cf-shipped-twin");
        let mods = dir.join("mods");
        std::fs::create_dir_all(&mods).expect("create mods dir");
        for name in ["Core.jar", "Core.jar.disabled", "b.jar.disabled"] {
            std::fs::write(mods.join(name), b"jar").expect("write jar");
        }
        let dropped = ["Core.jar".to_string(), "b.jar".to_string()];

        remove_dropped_mods(&dir, &dropped, &["mods/Core.jar.disabled".to_string()]);

        assert!(!mods.join("Core.jar").exists());
        assert!(mods.join("Core.jar.disabled").exists(), "the new version ships this one");
        assert!(!mods.join("b.jar.disabled").exists(), "a dropped mod's own twin still goes");
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod upgrade_tests {
    use super::super::super::pack_files::{disabled_path, path_key, remove_dropped, ModStates};
    use super::super::manifest::ModpackManifest;
    use super::{arrived_paths, remove_dropped_mods, settle_states, unserved};
    use std::collections::{HashMap, HashSet};
    use std::path::PathBuf;
    use yaminabe_launcher_shared::datamodels::{
        DownloadSource, ModListEntry, ModState, ProjectFileInfo, ProjectFileReleaseType,
        ProjectFileTarget,
    };

    #[test]
    fn overrides_are_added_to_the_record_of_earlier_ones() {
        let dir = temp_dir("record");
        let paths = |names: &[&str]| names.iter().map(|name| format!("mods/{name}")).collect::<Vec<_>>();
        super::record_overrides(&dir, &paths(&["core-1.0.jar", "lib.jar"])).expect("first record");
        super::record_overrides(&dir, &paths(&["core-1.1.jar", "lib.jar"])).expect("second record");
        let recorded: Vec<String> = super::read_json(super::pack_files_file(&dir)).expect("read record");
        assert_eq!(recorded, paths(&["core-1.0.jar", "lib.jar", "core-1.1.jar"]));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Mods that the sync brings are not the pack's to delete, whatever its new
    /// version ships, nor are overrides in a synced folder.
    #[test]
    fn synced_mods_are_not_taken_for_dropped() {
        let dir = temp_dir("synced");
        let (own, pack) = (mod_file("a.jar", 10, 100), "resourcepacks/a.zip".to_string());
        super::write_json(crate::commands::instance::modlist_file(&dir), &[own.to_modlist_entry(ModState::Enabled)]).unwrap();
        super::write_json(super::pack_files_file(&dir), &["mods/core.jar".to_string(), pack.clone()]).unwrap();
        let read = |keep: &[&str]| {
            let all: Vec<String> = keep.iter().map(|k| k.to_string()).collect();
            super::Installed::read(&dir, super::Keep { all: &all, present: &[] }).unwrap()
        };
        let synced = read(&["mods", "saves"]);
        assert!(synced.dropped(&HashSet::new()).is_empty());
        assert_eq!(synced.overrides, [pack]);
        for keep in [&["resourcepacks"][..], &["*"]] {
            assert_eq!(read(keep).dropped(&HashSet::new()), ["a.jar"], "{keep:?}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("yaminabe-cf-upgrade-{name}"));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(dir.join("mods")).expect("create mods dir");
        dir
    }

    /// A mod file of CurseForge project `project_id`, as the API resolves it.
    fn mod_file(file_name: &str, project_id: u32, file_id: u32) -> ProjectFileInfo {
        ProjectFileInfo {
            source: DownloadSource::CurseForge { project_id, file_id },
            target: ProjectFileTarget::Mod,
            release_type: ProjectFileReleaseType::Release,
            file_name: file_name.to_string(),
            download_url: None,
            display_name: file_name.to_string(),
            project_name: String::new(),
            icon_url: None,
            sha1: String::new(),
            size: 0,
        }
    }

    /// The mod list as it stood before the upgrade.
    fn listed(rows: &[(&ProjectFileInfo, ModState)]) -> HashMap<String, ModListEntry> {
        rows.iter()
            .map(|(file, state)| (file.file_name.clone(), file.to_modlist_entry(*state)))
            .collect()
    }

    /// A file whose author deleted it is missing from the API's answer. It is
    /// still owed to the instance, unlike an optional file the pack skips.
    #[test]
    fn a_file_curseforge_no_longer_serves_is_reported() {
        let manifest: ModpackManifest = serde_json::from_str(
            r#"{"minecraft": {"version": "1.20.1"}, "files": [
                {"projectID": 10, "fileID": 100, "required": true},
                {"projectID": 20, "fileID": 200, "required": true},
                {"projectID": 30, "fileID": 300, "required": false}
            ]}"#,
        )
        .expect("manifest");
        let missing = unserved(&manifest, &[mod_file("a.jar", 10, 100)]);
        let ids: Vec<(u32, u32)> = missing.iter().map(|file| (file.project_id, file.file_id)).collect();
        assert_eq!(ids, [(20, 200)]);

        let pack = super::ProjectSummary {
            target: ProjectFileTarget::ResourcePack,
            name: "Faithful".to_string(),
            summary: String::new(),
            icon_url: None,
            website_url: String::new(),
        };
        let file = super::stand_in(missing[0], Some(&pack));
        assert_eq!((file.target, file.file_name.as_str()), (ProjectFileTarget::ResourcePack, "curseforge-20-200.zip"));
        let file = super::stand_in(missing[0], None);
        assert_eq!((file.target, file.file_name.as_str()), (ProjectFileTarget::Mod, "curseforge-20-200.jar"));
    }

    /// A linked resource pack leaves the mod list, so only its file says it is
    /// there. A mod under a stand-in's name is the mod list's to answer for.
    #[test]
    fn a_resource_pack_the_user_supplied_is_not_asked_for_again() {
        let dir = temp_dir("linked-pack");
        let mut pack = mod_file("curseforge-20-200.zip", 20, 200);
        pack.target = ProjectFileTarget::ResourcePack;
        assert!(!super::already_linked(&dir, &pack));

        std::fs::create_dir_all(dir.join("resourcepacks")).expect("create dir");
        std::fs::write(dir.join("resourcepacks").join("curseforge-20-200.zip"), b"zip").expect("write pack");
        std::fs::write(dir.join("mods").join("curseforge-30-300.jar"), b"jar").expect("write jar");
        assert!(super::already_linked(&dir, &pack));
        assert!(!super::already_linked(&dir, &mod_file("curseforge-30-300.jar", 30, 300)));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The mod list does not track a resource pack, so the record answers whether
    /// the instance holds it. One that failed, or was deleted since, is not held.
    #[test]
    fn a_resource_pack_that_arrived_is_remembered() {
        let dir = temp_dir("untracked");
        std::fs::create_dir_all(dir.join("resourcepacks")).expect("create dir");
        let pack = |name: &str, file_id| ProjectFileInfo {
            target: ProjectFileTarget::ResourcePack,
            ..mod_file(name, 20, file_id)
        };
        let files = [pack("kept.zip", 200), pack("failed.zip", 201), pack("deleted.zip", 202), mod_file("a.jar", 10, 100)];
        for name in ["kept.zip", "failed.zip"] {
            std::fs::write(dir.join("resourcepacks").join(name), b"zip").expect("write pack");
        }
        let downloaded = [files[1].to_modlist_entry(ModState::DownloadFailed)];

        super::write_untracked_files(&dir, &super::untracked_arrivals(&files, &downloaded)).expect("record");

        let held = super::untracked_files(&dir);
        assert_eq!(held, HashMap::from([(200, "resourcepacks/kept.zip".to_string())]));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// What is there counts as arrived when missing files are retried, unless it can
    /// be the old version. A file without a hash is always the user's own.
    #[test]
    fn an_old_resource_pack_does_not_count_as_the_new_one() {
        let row = |target, sha1: &str| ModListEntry {
            target,
            sha1: sha1.into(),
            ..mod_file("a.zip", 20, 200).to_modlist_entry(ModState::DownloadFailed)
        };
        let (pack, present) = (ProjectFileTarget::ResourcePack, row(ProjectFileTarget::ResourcePack, "aa"));
        assert!(super::is_old_version(&row(pack, "bb"), &present));
        assert!(!super::is_old_version(&row(pack, "AA"), &present));
        assert!(!super::is_old_version(&row(pack, ""), &present));
        assert!(!super::is_old_version(&row(ProjectFileTarget::Mod, "bb"), &present), "one put there by hand");
    }

    /// A pack can move a mod between its manifest and its overrides, or ship a
    /// new build of an override jar under a new name. Neither leaves two copies
    /// of one mod, and neither deletes the copy the new version ships.
    #[test]
    fn overrides_replace_what_the_previous_version_shipped() {
        let dir = temp_dir("overrides");
        for name in ["moved.jar", "core-1.0.jar", "core-1.1.jar"] {
            std::fs::write(dir.join("mods").join(name), b"jar").expect("write jar");
        }
        let shipped = vec!["mods/moved.jar".to_string(), "mods/core-1.1.jar".to_string(), "mods/sub/x.jar".to_string()];

        remove_dropped_mods(&dir, &["moved.jar".to_string()], &shipped);
        let claimed: HashSet<String> = shipped.iter().map(|path| path_key(path)).collect();
        let record = remove_dropped(&dir, &["mods/core-1.0.jar".to_string()], shipped.clone(), &claimed, &[]);

        assert!(dir.join("mods").join("moved.jar").exists(), "the mod moved into the overrides stays");
        assert!(!dir.join("mods").join("core-1.0.jar").exists(), "the replaced override build is gone");
        assert!(dir.join("mods").join("core-1.1.jar").exists());
        assert_eq!(record, shipped);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A mod the pack ships in its overrides has no mod-list row. Turned off by
    /// the user, its new build is turned off too instead of loading beside it.
    #[test]
    fn an_override_mod_the_user_turned_off_stays_off() {
        let dir = temp_dir("override-off");
        let jar = dir.join("mods").join("core.jar");
        std::fs::write(disabled_path(&jar), b"1.0").expect("write old");
        let overrides = vec!["mods/core.jar".to_string()];
        let states = ModStates::read(&dir, &HashMap::new(), &overrides);
        // The new version's overrides, extracted under the plain name.
        std::fs::write(&jar, b"1.1").expect("write new");

        let entries = settle_states(&dir, &[], Vec::new(), &states, &overrides);

        assert!(entries.is_empty());
        assert!(!jar.exists(), "the mod must not come back on");
        assert_eq!(std::fs::read(disabled_path(&jar)).expect("read twin"), b"1.1");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// An upgrade that fails after extracting the overrides is tried again. The
    /// second try must still find the mod off, though its new build was written.
    #[test]
    fn an_override_mod_stays_off_when_the_upgrade_is_tried_again() {
        let dir = temp_dir("override-retry");
        let jar = dir.join("mods").join("core.jar");
        std::fs::write(disabled_path(&jar), b"1.0").expect("write old");
        let overrides = vec!["mods/core.jar".to_string()];
        super::record_overrides(&dir, &overrides).expect("record");
        let states = ModStates::read(&dir, &HashMap::new(), &overrides);
        std::fs::write(&jar, b"1.1").expect("extract new");

        super::keep_overrides_off(&dir, &states).expect("first try");

        let states = ModStates::read(&dir, &HashMap::new(), &overrides);
        assert!(states.was_disabled("mods/core.jar", None), "the second try must see it off");
        assert_eq!(std::fs::read(disabled_path(&jar)).expect("read twin"), b"1.1");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A mod update arrives as a new file under a new name. The user's choice
    /// follows the project: the old version is deleted, and the new one is off.
    #[test]
    fn a_mod_updated_to_a_new_file_stays_off() {
        let dir = temp_dir("updated");
        let old = mod_file("a-1.0.jar", 10, 100);
        let new = mod_file("a-2.0.jar", 10, 200);
        let old_twin = dir.join("mods").join("a-1.0.jar.disabled");
        std::fs::write(&old_twin, b"1.0").expect("write old");
        let states = ModStates::read(&dir, &listed(&[(&old, ModState::Disabled)]), &[]);
        // The new version, downloaded under its plain name.
        let jar = dir.join("mods").join("a-2.0.jar");
        std::fs::write(&jar, b"2.0").expect("write new");

        let downloaded = vec![new.to_modlist_entry(ModState::Enabled)];
        remove_dropped_mods(&dir, &["a-1.0.jar".to_string()], &arrived_paths(std::slice::from_ref(&new), &downloaded));
        let entries = settle_states(&dir, std::slice::from_ref(&new), downloaded, &states, &[]);

        assert!(!old_twin.exists(), "the old version is gone");
        assert!(!jar.exists() && disabled_path(&jar).exists(), "and the new one is off");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].state, ModState::Disabled);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// v1 shipped `core.jar` as an override and v2 lists another build under the
    /// same name. Where that build fails to download, the old one goes as well.
    #[test]
    fn an_override_whose_replacement_failed_is_removed() {
        let dir = temp_dir("override-failed");
        let (core, other) = (mod_file("core.jar", 10, 100), mod_file("other.jar", 20, 200));
        for name in ["core.jar", "other.jar"] {
            std::fs::write(dir.join("mods").join(name), b"jar").expect("write jar");
        }
        let downloaded = [core.to_modlist_entry(ModState::DownloadFailed), other.to_modlist_entry(ModState::Enabled)];
        let before = ["mods/core.jar".to_string(), "mods/other.jar".to_string()];
        let claimed: HashSet<String> = before.iter().map(|path| path_key(path)).collect();

        let arrived = arrived_paths(&[core, other], &downloaded);
        remove_dropped(&dir, &before, Vec::new(), &claimed, &arrived);

        assert!(!dir.join("mods").join("core.jar").exists(), "the old build must not load");
        assert!(dir.join("mods").join("other.jar").exists(), "the file that arrived stays");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A new file may reuse its old name. The clean-up leaves that name to the
    /// file just written, so the old disabled copy beside it is replaced by the
    /// new version, turned off, rather than left behind with the new one on.
    #[test]
    fn a_new_file_under_the_old_name_replaces_the_disabled_copy() {
        let dir = temp_dir("same-name");
        let old = mod_file("a.jar", 10, 100);
        let new = mod_file("a.jar", 10, 200);
        let jar = dir.join("mods").join("a.jar");
        std::fs::write(disabled_path(&jar), b"old").expect("write old");
        let states = ModStates::read(&dir, &listed(&[(&old, ModState::Disabled)]), &[]);
        std::fs::write(&jar, b"new").expect("write new");

        let downloaded = vec![new.to_modlist_entry(ModState::Enabled)];
        remove_dropped_mods(&dir, &["a.jar".to_string()], &arrived_paths(std::slice::from_ref(&new), &downloaded));
        let entries = settle_states(&dir, std::slice::from_ref(&new), downloaded, &states, &[]);

        assert!(!jar.exists());
        assert_eq!(std::fs::read(disabled_path(&jar)).expect("read"), b"new");
        assert_eq!(entries[0].state, ModState::Disabled);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The author deleted the file of a mod that is already installed. Its row
    /// keeps the real jar's name, and a failed or served mod is not repeated.
    #[test]
    fn an_installed_mod_curseforge_stopped_serving_keeps_its_row() {
        let (kept, failed, served) = (mod_file("foo-1.0.jar", 20, 200), mod_file("b.jar", 30, 300), mod_file("a.jar", 10, 100));
        let previous = listed(&[
            (&kept, ModState::Disabled),
            (&failed, ModState::DownloadFailed),
            (&served, ModState::Enabled),
        ]);
        let found = super::installed_unserved(&previous, &HashSet::from([100, 200, 300]), &[served]);
        let names: Vec<&str> = found.iter().map(|file| file.file_name.as_str()).collect();
        assert_eq!(names, ["foo-1.0.jar"]);
    }

    /// A new file under its old name whose download failed: what sits at that
    /// name is still the old build, enabled or not, and left in place it would
    /// load while the mod list says the new version is missing.
    #[test]
    fn a_failed_replacement_under_the_old_name_leaves_no_old_build() {
        for (old_on_disk, state) in [("a.jar", ModState::Enabled), ("a.jar.disabled", ModState::Disabled)] {
            let dir = temp_dir("failed-same-name");
            let old = mod_file("a.jar", 10, 100);
            let new = mod_file("a.jar", 10, 200);
            let jar = dir.join("mods").join("a.jar");
            std::fs::write(dir.join("mods").join(old_on_disk), b"old").expect("write old");
            let states = ModStates::read(&dir, &listed(&[(&old, state)]), &[]);

            let downloaded = vec![new.to_modlist_entry(ModState::DownloadFailed)];
            remove_dropped_mods(&dir, &["a.jar".to_string()], &arrived_paths(std::slice::from_ref(&new), &downloaded));
            let entries = settle_states(&dir, std::slice::from_ref(&new), downloaded, &states, &[]);

            assert!(
                !jar.exists() && !disabled_path(&jar).exists(),
                "the old build left as {old_on_disk} must go"
            );
            assert_eq!(entries[0].state, ModState::DownloadFailed);
            std::fs::remove_dir_all(&dir).ok();
        }
    }

    /// A pack may list a mod and ship it in its overrides too. When the listed
    /// one fails to download, the override under that name is still the new one.
    #[test]
    fn an_override_is_kept_when_the_listed_mod_of_that_name_failed() {
        let dir = temp_dir("failed-but-shipped");
        let new = mod_file("core.jar", 10, 200);
        let jar = dir.join("mods").join("core.jar");
        std::fs::write(&jar, b"override").expect("extract override");
        let downloaded = [new.to_modlist_entry(ModState::DownloadFailed)];

        let arrived = arrived_paths(&[new], &downloaded);
        let kept = [arrived.as_slice(), &["mods/core.jar".to_string()]].concat();
        remove_dropped_mods(&dir, &["core.jar".to_string()], &kept);

        assert!(jar.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Windows and macOS reach one file by either spelling, so a mod that comes
    /// back with other letter case is the file just written, not a dropped one.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn a_mod_that_only_changed_letter_case_is_kept() {
        let dir = temp_dir("letter-case");
        let jar = dir.join("mods").join("core.jar");
        std::fs::write(&jar, b"new").expect("write jar");

        remove_dropped_mods(&dir, &["Core.jar".to_string()], &["mods/core.jar".to_string()]);

        assert!(jar.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// An unchanged mod is not fetched again, and its state is read off disk
    /// rather than the mod list: an interrupted toggle leaves the two
    /// disagreeing, and disk is what the game loads.
    #[test]
    fn an_unchanged_mod_keeps_the_state_disk_shows() {
        let dir = temp_dir("unchanged");
        let a = mod_file("a.jar", 10, 100);
        let b = mod_file("b.jar", 11, 110);
        std::fs::write(dir.join("mods").join("a.jar.disabled"), b"a").expect("write a");
        std::fs::write(dir.join("mods").join("b.jar"), b"b").expect("write b");
        // Recorded the other way round from what disk says.
        let previous = listed(&[(&a, ModState::Enabled), (&b, ModState::Disabled)]);
        let states = ModStates::read(&dir, &previous, &[]);

        let entries = settle_states(&dir, &[a.clone(), b.clone()], Vec::new(), &states, &[]);

        let state_of = |name: &str| entries.iter().find(|entry| entry.file_name == name).map(|entry| entry.state);
        assert_eq!(state_of("a.jar"), Some(ModState::Disabled));
        assert_eq!(state_of("b.jar"), Some(ModState::Enabled));
        assert!(dir.join("mods").join("a.jar.disabled").exists(), "neither is moved");
        assert!(dir.join("mods").join("b.jar").exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A new version that could not be fetched stays recorded as such, so the
    /// Mods tab still offers to link it, and remembers that its old version was
    /// off, so the file linked for it arrives off. A later upgrade, with neither
    /// file on disk, still reads the mod as off.
    #[test]
    fn a_new_version_that_failed_to_download_stays_failed_and_off() {
        let dir = temp_dir("failed");
        let old = mod_file("a-1.0.jar", 10, 100);
        let new = mod_file("a-2.0.jar", 10, 200);
        std::fs::write(dir.join("mods").join("a-1.0.jar.disabled"), b"1.0").expect("write old");
        let states = ModStates::read(&dir, &listed(&[(&old, ModState::Disabled)]), &[]);

        let downloaded = vec![new.to_modlist_entry(ModState::DownloadFailed)];
        let entries = settle_states(&dir, std::slice::from_ref(&new), downloaded, &states, &[]);

        assert_eq!(entries[0].state, ModState::DownloadFailed);
        assert!(entries[0].disabled_when_linked, "its old version was off");
        std::fs::remove_file(dir.join("mods").join("a-1.0.jar.disabled")).expect("remove old");
        let previous = HashMap::from([(new.file_name.clone(), entries[0].clone())]);
        let next = mod_file("a-3.0.jar", 10, 300);
        assert!(ModStates::read(&dir, &previous, &[]).was_disabled("mods/a-3.0.jar", next.source.project_id().as_ref()));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A new version that could not be fetched, of a mod the user had on, is
    /// linked on.
    #[test]
    fn a_failed_download_of_a_mod_left_on_is_not_marked_off() {
        let dir = temp_dir("failed-on");
        let old = mod_file("a-1.0.jar", 10, 100);
        let new = mod_file("a-2.0.jar", 10, 200);
        std::fs::write(dir.join("mods").join("a-1.0.jar"), b"1.0").expect("write old");
        let states = ModStates::read(&dir, &listed(&[(&old, ModState::Enabled)]), &[]);

        let downloaded = vec![new.to_modlist_entry(ModState::DownloadFailed)];
        let entries = settle_states(&dir, std::slice::from_ref(&new), downloaded, &states, &[]);

        assert!(!entries[0].disabled_when_linked);
        std::fs::remove_dir_all(&dir).ok();
    }
}
