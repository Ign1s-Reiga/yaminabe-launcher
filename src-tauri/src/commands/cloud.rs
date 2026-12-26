use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tauri::{AppHandle, Emitter, State};
use tauri_plugin_dialog::{DialogExt, FilePath};
use tauri_plugin_opener::OpenerExt;
use yaminabe_launcher_shared::datamodels::{
    AppSettings, CloudInstance, CloudLibrary, DriveAccount, GoogleDriveStatus, InstanceMeta, SyncChoice, SyncOutcome,
    SyncSettings, SyncedInstance,
};
use yaminabe_launcher_shared::error::Error;
use yaminabe_launcher_shared::ipc::{EVT_INSTALL_PROGRESS, InstallProgress};
use crate::{ActivityGuard, AppState, InstanceActivity, emit_progress, settings_path};
use crate::auth::store::{delete_one, read_one, write_one};
use crate::cloud::drive::Drive;
use crate::cloud::google::{self, GoogleClient};
use crate::cloud::registry::CloudFolder;
use crate::cloud::sync;
use crate::commands::instance::{
    create_instance_dir, find_instance_dir, hold_off_sync, instance_meta_file, is_bare_file_name,
};
use crate::json::{read_json, write_json};

/// The user's own OAuth client and their sign-in with it. Both are kept only in
/// the system's credential store.
const CLIENT_ENTRY: &str = "google_drive:client";
const REFRESH_ENTRY: &str = "google_drive:refresh";

/// How long the browser's sign-in page may stay unanswered.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Google's file is well under 1 KB, so anything far larger is another file.
const MAX_CREDENTIALS_FILE: u64 = 64 * 1024;

