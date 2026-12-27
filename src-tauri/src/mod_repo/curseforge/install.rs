use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::super::pack_files::{
    align_states, disabled_path, installed_entries, is_kept, override_paths, pack_files_file, path_key,
    remove_dropped, safe_destination, settle_entry, untracked_files, write_untracked_files,
    ModStates,
};
use super::api::{fetch_project_summaries, resolve_project_files, ProjectSummary};
use super::manifest::{
    manifest_file_ids, read_manifest, resolve_loader, ManifestFilesItem, ModpackManifest,
};
use crate::commands::instance::{
    create_instance_dir, instance_meta_file, is_bare_file_name, replace_modlist_entries_for_file_ids,
    upsert_modlist_entries,
};
use crate::emit_progress;
use crate::http_utils::download_resource;
use crate::install_task::ensure_game_and_loader;
use crate::json::{read_json, read_json_or_default, write_json};
use crate::AppState;
use log::{info, warn};
use tauri::State;
use yaminabe_launcher_shared::datamodels::{
    DownloadSource, InstanceMeta, ModListEntry, ModLoader, ModState, ProjectFileInfo,
    ProjectFileReleaseType, ProjectFileTarget, ProjectId,
};
use yaminabe_launcher_shared::error::Error;

/// What the modlist records for one CurseForge file the instance holds.
struct InstalledFile {
    state: ModState,
    file_name: String,
}

/// CurseForge file id → what `previous`, the instance's modlist, records for it:
/// whether its download failed and is due a retry, and the name on disk to
/// delete when the pack drops the file. The modlist is the source of truth for
/// what is installed and is only rewritten when an upgrade finalizes, so a
/// failed (and retried) upgrade keeps diffing against the previous set. Empty
/// when the modlist is missing, degrading to "download everything, remove nothing".
fn installed_curseforge_files(previous: &HashMap<String, ModListEntry>) -> HashMap<u32, InstalledFile> {
    previous
        .values()
        .filter_map(|entry| {
            let (_, file_id) = entry.source.curseforge_ids()?;
            Some((
                file_id,
                InstalledFile { state: entry.state, file_name: entry.file_name.clone() },
            ))
        })
        .collect()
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

/// Extract the modpack's `overrides/` tree into `instance_path`, overwriting
/// any file the pack ships and leaving everything else (user saves, configs,
/// manually-added mods) untouched, and so all in `keep`.
fn extract_overrides<R: std::io::Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    overrides_prefix: &str,
    instance_path: &Path,
    keep: &[String],
) -> Result<(), Error> {
    for i in 0..archive.len() {
        let mut file = archive
            .by_index(i)
            .map_err(|e| Error::Invalid(format!("reading zip entry at index {i}: {e}")))?;

        let entry_name = file.name().to_string();
        let Some(rel) = entry_name.strip_prefix(overrides_prefix) else {
            continue;
        };
        if rel.is_empty() || is_kept(rel, keep) {
            continue;
        }
        // Entry names come from an untrusted zip: refuse one that climbs out
        // of the instance or writes into the launcher's own `.launcher/`.
        let Some(dest) = safe_destination(instance_path, rel) else {
            warn!("skipping override with an unusable path: {entry_name}");
            continue;
        };

        if entry_name.ends_with('/') {
            std::fs::create_dir_all(&dest)?;
        } else {
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut out = std::fs::File::create(&dest)?;
            std::io::copy(&mut file, &mut out)?;
        }
    }
    Ok(())
}


/// The game/loader/manifest state produced by [`prepare_modpack`], handed back so
/// the install and upgrade paths can finish with their own mod handling.
struct PreparedModpack {
    manifest: ModpackManifest,
    /// What the overrides wrote into the directories a pack owns.
    shipped_overrides: Vec<String>,
    mc_version: String,
    mod_loader: ModLoader,
    loader_version: Option<String>,
    version_id: String,
}

