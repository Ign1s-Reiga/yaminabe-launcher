use crate::commands::instance::{
    instance_meta_file, is_bare_file_name, modlist_file, new_instance_id, save_instance_icon,
    upsert_modlist_entries,
};
use crate::http_utils::sha1_hex;
use crate::json::{read_json, read_json_or_default, write_json};
use crate::cloud::sync::{PackState, SyncState};
use crate::job::Job;
use crate::commands::launch::refuse_while_game_runs;
use crate::mod_repo::{self, PackBackup, PackTask};
use crate::{AppState, InstanceActivity};
use serde::{Deserialize, Serialize};
use std::path::Path;
use tauri::State;
use tauri_plugin_opener::OpenerExt;
use yaminabe_launcher_shared::datamodels::{
    DownloadSource, InstanceMeta, LocalModpackInfo, ModListEntry, ModLoader,
    ModProjectSearchResults, ModState, PackBackupInfo, Platform, ProjectFileInfo, ProjectFileTarget,
    ProjectId, ProjectSortField, SearchOptions,
};
use yaminabe_launcher_shared::error::Error;

#[tauri::command]
pub async fn search_projects(
    option: SearchOptions,
    state: State<'_, AppState>,
) -> Result<ModProjectSearchResults, Error> {
    let api_key = state.curseforge_api_key();
    mod_repo::search_projects(&option, &state.http_client, &api_key).await
}

#[tauri::command]
pub async fn list_project_files(
    project_id: ProjectId,
    target: ProjectFileTarget,
    game_version: Option<String>,
    mod_loader: Option<ModLoader>,
    index: u32,
    state: State<'_, AppState>,
) -> Result<Vec<ProjectFileInfo>, Error> {
    let api_key = state.curseforge_api_key();
    mod_repo::list_project_files(
        project_id,
        target,
        game_version,
        mod_loader,
        index,
        &state.http_client,
        &api_key,
    )
    .await
}

#[tauri::command]
pub async fn install_modpack(
    app_handle: tauri::AppHandle,
    instance_name: String,
    category: String,
    source: DownloadSource,
    icon_url: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), Error> {
    let id = new_instance_id();
    let job = Job { app: &app_handle, id: &id, name: &instance_name, category: &category };
    let result = async {
        let dir = mod_repo::install_modpack(job, category.clone(), source, &state).await?;
        // Before "Done", which refreshes the library, so the new card finds it.
        // Cosmetic, so a pack whose icon fails still counts as installed.
        if let Some(url) = icon_url
            && let Err(e) = save_instance_icon(&dir, &url, &state.http_client).await
        {
            log::warn!("no icon for instance '{instance_name}': {e}");
        }
        Ok(())
    }
    .await;
    job.end(&result);
    result
}

#[tauri::command]
pub async fn upgrade_modpack(
    app_handle: tauri::AppHandle,
    instance_id: String,
    source: DownloadSource,
    state: State<'_, AppState>,
) -> Result<(), Error> {
    // The upgrade modal closes before this runs, so an Err alone would be
    // invisible. Until the instance's name is read, its id stands in for it.
    let unnamed = Job { app: &app_handle, id: &instance_id, name: &instance_id, category: "" };
    let found = || {
        let activity = state.claim(&instance_id, InstanceActivity::Upgrading)?;
        let dir = state.instance_dir(&instance_id)?;
        let meta: InstanceMeta = read_json(instance_meta_file(&dir))?;
        Ok((activity, dir, meta))
    };
    let (_activity, dir, meta) = found().inspect_err(|e: &Error| unnamed.fail(e))?;

    let job = Job { name: &meta.name, ..unnamed };
    let result = async {
        if !meta.origin.is_managed() {
            return Err(Error::Invalid("instance was not installed from a modpack".to_string()));
        }
        job.step("Preparing upgrade");
        let task = PackTask { job, dir: &dir, keep: Default::default(), state: &state };
        mod_repo::upgrade_modpack(task, source).await?;
        SyncState::set_pack(&dir, PackState::Complete)
    }
    .await;
    job.end(&result);
    result
}

/// The settings that the last upgrade of the instance's modpack replaced, if any.
#[tauri::command(async)]
pub fn get_pack_backup(id: String, state: State<'_, AppState>) -> Result<Option<PackBackupInfo>, Error> {
    PackBackup::of(&state.instance_dir(&id)?).info()
}

/// Put those settings back, or if they are, the pack's.
#[tauri::command]
pub async fn swap_pack_backup(id: String, state: State<'_, AppState>) -> Result<(), Error> {
    let _activity = state.claim(&id, InstanceActivity::Modifying)?;
    let dir = state.instance_dir(&id)?;
    // It would write its own settings over them when it ends.
    refuse_while_game_runs(&dir, true).await?;
    PackBackup::of(&dir).swap()
}

#[tauri::command]
pub async fn download_mods(
    files: Vec<ProjectFileInfo>,
    instance_id: String,
    state: State<'_, AppState>,
) -> Result<(), Error> {
    let _activity = state.claim(&instance_id, InstanceActivity::Modifying)?;
    let instance_path = state.instance_dir(&instance_id)?;
    let entries =
        mod_repo::download_project_files(files, &instance_path, &state.http_client).await?;
    upsert_modlist_entries(&instance_path, entries)
}