/// A stored entry, or `None` where there is none.
fn read_optional(entry: &str) -> Result<Option<String>, Error> {
    match read_one(entry) {
        Ok(value) => Ok(Some(value)),
        Err(Error::NotExists(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

fn load_client() -> Result<GoogleClient, Error> {
    let text = read_optional(CLIENT_ENTRY)?
        .ok_or_else(|| Error::Auth("import your Google credentials first.".into()))?;
    Ok(serde_json::from_str(&text)?)
}

fn store_client(client: &GoogleClient) -> Result<(), Error> {
    // A sign-in belongs to the client it was made with.
    delete_one(REFRESH_ENTRY)?;
    write_one(CLIENT_ENTRY, &serde_json::to_string(client)?)
}

fn status() -> Result<GoogleDriveStatus, Error> {
    Ok(if read_optional(CLIENT_ENTRY)?.is_none() {
        GoogleDriveStatus::NotSetUp
    } else if read_optional(REFRESH_ENTRY)?.is_none() {
        GoogleDriveStatus::SignedOut
    } else {
        GoogleDriveStatus::SignedIn
    })
}

#[tauri::command(async)]
pub fn get_google_drive_status() -> Result<GoogleDriveStatus, Error> {
    status()
}

/// Let the user pick the credentials file from the Google Cloud console and
/// store what it holds. Picking none changes nothing.
#[tauri::command]
pub async fn import_google_credentials(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<GoogleDriveStatus, Error> {
    let (tx, rx) = tokio::sync::oneshot::channel::<Option<FilePath>>();
    app.dialog().file().add_filter("Google credentials", &["json"]).pick_file(move |path| {
        tx.send(path).ok();
    });
    if let Some(FilePath::Path(path)) = rx.await.ok().flatten() {
        if tokio::fs::metadata(&path).await?.len() > MAX_CREDENTIALS_FILE {
            return Err(Error::Invalid("this file is too large to be Google's credentials file.".into()));
        }
        let client = GoogleClient::from_file(&tokio::fs::read(&path).await?)?;
        state.google_sign_in_cancel.notify_waiters();
        store_client(&client)?;
    }
    status()
}

/// Sign in to Google Drive in the user's browser. Cancelling it is not an error:
/// the returned status then says that nobody is signed in.
#[tauri::command]
pub async fn connect_google_drive(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<GoogleDriveStatus, Error> {
    let client = load_client()?;
    // One started earlier, as before the Settings page was left, is given up.
    state.google_sign_in_cancel.notify_waiters();
    let open_browser = |url: &str| {
        app.opener()
            .open_url(url, Option::<String>::None)
            .map_err(|e| Error::ChildProcess(e.to_string()))
    };
    tokio::select! {
        token = google::sign_in(&state.http_client, &client, open_browser) => write_one(REFRESH_ENTRY, &token?)?,
        () = state.google_sign_in_cancel.notified() => {}
        () = tokio::time::sleep(SIGN_IN_TIMEOUT) => {
            return Err(Error::Auth("the sign-in took too long. Try again.".into()));
        }
    }
    status()
}

#[tauri::command]
pub fn cancel_google_drive_sign_in(state: State<'_, AppState>) {
    state.google_sign_in_cancel.notify_waiters();
}

/// The signed-in user's Google Drive.
fn drive(state: &AppState) -> Result<Drive, Error> {
    let client = load_client()?;
    let refresh_token = read_optional(REFRESH_ENTRY)?
        .ok_or_else(|| Error::Auth("sign in to Google Drive first.".into()))?;
    Ok(Drive::new(state.http_client.clone(), client, refresh_token))
}

#[tauri::command]
pub async fn check_google_drive(state: State<'_, AppState>) -> Result<DriveAccount, Error> {
    drive(&state)?.account().await
}

#[tauri::command(async)]
pub fn get_sync_settings(id: String, state: State<'_, AppState>) -> Result<SyncSettings, Error> {
    let (install_dir, sync_all) = {
        let settings = state.settings.read().unwrap();
        (settings.instance_install_dir.clone(), settings.sync_all)
    };
    sync::settings(&find_instance_dir(Path::new(&install_dir), &id)?, sync_all)
}

/// Change whether an instance is synced, or which of its folders.
#[tauri::command(async)]
pub fn save_sync_settings(
    id: String,
    enabled: Option<bool>,
    folders: Option<Vec<String>>,
    state: State<'_, AppState>,
) -> Result<(), Error> {
    let _no_sync = hold_off_sync(&state, &id)?;
    let install_dir = state.settings.read().unwrap().instance_install_dir.clone();
    sync::save_settings(&find_instance_dir(Path::new(&install_dir), &id)?, enabled, folders)
}

/// Sync all instances, also new ones, or only the ones switched on.
#[tauri::command(async)]
pub fn set_sync_all(on: bool, state: State<'_, AppState>) -> Result<(), Error> {
    let mut current = state.settings.write().unwrap();
    let settings = AppSettings { sync_all: on, ..current.clone() };
    write_json(settings_path(), &settings)?;
    *current = settings;
    Ok(())
}

/// Bring an instance and its copy in Google Drive in step. If both have changed,
/// nothing happens until it is called again with the user's choice in `keep`.
#[tauri::command]
pub async fn sync_instance(
    app: AppHandle,
    id: String,
    keep: Option<SyncChoice>,
    state: State<'_, AppState>,
) -> Result<SyncOutcome, Error> {
    let Some(_activity) = ActivityGuard::claim(&state.instance_activity, &id, InstanceActivity::Syncing) else {
        return Err(Error::Busy(format!("instance '{id}' is already busy")));
    };
    let drive = drive(&state)?;
    let install_dir = state.settings.read().unwrap().instance_install_dir.clone();
    let dir = find_instance_dir(Path::new(&install_dir), &id)?;
    let name = read_json::<InstanceMeta>(instance_meta_file(&dir))?.name;

    // The activity dock only hears of a sync that has something to do.
    let reported = AtomicBool::new(false);
    let report = |step: &str| {
        reported.store(true, Ordering::Relaxed);
        emit_progress(&app, &id, &name, step, false, None);
    };
    let outcome = async {
        let cloud = CloudFolder::open(&drive).await?;
        sync::sync(&cloud, &dir, keep.as_ref(), &report).await
    }
    .await;
    if reported.load(Ordering::Relaxed) {
        match &outcome {
            Ok(outcome) => {
                let unchanged = *outcome != SyncOutcome::Downloaded;
                app.emit(EVT_INSTALL_PROGRESS, InstallProgress {
                    id, name, step: "Done".to_string(), done: true, error: None, unchanged,
                }).ok();
            }
            Err(e) => emit_progress(&app, &id, &name, "Failed", false, Some(e.to_string())),
        }
    }
    outcome
}

/// The instances in the user's Google Drive, for the Library. Empty while nobody
/// is signed in.
#[tauri::command]
pub async fn get_cloud_library(state: State<'_, AppState>) -> Result<CloudLibrary, Error> {
    if status()? != GoogleDriveStatus::SignedIn {
        return Ok(CloudLibrary::default());
    }
    let drive = drive(&state)?;
    let in_cloud = CloudFolder::open(&drive).await?.repair().await?.instances;
    let (install_dir, sync_all) = {
        let settings = state.settings.read().unwrap();
        (settings.instance_install_dir.clone(), settings.sync_all)
    };
    cloud_library(Path::new(&install_dir), sync_all, in_cloud)
}

/// Compare the instances under `root` with those in the cloud.
fn cloud_library(root: &Path, sync_all: bool, mut in_cloud: Vec<CloudInstance>) -> Result<CloudLibrary, Error> {
    let mut synced = Vec::new();
    for entry in std::fs::read_dir(root)?.flatten() {
        let dir = entry.path();
        // Not an instance, or one the library reports as unreadable.
        let Ok(meta) = read_json::<InstanceMeta>(instance_meta_file(&dir)) else { continue };
        let Some(index) = in_cloud.iter().position(|cloud| cloud.id == meta.id) else { continue };
        let cloud = in_cloud.remove(index);
        if let Some(newer) = sync::is_cloud_newer(&dir, sync_all, &cloud)? {
            synced.push(SyncedInstance { id: meta.id, newer });
        }
    }
    Ok(CloudLibrary { available: in_cloud, synced })
}

/// Download an instance that this computer does not have.
#[tauri::command]
pub async fn download_cloud_instance(
    app: AppHandle,
    instance: CloudInstance,
    state: State<'_, AppState>,
) -> Result<(), Error> {
    let CloudInstance { id, name, .. } = instance;
    let Some(_activity) = ActivityGuard::claim(&state.instance_activity, &id, InstanceActivity::Syncing) else {
        return Err(Error::Busy(format!("instance '{id}' is already busy")));
    };
    let downloaded = async {
        let (install_dir, ram_mb) = {
            let settings = state.settings.read().unwrap();
            (settings.instance_install_dir.clone(), settings.memory_mb)
        };
        match find_instance_dir(Path::new(&install_dir), &id) {
            Ok(_) => return Err(Error::Invalid(format!("'{name}' is already on this computer"))),
            Err(Error::NotExists(_)) => {}
            // It may be this one, and must not be there twice.
            Err(e) => return Err(e),
        }
        let drive = drive(&state)?;
        let cloud = CloudFolder::open(&drive).await?;
        let dir = create_instance_dir(&install_dir, &free_name(Path::new(&install_dir), &name))?;
        let report = |step: &str| emit_progress(&app, &id, &name, step, false, None);
        sync::download_new(&cloud, &id, dir.path(), ram_mb, &report).await?;
        dir.finish();
        Ok(())
    }
    .await;
    match &downloaded {
        Ok(()) => emit_progress(&app, &id, &name, "Done", true, None),
        Err(e) => emit_progress(&app, &id, &name, "Failed", false, Some(e.to_string())),
    }
    downloaded
}

/// `name`, or with a number if another instance's folder has it already. One that
/// is not a plain name is not looked up, and `create_instance_dir` refuses it.
fn free_name(root: &Path, name: &str) -> String {
    let is_free = |name: &String| {
        let folder = name.trim().to_lowercase();
        !is_bare_file_name(&folder) || !root.join(folder).exists()
    };
    std::iter::once(name.to_string())
        .chain((2..).map(|n| format!("{} ({n})", name.trim())))
        .find(is_free)
        .expect("the numbers do not end")
}

/// Forget the sign-in on this computer, and with `credentials` the OAuth client
/// too. Google is not asked to revoke it: that would sign out every computer
/// that uses the same Google project.
#[tauri::command(async)]
pub fn disconnect_google_drive(credentials: bool, state: State<'_, AppState>) -> Result<GoogleDriveStatus, Error> {
    state.google_sign_in_cancel.notify_waiters();
    delete_one(REFRESH_ENTRY)?;
    if credentials {
        delete_one(CLIENT_ENTRY)?;
    }
    status()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::store::init_test_keyring;

    #[test]
    fn the_library_tells_local_from_cloud_instances() {
        let root = std::env::temp_dir().join(format!("yaminabe-cloud-library-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let cloud = |id: &str| CloudInstance {
            id: id.into(),
            name: "Pack".into(),
            game_version: "1.20.1".into(),
            mod_loader: InstanceMeta::default().mod_loader,
            folders: Vec::new(),
            revision: 1,
            synced_at: 1,
            synced_by: "DESKTOP".into(),
        };
        for id in ["1", "2"] {
            write_json(instance_meta_file(&root.join(id)), &InstanceMeta { id: id.into(), ..Default::default() }).unwrap();
        }
        std::fs::create_dir(root.join("pack")).unwrap();
        sync::save_settings(&root.join("1"), Some(true), None).unwrap();
        let library = cloud_library(&root, false, vec![cloud("1"), cloud("2"), cloud("3")]).unwrap();
        assert_eq!(library.available, [cloud("3")]);
        assert_eq!(library.synced, [SyncedInstance { id: "1".into(), newer: true }]);

        assert_eq!(free_name(&root, "Pack"), "Pack (2)");
        assert_eq!(free_name(&root, "Other"), "Other");
        assert_eq!(free_name(&root, "../"), "../");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn new_credentials_end_the_old_sign_in() {
        init_test_keyring();
        let client = GoogleClient::from_file(
            br#"{"installed":{"client_id":"1.apps.googleusercontent.com","client_secret":"s"}}"#,
        )
        .unwrap();
        assert_eq!(status().unwrap(), GoogleDriveStatus::NotSetUp);
        assert!(load_client().is_err());
        store_client(&client).unwrap();
        assert_eq!(status().unwrap(), GoogleDriveStatus::SignedOut);
        write_one(REFRESH_ENTRY, "token").unwrap();
        assert_eq!(status().unwrap(), GoogleDriveStatus::SignedIn);
        store_client(&client).unwrap();
        assert_eq!(status().unwrap(), GoogleDriveStatus::SignedOut);
        assert!(load_client().is_ok());
        delete_one(CLIENT_ENTRY).unwrap();
    }
}