/// Shared install/upgrade prefix: resolve the modpack zip URL from
/// `(project_id, file_id)`, stage it in the instance cache, read the manifest,
/// ensure the game + loader are installed, and extract `overrides/` into
/// `instance_path`. The cached zip is processed from disk (not held in memory)
/// and deleted once its overrides are extracted. Mod-list handling and instance
/// metadata differ between install and upgrade, so they stay with the caller.
async fn prepare_modpack(
    app_handle: &tauri::AppHandle,
    id: &str,
    instance_name: &str,
    instance_path: &Path,
    file_id: u32,
    api_key: &str,
    keep: &[String],
    state: &State<'_, AppState>,
) -> Result<PreparedModpack, Error> {
    let http_client = &state.http_client;
    emit_progress(
        app_handle,
        id,
        instance_name,
        "Downloading modpack",
        false,
        None,
    );

    let file = resolve_project_files(&[file_id], api_key, http_client)
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| Error::NotExists(format!("CurseForge file {file_id}")))?;
    let download_url = file.download_url.as_deref().ok_or_else(|| {
        Error::Invalid(format!(
            "CurseForge modpack file {} has no download URL",
            file.file_name
        ))
    })?;
    // The name comes from the API, not from us; refuse one that would stage the
    // zip outside the instance's cache directory.
    if !is_bare_file_name(&file.file_name) {
        return Err(Error::Invalid(format!(
            "CurseForge file {file_id} names itself '{}'",
            file.file_name
        )));
    }
    let cache_path = instance_path
        .join(file.target.directory())
        .join(&file.file_name);
    download_resource(http_client, download_url, &file.sha1, cache_path.clone()).await?;

    let prepared = prepare_from_cached_zip(
        app_handle,
        id,
        instance_name,
        instance_path,
        &cache_path,
        keep,
        state,
    )
    .await;

    // Always drop the staged zip — its overrides are now in the instance and
    // its mods are fetched separately from the manifest.
    std::fs::remove_file(&cache_path).ok();
    prepared
}

/// Read the cached modpack zip from disk: parse the manifest, ensure the game +
/// loader, and extract overrides into the instance. Split out so `prepare_modpack`
/// can delete the cache file on every exit path.
async fn prepare_from_cached_zip(
    app_handle: &tauri::AppHandle,
    id: &str,
    instance_name: &str,
    instance_path: &Path,
    cache_path: &Path,
    keep: &[String],
    state: &State<'_, AppState>,
) -> Result<PreparedModpack, Error> {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(cache_path)?)
        .map_err(|e| Error::Invalid(format!("modpack zip is invalid: {e}")))?;

    let manifest = read_manifest(&mut archive)?;
    let mc_version = manifest.minecraft.version.clone();
    let (mod_loader, loader_version) = resolve_loader(&manifest)?;

    let version_id = ensure_game_and_loader(
        app_handle,
        id,
        instance_name,
        &mc_version,
        &mod_loader,
        &loader_version,
        state,
    )
    .await?;

    emit_progress(
        app_handle,
        id,
        instance_name,
        "Extracting files",
        false,
        None,
    );
    let overrides_prefix = format!("{}/", manifest.overrides.trim_end_matches('/'));
    let shipped_overrides = override_paths(&mut archive, &[&overrides_prefix], instance_path)?;
    record_overrides(instance_path, &shipped_overrides)?;
    extract_overrides(&mut archive, &overrides_prefix, instance_path, keep)?;

    Ok(PreparedModpack {
        manifest,
        shipped_overrides,
        mc_version,
        mod_loader,
        loader_version,
        version_id,
    })
}

/// What differs between installing a pack fetched by id and one read off disk:
/// where the instance says it came from, and what seeds its description.
struct InstallOrigin {
    source: DownloadSource,
    description: String,
}