/// Result of a link attempt: the input paths linked, those that matched no
/// `DownloadFailed` entry (by SHA-1), and the error a failed copy stopped on.
/// The paths after the one that failed were not tried.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkOutcome {
    linked: Vec<String>,
    unmatched: Vec<String>,
    error: Option<String>,
}

/// Resolve `DownloadFailed` files by linking copies the user supplies from disk.
/// Each path is hashed and matched against a failed entry's recorded SHA-1, so
/// any local copy of the right file works whatever it is called. A file the site
/// published no hash for is matched by the name the manifest recorded instead, or
/// by `entry_name`: the entry the user picked the file for.
///
/// A match is copied into the entry's target directory under the entry's name.
/// Mods flip to `Enabled`, or to `Disabled` under the `.disabled` name for one
/// the user had off; anything else leaves the modlist, which tracks mods and
/// only held the entry to drive this prompt.
#[tauri::command(async)]
pub fn link_mods(
    instance_id: String,
    file_paths: Vec<String>,
    entry_name: Option<String>,
    state: State<'_, AppState>,
) -> Result<LinkOutcome, Error> {
    let _activity = state.claim(&instance_id, InstanceActivity::Modifying)?;
    let instance_dir = state.instance_dir(&instance_id)?;
    let mut modlist: Vec<ModListEntry> = read_json_or_default(modlist_file(&instance_dir))?;
    let mut linked = Vec::new();
    let mut unmatched = Vec::new();
    let mut copy_error = None;
    for path in &file_paths {
        let Ok(bytes) = std::fs::read(path) else {
            log::warn!("link_mods: cannot read {path}");
            unmatched.push(path.clone());
            continue;
        };
        let sha1 = sha1_hex(&bytes);
        let supplied_name = Path::new(path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let name = entry_name.as_deref().unwrap_or(&supplied_name);
        let Some(index) = pending_entry(&modlist, &sha1, name) else {
            unmatched.push(path.clone());
            continue;
        };

        let (file_name, target, disabled_when_linked) = {
            let entry = &modlist[index];
            (entry.file_name.clone(), entry.target, entry.disabled_when_linked)
        };
        // The name came from the site, not from us; refuse one that would place
        // the copy outside the entry's own directory.
        if !is_bare_file_name(&file_name) {
            log::warn!("link_mods: refusing to write '{file_name}'");
            unmatched.push(path.clone());
            continue;
        }
        let target_dir = instance_dir.join(target.directory());
        // A mod the user had off arrives off, unless its pack ships that name.
        let disabled_name = format!("{file_name}.disabled");
        let off = disabled_when_linked && target.tracks_modlist() && !target_dir.join(&disabled_name).exists();
        let dest = target_dir.join(if off { &disabled_name } else { &file_name });
        let copied = std::fs::create_dir_all(&target_dir).and_then(|()| std::fs::write(&dest, &bytes));
        if let Err(e) = copied {
            copy_error = Some(e);
            break;
        }
        linked.push(path.clone());
        if target.tracks_modlist() {
            modlist[index].state = if off { ModState::Disabled } else { ModState::Enabled };
            modlist[index].disabled_when_linked = false;
            // Same gap as a download: with no published size, the copy just
            // written is the measurement.
            if modlist[index].size == 0 {
                modlist[index].size = bytes.len() as u64;
            }
        } else if let Some((_, file_id)) = modlist.remove(index).source.curseforge_ids() {
            // With its row gone, the record is what tells an upgrade it is here.
            // Without it, an upgrade only asks for the file again, so carry on.
            let mut untracked = mod_repo::untracked_files(&instance_dir);
            untracked.insert(file_id, format!("{}/{file_name}", target.directory()));
            if let Err(e) = mod_repo::write_untracked_files(&instance_dir, &untracked) {
                log::warn!("link_mods: cannot record {file_name}: {e}");
            }
        }
    }
    // Also after a failed copy, for the files copied before it.
    if !linked.is_empty() {
        write_json(modlist_file(&instance_dir), &modlist)?;
    }
    let error = copy_error.map(|e| Error::from(e).to_string());
    Ok(LinkOutcome { linked, unmatched, error })
}

/// The failed entry a supplied file is for: the one recorded with its hash, or
/// else the one called `name`, if that entry has no hash to check against.
fn pending_entry(modlist: &[ModListEntry], sha1: &str, name: &str) -> Option<usize> {
    let failed = |e: &ModListEntry| e.state == ModState::DownloadFailed;
    modlist
        .iter()
        .position(|e| failed(e) && !e.sha1.is_empty() && e.sha1 == sha1)
        .or_else(|| modlist.iter().position(|e| failed(e) && e.sha1.is_empty() && e.file_name == name))
}

/// Open the page a failed file can be downloaded from in the user's browser, so
/// linking it by hand does not start with hunting for it.
#[tauri::command]
pub async fn open_project_page(
    source: DownloadSource,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<(), Error> {
    let api_key = state.curseforge_api_key();
    let url = mod_repo::project_page_url(&source, &api_key, &state.http_client).await?;
    app.opener()
        .open_url(url, Option::<String>::None)
        .map_err(|e| Error::ChildProcess(e.to_string()))
}

/// What the page of an instance's modpack says on its site, as safe HTML.
#[tauri::command]
pub async fn get_modpack_description(source: DownloadSource, state: State<'_, AppState>) -> Result<String, Error> {
    mod_repo::project_description(&source, &state.curseforge_api_key(), &state.http_client).await
}

/// How long a cached page of popular modpacks is served without asking
/// CurseForge again. They move on the order of days; the Home page asks on
/// every visit.
const POPULAR_TTL_MS: i64 = 6 * 60 * 60 * 1000;

fn popular_cache_file() -> std::path::PathBuf {
    crate::caches_dir().join("popular_modpacks.json")
}

/// A cached response and when it was taken, so freshness is decided here rather
/// than trusted from a header the search endpoint does not send.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachedPopular {
    fetched_at: i64,
    results: ModProjectSearchResults,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_millis() as i64)
        .unwrap_or_default()
}

