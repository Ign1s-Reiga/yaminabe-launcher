use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tauri::{AppHandle, Emitter, State};
use tauri_plugin_dialog::{DialogExt, FilePath};
use tauri_plugin_opener::OpenerExt;
use yaminabe_launcher_shared::datamodels::{AppSettings, DriveAccount, GoogleDriveStatus, InstanceMeta, SyncChoice, SyncOutcome, SyncSettings};
use yaminabe_launcher_shared::error::Error;
use yaminabe_launcher_shared::ipc::{EVT_INSTALL_PROGRESS, InstallProgress};
use crate::{ActivityGuard, AppState, InstanceActivity, emit_progress, settings_path};
use crate::auth::store::{delete_one, read_one, write_one};
use crate::cloud::drive::Drive;
use crate::cloud::google::{self, GoogleClient};
use crate::cloud::registry::CloudFolder;
use crate::cloud::sync;
use crate::commands::instance::{find_instance_dir, hold_off_sync, instance_meta_file};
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