/// Finish an install once the pack is prepared: resolve and download the mods
/// its manifest lists, record them, and write the instance.
async fn finish_install(
    app_handle: &tauri::AppHandle,
    id: &str,
    instance_name: &str,
    category: String,
    instance_path: &Path,
    prepared: PreparedModpack,
    origin: InstallOrigin,
    api_key: &str,
    state: &State<'_, AppState>,
) -> Result<(), Error> {
    emit_progress(app_handle, id, instance_name, "Downloading mods", false, None);
    let file_ids = manifest_file_ids(&prepared.manifest);
    let mut files = resolve_project_files(&file_ids, api_key, &state.http_client).await?;
    let unserved = unserved_files(&prepared.manifest, &files, api_key, &state.http_client).await;
    files.extend(unserved);
    let modlist_entries =
        crate::mod_repo::download_project_files(files.clone(), instance_path, &state.http_client).await?;

    emit_progress(app_handle, id, instance_name, "Finalizing", false, None);
    write_untracked_files(instance_path, &untracked_arrivals(&files, &modlist_entries))?;
    upsert_modlist_entries(instance_path, modlist_entries)?;
    write_json(pack_files_file(instance_path), &prepared.shipped_overrides)?;

    let meta = InstanceMeta {
        id: id.to_string(),
        name: instance_name.to_string(),
        description: origin.description,
        game_version: prepared.mc_version.clone(),
        mod_loader: prepared.mod_loader.clone(),
        mod_loader_version: prepared.loader_version,
        version_id: prepared.version_id,
        category,
        origin: origin.source,
        ..InstanceMeta::default()
    };
    write_json(instance_meta_file(instance_path), &meta)?;

    info!(
        "Installed '{}' (MC {}, {}) → {}",
        instance_name,
        prepared.mc_version,
        prepared.mod_loader,
        instance_path.display()
    );
    Ok(())
}

