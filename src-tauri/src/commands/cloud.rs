use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use log::warn;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_opener::OpenerExt;
use yaminabe_launcher_shared::datamodels::{
    AppSettings, CloudInstance, CloudLibrary, DriveAccount, GoogleDriveStatus, InstanceMeta, LaunchQuestion, SyncChoice,
    SyncOutcome, SyncSettings, SyncedInstance,
};
use yaminabe_launcher_shared::error::Error;
use crate::{ActivityGuard, AppState, InstanceActivity, settings_path};
use crate::auth::store::{delete_one, read_one, write_one};
use crate::cloud::drive::Drive;
use crate::cloud::google::{self, GoogleClient};
use crate::cloud::registry::CloudFolder;
use crate::cloud::sync::{Folders, LAUNCH_ANSWER_TIMEOUT, SyncRun, SyncState, Transfer, answer_within};
use crate::commands::instance::{
    create_instance_dir, find_instance_dir, hold_off_sync, instance_meta_file, is_bare_file_name,
};
use crate::commands::launch::{emit_log, last_elsewhere, refuse_while_game_runs, running_elsewhere};
use crate::job::Job;
use crate::json::{read_json, write_json};
use crate::mod_repo::{self, PackTask};

/// The user's sign-in, kept only in the system's credential store.
const REFRESH_ENTRY: &str = "google_drive:refresh";