/// The most-downloaded modpacks, cached on disk.
///
/// A fresh cache is served without a request at all. A stale one is still kept
/// as the fallback: if CurseForge cannot be reached, yesterday's list beats an
/// empty section, and only a cold cache surfaces the error.
#[tauri::command]
pub async fn get_popular_modpacks(
    state: State<'_, AppState>,
) -> Result<ModProjectSearchResults, Error> {
    let cached: Option<CachedPopular> = read_json(popular_cache_file()).ok();
    if let Some(cached) = &cached {
        if now_ms().saturating_sub(cached.fetched_at) < POPULAR_TTL_MS {
            return Ok(cached.results.clone());
        }
    }

    let api_key = state.curseforge_api_key();
    let option = SearchOptions {
        query: String::new(),
        index: 0,
        target: ProjectFileTarget::Modpack,
        game_version: None,
        mod_loader: None,
        sort: ProjectSortField::Popularity,
        platform: Platform::CurseForge,
    };
    match mod_repo::search_projects(&option, &state.http_client, &api_key).await {
        Ok(results) => {
            let entry = CachedPopular { fetched_at: now_ms(), results };
            if let Err(e) = write_json(popular_cache_file(), &entry) {
                log::warn!("cannot cache popular modpacks: {e}");
            }
            Ok(entry.results)
        }
        Err(e) => match cached {
            Some(cached) => {
                log::warn!("serving stale popular modpacks: {e}");
                Ok(cached.results)
            }
            None => Err(e),
        },
    }
}

/// Describe a modpack zip on disk without installing it, so the picker can show
/// what was chosen and reject a zip that is not a CurseForge modpack before an
/// instance directory exists.
#[tauri::command]
pub fn read_modpack_file(file_path: String) -> Result<LocalModpackInfo, Error> {
    mod_repo::read_local_modpack(Path::new(&file_path))
}

/// Install a modpack from a zip the user already has. Progress reaches the
/// activity dock through the same events as an install from the search page.
#[tauri::command]
pub async fn install_modpack_from_file(
    app_handle: tauri::AppHandle,
    instance_name: String,
    category: String,
    file_path: String,
    state: State<'_, AppState>,
) -> Result<(), Error> {
    let id = new_instance_id();
    let job = Job { app: &app_handle, id: &id, name: &instance_name, category: &category };
    let result = mod_repo::install_modpack_from_file(job, category.clone(), Path::new(&file_path), &state).await;
    job.end(&result);
    result
}

#[cfg(test)]
mod tests {
    use super::pending_entry;
    use yaminabe_launcher_shared::datamodels::{DownloadSource, ModListEntry, ModState, ProjectFileTarget};

    #[test]
    fn a_supplied_file_finds_its_failed_entry() {
        let entry = |file_name: &str, sha1: &str, state: ModState| ModListEntry {
            file_name: file_name.to_string(),
            project_name: String::new(),
            icon_url: None,
            sha1: sha1.to_string(),
            source: DownloadSource::Manual,
            target: ProjectFileTarget::Mod,
            size: 0,
            state,
            disabled_when_linked: false,
        };
        let modlist = [
            entry("done.jar", "", ModState::Enabled),
            entry("hashed.jar", "abc", ModState::DownloadFailed),
            entry("curseforge-20-200.jar", "", ModState::DownloadFailed),
        ];
        // The hash decides, whatever the file is called or picked for.
        assert_eq!(pending_entry(&modlist, "abc", "curseforge-20-200.jar"), Some(1));
        assert_eq!(pending_entry(&modlist, "def", "curseforge-20-200.jar"), Some(2));
        // A name is not enough where a hash says the file is another one.
        assert_eq!(pending_entry(&modlist, "def", "hashed.jar"), None);
        assert_eq!(pending_entry(&modlist, "def", "done.jar"), None);
    }
}