pub async fn install_modpack(
    app_handle: &tauri::AppHandle,
    id: &str,
    instance_name: &str,
    category: String,
    source: DownloadSource,
    state: &State<'_, AppState>,
) -> Result<(), Error> {
    let (project_id, file_id) = source
        .curseforge_ids()
        .ok_or_else(|| Error::Unsupported("not a CurseForge modpack source".to_string()))?;
    let (api_key, install_dir) = {
        let settings = state.settings.read().unwrap();
        (settings.curseforge_api_key.clone(), settings.instance_install_dir.clone())
    };
    // Nothing usable exists until the instance record is written, so a failure
    // drops `instance_dir` unfinished, clearing the folder rather than leaving
    // one that blocks retrying the same name — a missing API key gets this far.
    let instance_dir = create_instance_dir(&install_dir, instance_name)?;
    install_by_id(
        app_handle,
        id,
        instance_name,
        category,
        source,
        project_id,
        file_id,
        &api_key,
        instance_dir.path(),
        state,
    )
    .await?;
    instance_dir.finish();
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn install_by_id(
    app_handle: &tauri::AppHandle,
    id: &str,
    instance_name: &str,
    category: String,
    source: DownloadSource,
    project_id: u32,
    file_id: u32,
    api_key: &str,
    instance_path: &Path,
    state: &State<'_, AppState>,
) -> Result<(), Error> {
    let prepared = prepare_modpack(
        app_handle,
        id,
        instance_name,
        instance_path,
        file_id,
        api_key,
        &[],
        state,
    ).await?;

    // Seed the instance description with the pack's own blurb. It is cosmetic,
    // so a failed lookup leaves it empty instead of failing the install.
    let description = match fetch_project_summaries(&[project_id], api_key, &state.http_client).await {
        Ok(projects) => projects
            .get(&project_id)
            .map(|project| project.summary.clone())
            .unwrap_or_default(),
        Err(e) => {
            log::warn!("no description for CurseForge project {project_id}: {e}");
            String::new()
        }
    };

    finish_install(
        app_handle,
        id,
        instance_name,
        category,
        instance_path,
        prepared,
        InstallOrigin { source, description },
        api_key,
        state,
    )
    .await
}

/// Upgrade an existing CurseForge instance to a newer modpack file: re-ensure
/// the (possibly changed) game + loader, overlay the new `overrides/`, diff the
/// mod list against the instance's recorded manifest — downloading only new
/// mods and removing only mods the pack dropped — then update instance metadata.
/// User-added files (saves, screenshots, manual mods) are never touched, and the
/// overrides leave all in `keep` alone.
pub async fn upgrade_modpack(
    app_handle: &tauri::AppHandle,
    id: &str,
    instance_name: &str,
    instance_path: PathBuf,
    source: DownloadSource,
    keep: &[String],
    state: &State<'_, AppState>,
) -> Result<(), Error> {
    let file_id = source
        .curseforge_ids()
        .map(|(_, file_id)| file_id)
        .ok_or_else(|| Error::Unsupported("not a CurseForge modpack source".to_string()))?;
    let api_key = state.settings.read().unwrap().curseforge_api_key.clone();
    let http_client = &state.http_client;

    // The modlist (the installed-mod source of truth) is only rewritten at
    // finalize, so this set survives a failed/retried upgrade for a correct re-diff.
    let previous = installed_entries(&instance_path);
    let installed = installed_curseforge_files(&previous);
    let old_ids: Vec<u32> = installed.keys().copied().collect();
    // What the previous version's overrides installed. An instance from before
    // this record has none, and keeps the override files a new version drops.
    let record = pack_files_file(&instance_path);
    let overrides_before: Vec<String> = if record.exists() { read_json(&record)? } else { Vec::new() };
    // Read before the overrides are extracted over the instance: they and the
    // downloads both rewrite the files that say which mods are off.
    let states = ModStates::read(&instance_path, &previous, &overrides_before);
    let untracked_before = untracked_files(&instance_path);
    let is_held = |file: &ProjectFileInfo| {
        file.source.curseforge_ids().is_some_and(|(_, file_id)| untracked_before.contains_key(&file_id))
    };

    let prepared = prepare_modpack(
        app_handle,
        id,
        instance_name,
        &instance_path,
        file_id,
        &api_key,
        keep,
        state,
    )
    .await;
    // Also where that failed, which may have been halfway through extracting.
    keep_overrides_off(&instance_path, &states)?;
    let prepared = prepared?;

    // Diff the mod list by file id: download additions, remove drops, skip
    // unchanged files already on disk.
    emit_progress(app_handle, id, instance_name, "Updating mods", false, None);
    let new_ids = manifest_file_ids(&prepared.manifest);
    let new_set: HashSet<u32> = new_ids.iter().copied().collect();
    // A file the pack still ships but whose download previously failed has no jar
    // on disk, so an upgrade is the moment to retry it alongside the genuine additions.
    let to_add: HashSet<u32> = new_ids
        .iter()
        .copied()
        .filter(|fid| matches!(installed.get(fid).map(|f| f.state), None | Some(ModState::DownloadFailed)))
        .collect();

    // TODO: the modlist tracks mods, so a resource pack the previous version
    // installed is invisible here and survives a version that drops it. The
    // Modrinth path records what a pack installed to answer this.
    // Names the pack drops, taken from the modlist rather than resolved against
    // the API — an id CurseForge no longer serves would otherwise be skipped,
    // leaving its jar loading against the upgraded pack. Deleting is deferred
    // until the downloads land: a failure in between would strip jars the
    // modlist still calls installed, and a later upgrade to a different target
    // would never fetch them again.
    let old_file_names: Vec<String> = installed
        .iter()
        .filter(|(file_id, _)| !new_set.contains(*file_id))
        .map(|(_, installed_file)| installed_file.file_name.clone())
        .collect();

    // One resolve for the whole new file set — `to_add` is a subset of it, so
    // splitting the result here saves a second round of /v1/mods/files (plus its
    // per-chunk /v1/mods fan-out) against the CurseForge rate limit.
    let mut new_files = resolve_project_files(&new_ids, &api_key, http_client).await?;
    new_files.extend(installed_unserved(&previous, &new_set, &new_files));
    let mut unserved = unserved_files(&prepared.manifest, &new_files, &api_key, http_client).await;
    unserved.retain(|file| !is_held(file) && !already_linked(&instance_path, file));
    new_files.extend(unserved);

    // `to_add` mixes new mods and (all) resource packs — resource packs are never
    // in `installed`, since the modlist tracks only mods. `download_project_files`
    // routes each to the right dir and returns entries for mods alone.
    let added_files: Vec<ProjectFileInfo> = new_files
        .iter()
        .filter(|file| {
            file.source
                .curseforge_ids()
                .is_some_and(|(_, fid)| to_add.contains(&fid))
        })
        // Without a hash it cannot be downloaded, only supplied by the user once.
        .filter(|file| !(file.sha1.is_empty() && is_held(file)))
        .cloned()
        .collect();
    let downloaded =
        crate::mod_repo::download_project_files(added_files, &instance_path, http_client).await?;

    // Everything the new pack ships is now on disk, so the old versions can go,
    // and only then does each new one take the state its old one was left in.
    // A mod that moved into the overrides was just extracted, not dropped.
    let arrived = arrived_paths(&new_files, &downloaded);
    let kept = [arrived.as_slice(), &prepared.shipped_overrides].concat();
    remove_dropped_mods(&instance_path, &old_file_names, &kept);
    let new_paths: Vec<String> = new_files.iter().map(relative_of).collect();
    let claimed: HashSet<String> = new_paths
        .iter()
        .chain(&prepared.shipped_overrides)
        .map(|path| path_key(path))
        .collect();
    let overrides_after = remove_dropped(
        &instance_path,
        &overrides_before,
        prepared.shipped_overrides,
        &claimed,
        &arrived,
    );
    let mut untracked = untracked_arrivals(&new_files, &downloaded);
    untracked.extend(untracked_before.into_iter().filter(|(file_id, _)| new_set.contains(file_id)));
    let new_modlist_entries = settle_states(&instance_path, &new_files, downloaded, &states, &overrides_after);

    emit_progress(app_handle, id, instance_name, "Finalizing", false, None);
    write_untracked_files(&instance_path, &untracked)?;
    replace_modlist_entries_for_file_ids(
        &instance_path,
        &old_ids,
        &old_file_names,
        new_modlist_entries,
    )?;
    write_json(pack_files_file(&instance_path), &overrides_after)?;

    let mut meta: InstanceMeta = read_json(instance_meta_file(&instance_path))?;
    meta.game_version = prepared.mc_version.clone();
    meta.mod_loader = prepared.mod_loader.clone();
    meta.mod_loader_version = prepared.loader_version;
    meta.version_id = prepared.version_id;
    meta.origin = source;
    write_json(instance_meta_file(&instance_path), &meta)?;

    info!(
        "Upgraded '{}' to file {} (MC {}, {})",
        instance_name, file_id, prepared.mc_version, prepared.mod_loader
    );
    Ok(())
}


/// Install a modpack from a zip already on disk. The zip is read where it lies
/// and left alone — it is the user's file, not a staged download — so this skips
/// the fetch that `install_modpack` performs and shares everything after it.
///
/// The instance records a `Manual` origin: a manifest names the mods it wants
/// but not the pack it came from, so there is no project to offer an upgrade
/// against.
pub async fn install_modpack_from_file(
    app_handle: &tauri::AppHandle,
    id: &str,
    instance_name: &str,
    category: String,
    zip_path: &Path,
    state: &State<'_, AppState>,
) -> Result<(), Error> {
    let (api_key, install_dir) = {
        let settings = state.settings.read().unwrap();
        (settings.curseforge_api_key.clone(), settings.instance_install_dir.clone())
    };
    let instance_dir = create_instance_dir(&install_dir, instance_name)?;
    install_from_zip(
        app_handle,
        id,
        instance_name,
        category,
        zip_path,
        &api_key,
        instance_dir.path(),
        state,
    )
    .await?;
    instance_dir.finish();
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn install_from_zip(
    app_handle: &tauri::AppHandle,
    id: &str,
    instance_name: &str,
    category: String,
    zip_path: &Path,
    api_key: &str,
    instance_path: &Path,
    state: &State<'_, AppState>,
) -> Result<(), Error> {
    let prepared = prepare_from_cached_zip(
        app_handle,
        id,
        instance_name,
        instance_path,
        zip_path,
        &[],
        state,
    )
    .await?;

    // A manifest carries no project id for the pack itself, so there is nothing
    // to offer an upgrade against; the pack's own name is the best description
    // available without an API lookup that could not identify it anyway.
    let description = prepared.manifest.name.clone();
    finish_install(
        app_handle,
        id,
        instance_name,
        category,
        instance_path,
        prepared,
        InstallOrigin { source: DownloadSource::Manual, description },
        api_key,
        state,
    )
    .await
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