/// How long the browser's sign-in page may stay unanswered.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// How long the sync after a game waits for a connection while a launch waits
/// for that sync. Without one it goes on through all the repeats.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// A stored entry, or `None` where there is none.
fn read_optional(entry: &str) -> Result<Option<String>, Error> {
    match read_one(entry) {
        Ok(value) => Ok(Some(value)),
        Err(Error::NotExists(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

fn client() -> Result<GoogleClient, Error> {
    GoogleClient::built_in().ok_or_else(|| Error::Auth("this build of the launcher has no Google sign-in.".into()))
}

fn status() -> Result<GoogleDriveStatus, Error> {
    Ok(if GoogleClient::built_in().is_none() {
        GoogleDriveStatus::Unavailable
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

/// Sign in to Google Drive in the user's browser. Cancelling it is not an error:
/// the returned status then says that nobody is signed in.
#[tauri::command]
pub async fn connect_google_drive(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<GoogleDriveStatus, Error> {
    let client = client()?;
    // One started earlier, as before the Settings page was left, is given up.
    state.google_sign_in_cancel.notify_waiters();
    let open_browser = |url: &str| {
        app.opener()
            .open_url(url, Option::<String>::None)
            .map_err(|e| Error::ChildProcess(e.to_string()))
    };
    tokio::select! {
        token = google::sign_in(&state.http_client, client, open_browser) => write_one(REFRESH_ENTRY, &token?)?,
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

impl AppState {
    /// The signed-in user's Google Drive.
    fn drive(&self) -> Result<Drive, Error> {
        let client = client()?;
        let refresh_token = read_optional(REFRESH_ENTRY)?
            .ok_or_else(|| Error::Auth("sign in to Google Drive first.".into()))?;
        Ok(Drive::new(self.http_client.clone(), client, refresh_token))
    }

    /// Whether the instance in `dir` is to be synced, and somebody is signed in.
    fn is_synced(&self, dir: &Path) -> Result<bool, Error> {
        let sync_all = self.settings.read().unwrap().sync_all;
        Ok(SyncState::load(dir)?.is_enabled(sync_all) && status()? == GoogleDriveStatus::SignedIn)
    }

    /// Change the launcher's settings and save them.
    fn change_settings(&self, change: impl FnOnce(&mut AppSettings)) -> Result<(), Error> {
        let mut current = self.settings.write().unwrap();
        let mut settings = current.clone();
        change(&mut settings);
        write_json(settings_path(), &settings)?;
        *current = settings;
        Ok(())
    }

    /// Tell the other computers that these instances no longer run here, as no sync
    /// will. Without a connection they are warned for up to a day.
    async fn unmark_running(&self, ids: &[String]) {
        let unmark = async {
            let drive = self.drive()?;
            let cloud = CloudFolder::open(&drive).await?;
            for id in ids {
                cloud.set_running(id, &crate::computer_name(), false).await?;
                self.marked_running.lock().unwrap().remove(id);
            }
            Ok(())
        };
        if let Err(e) = answer_within(LAUNCH_ANSWER_TIMEOUT, unmark).await {
            warn!("cannot tell other computers that nothing runs here: {e}");
        }
    }
}

#[tauri::command]
pub async fn check_google_drive(state: State<'_, AppState>) -> Result<DriveAccount, Error> {
    state.drive()?.account().await
}

#[tauri::command(async)]
pub fn get_sync_settings(id: String, state: State<'_, AppState>) -> Result<SyncSettings, Error> {
    let settings = state.settings.read().unwrap().clone();
    let dir = find_instance_dir(Path::new(&settings.instance_install_dir), &id)?;
    SyncState::settings(&dir, settings.sync_all, &settings.sync_excluded)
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
    SyncState::save_settings(&state.instance_dir(&id)?, enabled, folders)
}

/// Sync all instances, also new ones, or only the ones switched on.
#[tauri::command(async)]
pub fn set_sync_all(on: bool, state: State<'_, AppState>) -> Result<(), Error> {
    state.change_settings(|settings| settings.sync_all = on)
}

/// Set which folders an instance leaves out of its sync until the user chooses
/// others in its own settings.
#[tauri::command(async)]
pub fn set_sync_excluded(folders: Vec<String>, state: State<'_, AppState>) -> Result<(), Error> {
    let folders = Folders::try_from(folders)?;
    state.change_settings(|settings| settings.sync_excluded = folders.into())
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
    let _activity = state.claim(&id, InstanceActivity::Syncing)?;
    let drive = state.drive()?;
    let dir = state.instance_dir(&id)?;
    let cloud = CloudFolder::open(&drive).await?;
    let name = read_json::<InstanceMeta>(instance_meta_file(&dir))?.name;
    let job = Job { app: &app, id: &id, name: &name };
    InstanceSync { job, state: &state, dir: &dir }.run(&cloud, keep.as_ref(), false).await
}

/// Get an instance ready to launch: if it is synced, download what is newer in
/// Google Drive. Returns what the user has to decide first, if anything, to be
/// called again with the choice in `keep`, or with `launch_anyway` although
/// another computer seems to run it.
#[tauri::command]
pub async fn prepare_launch(
    app: AppHandle,
    id: String,
    keep: Option<SyncChoice>,
    launch_anyway: bool,
    state: State<'_, AppState>,
) -> Result<Option<LaunchQuestion>, Error> {
    let dir = state.instance_dir(&id)?;
    if !launch_anyway && let Some(marker) = running_elsewhere(&dir) {
        return Ok(Some(LaunchQuestion::RunningElsewhere(marker)));
    }
    let name = read_json::<InstanceMeta>(instance_meta_file(&dir))?.name;
    let sync = InstanceSync { job: Job { app: &app, id: &id, name: &name }, state: &state, dir: &dir };
    if !state.is_synced(&dir)? {
        // Left by a sync before it was switched off.
        if SyncState::load(&dir)?.is_pack_missing() {
            let _activity = claim_after_sync(&app, &state, &id).await?;
            let restored = sync.restore_pack().await.map(|()| SyncOutcome::Downloaded);
            sync.end(&restored);
            restored?;
        }
        return Ok(None);
    }
    let _activity = claim_after_sync(&app, &state, &id).await?;
    emit_log(&app, &id, "Checking Google Drive for a newer version...");
    let drive = state.drive()?;
    let check = async {
        let cloud = CloudFolder::open(&drive).await?;
        if launch_anyway {
            return Ok((cloud, None));
        }
        let question = match last_elsewhere(cloud.uploading(&id).await?) {
            Some(marker) => Some(LaunchQuestion::UploadingElsewhere(marker)),
            None => last_elsewhere(cloud.running(&id).await?).map(LaunchQuestion::RunningElsewhere),
        };
        Ok((cloud, question))
    };
    // Without a connection the game must not wait for all the repeats.
    let (cloud, question) = answer_within(LAUNCH_ANSWER_TIMEOUT, check).await?;
    if question.is_some() {
        return Ok(question);
    }
    Ok(match sync.run(&cloud, keep.as_ref(), true).await? {
        SyncOutcome::Conflict(cloud) => Some(LaunchQuestion::Conflict(cloud)),
        _ => None,
    })
}

/// Claim an instance for a sync, once one that is under way is over, such as the
/// upload after the last game.
async fn claim_after_sync(app: &AppHandle, state: &AppState, id: &str) -> Result<ActivityGuard, Error> {
    let mut waiting = false;
    loop {
        if let Some(activity) = ActivityGuard::claim(&state.instance_activity, id, InstanceActivity::Syncing) {
            return Ok(activity);
        }
        let ends_soon = matches!(state.instance_activity.lock().unwrap().get(id), None | Some(InstanceActivity::Syncing));
        if !ends_soon {
            return Err(Error::Busy(format!("instance '{id}' is already busy")));
        }
        if !waiting {
            waiting = true;
            emit_log(app, id, "Waiting for the current sync to finish...");
        }
        // shortcut: also wakes the sync of another instance, which then tries
        // again at its next one; name the instance if that turns out to matter.
        state.launch_waits.notify_waiters();
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Upload what a game has changed, if the instance is synced. Takes over the
/// launch's claim on the instance. The activity dock shows how it ends, as no
/// page waits for it.
pub async fn sync_after_launch(app: AppHandle, id: String, activity: ActivityGuard) {
    let state = app.state::<AppState>();
    let dir = match state.instance_dir(&id).and_then(|dir| Ok(state.is_synced(&dir)?.then_some(dir))) {
        Ok(Some(dir)) => dir,
        Ok(None) => {
            drop(activity);
            // Its sync may have been switched off during the game.
            let marked = state.marked_running.lock().unwrap().contains(&id);
            return if marked { state.unmark_running(&[id]).await };
        }
        Err(e) => return warn!("cannot tell whether '{id}' is synced: {e}"),
    };
    // The game's process is gone, so nothing may try to stop it.
    state.instance_activity.lock().unwrap().insert(id.clone(), InstanceActivity::Syncing);
    let name = read_json::<InstanceMeta>(instance_meta_file(&dir)).map_or_else(|_| id.clone(), |meta| meta.name);
    let sync = InstanceSync { job: Job { app: &app, id: &id, name: &name }, state: &state, dir: &dir };
    sync.job.step("Checking for changes");
    let outcome = async {
        let drive = state.drive()?;
        let launch_waits = async {
            tokio::time::sleep(CONNECT_TIMEOUT).await;
            state.launch_waits.notified().await;
        };
        let cloud = tokio::select! {
            cloud = CloudFolder::open(&drive) => cloud?,
            () = launch_waits => return Err(Error::Cloud("it did not answer in time.".into())),
        };
        sync.run(&cloud, None, false).await
    }
    .await;
    sync.end(&outcome);
}

/// The sync of an instance whose activity slot the caller holds.
struct InstanceSync<'a> {
    job: Job<'a>,
    state: &'a AppState,
    dir: &'a Path,
}

impl InstanceSync<'_> {
    /// Bring the instance and the cloud in step, and tell the other computers
    /// whether it is about to run here.
    async fn run(
        &self,
        cloud: &CloudFolder<'_>,
        keep: Option<&SyncChoice>,
        launching: bool,
    ) -> Result<SyncOutcome, Error> {
        refuse_while_game_runs(self.dir, false).await?;
        // The activity dock only hears of a sync that has something to do.
        let reported = AtomicBool::new(false);
        let report = |step: &str| {
            reported.store(true, Ordering::Relaxed);
            self.job.step(step);
        };
        let excluded = self.state.settings.read().unwrap().sync_excluded.clone();
        let transfer = Transfer { cloud, dir: self.dir, report: &report };
        let mut outcome = SyncRun { transfer, excluded: &excluded, keep, launching }.run().await;
        let done = matches!(&outcome, Ok(outcome) if !matches!(outcome, SyncOutcome::Conflict(_)));
        let mut launches = launching;
        if done && SyncState::load(self.dir)?.is_pack_missing() {
            reported.store(true, Ordering::Relaxed);
            if let Err(e) = self.restore_pack().await {
                // Without its mods the launch is then refused.
                launches = launching && !SyncState::load(self.dir)?.are_mods_missing();
                outcome = Err(e);
            }
        }
        // After a sync that failed the mark stays: this computer may have something
        // that the others do not.
        if done {
            let limit = if launching { LAUNCH_ANSWER_TIMEOUT } else { Duration::MAX };
            self.mark_running(cloud, launches, limit).await;
        }
        if reported.load(Ordering::Relaxed) {
            self.end(&outcome);
        }
        outcome
    }

    async fn mark_running(&self, cloud: &CloudFolder<'_>, runs: bool, limit: Duration) {
        let Job { id, name, .. } = self.job;
        let marked = &self.state.marked_running;
        // Before, as an upload whose answer is lost may still have arrived.
        if runs {
            marked.lock().unwrap().insert(id.to_string());
        }
        match answer_within(limit, cloud.set_running(id, &crate::computer_name(), runs)).await {
            Ok(()) if !runs => { marked.lock().unwrap().remove(id); }
            Ok(()) => {}
            Err(e) => warn!("cannot tell other computers whether '{name}' runs here: {e}"),
        }
    }

    /// Download the modpack's version that a synced instance came with. What is
    /// synced stays, and so do the instance's settings, which another computer may
    /// have changed since it installed that version.
    async fn restore_pack(&self) -> Result<(), Error> {
        let meta: InstanceMeta = read_json(instance_meta_file(self.dir))?;
        let state = SyncState::load(self.dir)?;
        let task = PackTask { job: self.job, dir: self.dir, keep: state.synced_folders(), state: self.state };
        let restored = mod_repo::upgrade_modpack(task, meta.origin.clone()).await;
        write_json(instance_meta_file(self.dir), &meta)?;
        restored?;
        SyncState::pack_arrived(self.dir)
    }

    /// Show in the activity dock how a sync ended.
    fn end(&self, outcome: &Result<SyncOutcome, Error>) {
        match outcome {
            Ok(SyncOutcome::Conflict(_)) => self.job.fail(
                "It has changed here and on another computer. Its next launch or sync asks which version to keep.",
            ),
            Ok(outcome) => self.job.done(*outcome != SyncOutcome::Downloaded),
            Err(e) => self.job.fail(e),
        }
    }
}

/// The instances in the user's Google Drive, for the Library. Empty while nobody
/// is signed in.
#[tauri::command]
pub async fn get_cloud_library(state: State<'_, AppState>) -> Result<CloudLibrary, Error> {
    if status()? != GoogleDriveStatus::SignedIn {
        return Ok(CloudLibrary::default());
    }
    let drive = state.drive()?;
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
        let state = SyncState::load(&dir)?;
        if state.is_enabled(sync_all) {
            synced.push(SyncedInstance { id: meta.id, newer: state.is_behind(&cloud) });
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
    let _activity = state.claim(&id, InstanceActivity::Syncing)?;
    let job = Job { app: &app, id: &id, name: &name };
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
        let drive = state.drive()?;
        let cloud = CloudFolder::open(&drive).await?;
        let dir = create_instance_dir(&install_dir, &free_name(Path::new(&install_dir), &name))?;
        let report = |step: &str| job.step(step);
        Transfer { cloud: &cloud, dir: dir.path(), report: &report }.download_new(&id, ram_mb).await?;
        let path = dir.path().to_path_buf();
        dir.finish();
        // If it fails, the instance stays, and its next launch tries again.
        let sync = InstanceSync { job, state: &state, dir: &path };
        if SyncState::load(&path)?.is_pack_missing() { sync.restore_pack().await } else { Ok(()) }
    }
    .await;
    job.end(&downloaded);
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

/// Forget the sign-in on this computer. Google is not asked to revoke it: that
/// would sign the user out on all their computers.
#[tauri::command]
pub async fn disconnect_google_drive(state: State<'_, AppState>) -> Result<GoogleDriveStatus, Error> {
    state.google_sign_in_cancel.notify_waiters();
    // Not possible any more once signed out.
    let marked: Vec<String> = state.marked_running.lock().unwrap().iter().cloned().collect();
    if !marked.is_empty() {
        state.unmark_running(&marked).await;
    }
    delete_one(REFRESH_ENTRY)?;
    status()
}

#[cfg(test)]
mod tests {
    use super::*;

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
        SyncState::save_settings(&root.join("1"), Some(true), None).unwrap();
        let library = cloud_library(&root, false, vec![cloud("1"), cloud("2"), cloud("3")]).unwrap();
        assert_eq!(library.available, [cloud("3")]);
        assert_eq!(library.synced, [SyncedInstance { id: "1".into(), newer: true }]);

        assert_eq!(free_name(&root, "Pack"), "Pack (2)");
        assert_eq!(free_name(&root, "Other"), "Other");
        assert_eq!(free_name(&root, "../"), "../");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
