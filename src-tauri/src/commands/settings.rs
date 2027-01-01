use std::path::Path;
use tauri::State;
use tauri_plugin_dialog::{DialogExt, FilePath};
use tauri_plugin_opener::OpenerExt;

use crate::{settings_path, AppSettings, AppState};
use yaminabe_launcher_shared::error::Error;
use crate::commands::instance::find_instance_dir;
use crate::json::write_json;

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> AppSettings {
    state.settings.read().unwrap().clone()
}

#[tauri::command]
pub async fn pick_folder(app: tauri::AppHandle) -> Option<String> {
    let (tx, rx) = tokio::sync::oneshot::channel::<Option<String>>();
    app.dialog()
        .file()
        .pick_folder(move |fp| {
            let result = fp.and_then(|file_path| match file_path {
                FilePath::Path(p) => p.to_str().map(|s| s.to_string()),
                _ => None,
            });
            // Send failure means the receiver was dropped before we got here
            // (window closed during pick); nothing actionable to log.
            tx.send(result).ok();
        });
    rx.await.ok().flatten()
}

/// Open a native picker for the files the link flow can accept — `.jar` mods and
/// the `.zip` resource packs a modpack may also fail to fetch — returning the
/// chosen paths: one at most, unless `multiple`.
#[tauri::command]
pub async fn pick_mod_files(multiple: bool, app: tauri::AppHandle) -> Vec<String> {
    let (tx, rx) = tokio::sync::oneshot::channel::<Vec<FilePath>>();
    let dialog = app.dialog().file().add_filter("Mod or resource pack", &["jar", "zip"]);
    if multiple {
        dialog.pick_files(move |paths| { tx.send(paths.unwrap_or_default()).ok(); });
    } else {
        dialog.pick_file(move |path| { tx.send(path.into_iter().collect()).ok(); });
    }
    rx.await.unwrap_or_default().into_iter().filter_map(|fp| match fp {
        FilePath::Path(p) => p.to_str().map(|s| s.to_string()),
        _ => None,
    }).collect()
}

/// Open a native picker for a modpack file already on disk, returning the chosen
/// path. Both supported formats are zips: CurseForge exports `.zip`, Modrinth
/// exports `.mrpack`, and the format is decided by reading the file rather than
/// trusting which extension it arrived under.
#[tauri::command]
pub async fn pick_modpack_file(app: tauri::AppHandle) -> Option<String> {
    let (tx, rx) = tokio::sync::oneshot::channel::<Option<String>>();
    app.dialog()
        .file()
        .add_filter("Modpack", &["zip", "mrpack"])
        .pick_file(move |path| {
            let picked = path.and_then(|fp| match fp {
                FilePath::Path(p) => p.to_str().map(|s| s.to_string()),
                _ => None,
            });
            tx.send(picked).ok();
        });
    rx.await.ok().flatten()
}

/// Names of the well-known subfolders that actually exist for this instance —
/// the single source of truth for the list (the UI renders the instance root
/// plus whatever this returns). Extend the array here to offer more folders.
#[tauri::command]
pub fn get_instance_subfolders(id: String, state: State<'_, AppState>) -> Vec<String> {
    let install_dir = state.install_dir();
    let Ok(dir) = find_instance_dir(Path::new(&install_dir), &id) else {
        return Vec::new();
    };
    ["config", "mods", "resourcepacks", "saves", "shaderpacks", "datapacks"]
        .into_iter()
        .filter(|s| dir.join(s).exists())
        .map(String::from)
        .collect()
}

#[tauri::command]
pub fn open_instance_subfolder(id: String, subfolder: String, app: tauri::AppHandle, state: State<'_, AppState>) -> Result<(), Error> {
    let dir = state.instance_dir(&id)?;
    let path = if subfolder.is_empty() { dir } else { dir.join(&subfolder) };
    app.opener().open_path(path.to_string_lossy().as_ref(), Option::<String>::None)
        .map_err(|e| Error::ChildProcess(e.to_string()))
}

#[tauri::command(async)]
pub fn save_settings(
    settings: AppSettings,
    state: State<'_, AppState>,
) -> Result<(), Error> {
    // Held while writing, so a launch saving its last played instance can't
    // write the old settings over these. Only a launch sets that field, and only
    // the switches that save at once the others.
    let mut current = state.settings.write().unwrap();
    let settings = AppSettings {
        last_played_instance_id: current.last_played_instance_id.clone(),
        sync_provider: current.sync_provider,
        has_google_sign_in: current.has_google_sign_in,
        sync_folder: current.sync_folder.clone(),
        sync_webdav: current.sync_webdav.clone(),
        sync_all: current.sync_all,
        sync_excluded: current.sync_excluded.clone(),
        sandbox_all: current.sandbox_all,
        record_statistics: current.record_statistics,
        ..settings
    };
    write_json(settings_path(), &settings)?;
    *current = settings;
    Ok(())
}
