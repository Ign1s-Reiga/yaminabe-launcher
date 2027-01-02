use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use log::warn;
use tokio::sync::RwLockWriteGuard;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;
use yaminabe_launcher_shared::datamodels::{
    AppSettings, CloudInstance, CloudLibrary, DriveAccount, InstanceMeta, LaunchAnswers,
    LaunchQuestion, SyncChoice, SyncOutcome, SyncSettings, SyncProvider, SyncStorages, SyncedInstance, WebDavServer,
};
use yaminabe_launcher_shared::error::Error;
use yaminabe_launcher_shared::ipc::{EVT_PLAYED, PlayTime};
use crate::{ActivityGuard, AppState, InstanceActivity, settings_path};
use crate::auth::store::{delete_one, read_one, write_one};
use crate::cloud::drive::Drive;
use crate::cloud::folder::LocalFolder;
use crate::cloud::google::{self, GoogleClient};
use crate::cloud::registry::CloudFolder;
use crate::cloud::storage::Storage;
use crate::cloud::sync::{Folders, LAUNCH_ANSWER_TIMEOUT, PackState, SyncRun, SyncState, Transfer, answer_within};
use crate::cloud::webdav::{WebDav, parse_address};
use crate::commands::instance::{
    create_instance_dir, find_instance_dir, hold_off_sync, instance_meta_file, is_bare_file_name, missing_mods,
};
use crate::commands::launch::{asks_about_last_game, emit_log, last_elsewhere, refuse_while_game_runs, running_elsewhere};
use crate::job::Job;
use crate::json::{read_json, write_json};
use crate::mod_repo::{self, Keep, PackTask};
use crate::sandbox::remove_new_links;

/// The user's sign-in, kept only in the system's credential store.
const REFRESH_ENTRY: &str = "google_drive:refresh";

/// The password of the WebDAV server, kept as the sign-in is.
const WEBDAV_ENTRY: &str = "webdav:password";

/// How long a storage may take to answer before it is used.
const TRY_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the browser's sign-in page may stay unanswered.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// How long the sync after a game waits for a connection while a launch waits
/// for that sync. Without one it goes on through all the repeats.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long after an instance was marked as running its launch may take to begin.
const LAUNCH_BEGINS: Duration = Duration::from_secs(30);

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

/// The storages that are set up on this computer, and which one is in use.
#[tauri::command(async)]
pub fn get_sync_storages(state: State<'_, AppState>) -> SyncStorages {
    let settings = state.settings.read().unwrap().clone();
    let all = [SyncProvider::GoogleDrive, SyncProvider::Folder, SyncProvider::WebDav];
    let set_up: Vec<SyncProvider> = all.into_iter().filter(|provider| state.is_set_up(*provider)).collect();
    SyncStorages {
        in_use: set_up.contains(&settings.sync_provider).then_some(settings.sync_provider),
        set_up,
        folder: settings.sync_folder,
        webdav: settings.sync_webdav.unwrap_or_default(),
        has_google: GoogleClient::built_in().is_some(),
    }
}

/// Set up Google Drive by signing in to it in the user's browser. Returns whether that
/// was done, as the user can also cancel it.
#[tauri::command]
pub async fn connect_google_drive(app: AppHandle, state: State<'_, AppState>) -> Result<bool, Error> {
    let client = client()?;
    // The account may change, so it is not asked for in vain.
    if state.settings.read().unwrap().sync_provider == SyncProvider::GoogleDrive {
        drop(state.start_leaving()?);
    }
    // One started earlier, as before the Settings page was left, is given up.
    state.google_sign_in_cancel.notify_waiters();
    let open_browser = |url: &str| {
        app.opener()
            .open_url(url, Option::<String>::None)
            .map_err(|e| Error::ChildProcess(e.to_string()))
    };
    let token = tokio::select! {
        token = google::sign_in(&state.http_client, client, open_browser) => token?,
        () = state.google_sign_in_cancel.notified() => return Ok(false),
        () = tokio::time::sleep(SIGN_IN_TIMEOUT) => {
            return Err(Error::Auth("the sign-in took too long. Try again.".into()));
        }
    };
    state.set_up(SyncProvider::GoogleDrive, Some((REFRESH_ENTRY, &token)), |_| ()).await?;
    Ok(true)
}

/// Set up a folder as a storage, also on a network share.
#[tauri::command]
pub async fn set_up_sync_folder(path: String, state: State<'_, AppState>) -> Result<(), Error> {
    let folder = LocalFolder::new(Path::new(&path));
    // It could else sync itself.
    if folder.is_in(&state.install_dir()) {
        return Err(Error::Invalid("choose a folder outside the Instance Root.".into()));
    }
    let folder = Storage::Folder(folder);
    answer_within(TRY_TIMEOUT, CloudFolder::open(&folder)).await?;
    state.set_up(SyncProvider::Folder, None, |settings| settings.sync_folder = path).await
}

/// Set up a WebDAV server as a storage.
#[tauri::command]
pub async fn set_up_webdav(url: String, user: String, password: String, state: State<'_, AppState>) -> Result<(), Error> {
    let url = parse_address(&url)?.to_string();
    let server = Storage::WebDav(WebDav::new(state.http_client.clone(), &url, user.clone(), password.clone())?);
    answer_within(TRY_TIMEOUT, CloudFolder::open(&server)).await?;
    let server = WebDavServer { url, user };
    let password = Some((WEBDAV_ENTRY, password.as_str()));
    state.set_up(SyncProvider::WebDav, password, |settings| settings.sync_webdav = Some(server)).await
}

/// Sync with another storage from now on. What is in the old one stays there.
#[tauri::command]
pub async fn use_storage(provider: SyncProvider, state: State<'_, AppState>) -> Result<(), Error> {
    if !state.is_set_up(provider) {
        return Err(Error::Cloud("this storage is not set up.".into()));
    }
    state.leave_storage(|| state.change_settings(|settings| settings.sync_provider = provider)).await
}

/// Forget on this computer how to reach a storage. What is in it stays, and Google is
/// not asked to revoke the sign-in: that would sign the user out on all their computers.
#[tauri::command]
pub async fn remove_storage(provider: SyncProvider, state: State<'_, AppState>) -> Result<(), Error> {
    let forget = || match provider {
        SyncProvider::GoogleDrive => {
            delete_one(REFRESH_ENTRY)?;
            state.change_settings(|settings| settings.has_google_sign_in = Some(false))
        }
        SyncProvider::Folder => state.change_settings(|settings| settings.sync_folder.clear()),
        SyncProvider::WebDav => {
            delete_one(WEBDAV_ENTRY)?;
            state.change_settings(|settings| settings.sync_webdav = None)
        }
    };
    let is_in_use = state.settings.read().unwrap().sync_provider == provider;
    if is_in_use { state.leave_storage(forget).await } else { forget() }
}

/// Check that a storage can be reached. Google also says whose account it is.
#[tauri::command]
pub async fn check_storage(provider: SyncProvider, state: State<'_, AppState>) -> Result<Option<DriveAccount>, Error> {
    if provider == SyncProvider::GoogleDrive {
        return state.drive()?.account().await.map(Some);
    }
    CloudFolder::open(&state.storage(provider)?).await?;
    Ok(None)
}

/// Whether there is a storage that instances can sync with.
#[tauri::command(async)]
pub fn is_cloud_connected(state: State<'_, AppState>) -> bool {
    state.is_connected()
}

#[tauri::command]
pub fn cancel_google_drive_sign_in(state: State<'_, AppState>) {
    state.google_sign_in_cancel.notify_waiters();
}

impl AppState {
    /// The signed-in user's Google Drive.
    fn drive(&self) -> Result<Drive, Error> {
        let client = client()?;
        let refresh_token = self.google_sign_in()?
            .ok_or_else(|| Error::Auth("sign in to Google Drive first.".into()))?;
        Ok(Drive::new(self.http_client.clone(), client, refresh_token))
    }

    /// The sign-in to Google Drive, if there is one. Whether there is gets noted, for when
    /// it cannot be read. Up to 2.3.1 it was not.
    fn google_sign_in(&self) -> Result<Option<String>, Error> {
        let token = read_optional(REFRESH_ENTRY)?;
        let found = Some(token.is_some());
        if self.settings.read().unwrap().has_google_sign_in != found
            && let Err(e) = self.change_settings(|settings| settings.has_google_sign_in = found)
        {
            warn!("cannot note whether there is a sign-in to Google Drive: {e}");
        }
        Ok(token)
    }

    fn storage(&self, provider: SyncProvider) -> Result<Storage, Error> {
        let settings = self.settings.read().unwrap().clone();
        let missing = || Error::Cloud("set up a storage in the settings first.".into());
        Ok(match provider {
            SyncProvider::GoogleDrive => Storage::Drive(self.drive()?),
            SyncProvider::Folder if settings.sync_folder.is_empty() => return Err(missing()),
            SyncProvider::Folder => Storage::Folder(LocalFolder::new(Path::new(&settings.sync_folder))),
            SyncProvider::WebDav => {
                let server = settings.sync_webdav.ok_or_else(missing)?;
                let password = read_optional(WEBDAV_ENTRY)?
                    .ok_or_else(|| Error::Auth("the WebDAV server's password is missing. Set the server up again.".into()))?;
                Storage::WebDav(WebDav::new(self.http_client.clone(), &server.url, server.user, password)?)
            }
        })
    }

    /// The storage that the instances sync with.
    fn storage_in_use(&self) -> Result<Storage, Error> {
        let provider = self.settings.read().unwrap().sync_provider;
        self.storage(provider)
    }

    /// One whose sign-in or password cannot be read counts too, and its check says why. But
    /// not Google Drive without a sign-in, as that is in use from the start.
    fn is_set_up(&self, provider: SyncProvider) -> bool {
        let settings = self.settings.read().unwrap().clone();
        match provider {
            SyncProvider::GoogleDrive => {
                GoogleClient::built_in().is_some()
                    && self.google_sign_in().map_or(settings.has_google_sign_in != Some(false), |token| token.is_some())
            }
            SyncProvider::Folder => !settings.sync_folder.is_empty(),
            SyncProvider::WebDav => settings.sync_webdav.is_some(),
        }
    }

    fn is_connected(&self) -> bool {
        let provider = self.settings.read().unwrap().sync_provider;
        self.is_set_up(provider)
    }

    /// Save how to reach a storage, with its `secret` and the entry for that. It is used
    /// at once only if no other is.
    async fn set_up(
        &self,
        provider: SyncProvider,
        secret: Option<(&str, &str)>,
        change: impl FnOnce(&mut AppSettings) + Send,
    ) -> Result<(), Error> {
        let in_use = self.is_connected().then(|| self.settings.read().unwrap().sync_provider);
        let save = || {
            if let Some((entry, value)) = secret {
                write_one(entry, value)?;
            }
            self.change_settings(|settings| {
                change(settings);
                settings.sync_provider = in_use.unwrap_or(provider);
            })
        };
        if in_use == Some(provider) { self.leave_storage(save).await } else { save() }
    }

    /// Whether the instance in `dir` is to be synced, and there is a storage for it.
    fn is_synced(&self, dir: &Path) -> Result<bool, Error> {
        let sync_all = self.settings.read().unwrap().sync_all;
        Ok(SyncState::load(dir)?.is_enabled(sync_all) && self.is_connected())
    }

    /// Change the launcher's settings and save them.
    pub(super) fn change_settings(&self, change: impl FnOnce(&mut AppSettings)) -> Result<(), Error> {
        let mut current = self.settings.write().unwrap();
        let mut settings = current.clone();
        change(&mut settings);
        write_json(settings_path(), &settings)?;
        *current = settings;
        Ok(())
    }

    /// Tell the other computers in `storage` that these instances no longer run here, as no
    /// sync will. Without a connection they are warned for up to a day.
    async fn unmark_running(&self, storage: Result<Storage, Error>, ids: &[String]) {
        let unmark = async {
            let storage = storage?;
            let cloud = CloudFolder::open(&storage).await?;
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

    /// Stop using the storage by `change`. The old one may be gone for good.
    async fn leave_storage(&self, change: impl FnOnce() -> Result<(), Error> + Send) -> Result<(), Error> {
        let _leaving = self.start_leaving()?;
        let old = self.storage_in_use();
        change()?;
        // Left by games that have ended. Not before the change, as they stay if that fails.
        let marked: Vec<String> = std::mem::take(&mut *self.marked_running.lock().unwrap()).into_keys().collect();
        if !marked.is_empty() {
            self.unmark_running(old, &marked).await;
        }
        Ok(())
    }

    /// Keep syncs and launches from beginning, or fail while the storage has to warn other
    /// computers of a game here.
    fn start_leaving(&self) -> Result<RwLockWriteGuard<'_, ()>, Error> {
        let busy = || Error::Busy("a synced instance is running or syncing. Try again when it is done".into());
        // Before the check, as a claim looks at it after it was made.
        let leaving = self.storage_change.try_write().map_err(|_| busy())?;
        let marked = self.marked_running.lock().unwrap().clone();
        if is_storage_needed(&self.instance_activity.lock().unwrap(), &marked, Instant::now()) {
            return Err(busy());
        }
        Ok(leaving)
    }
}

/// Whether an instance syncs, or is `marked` as running in the storage and runs or is about to.
fn is_storage_needed(
    activities: &HashMap<String, InstanceActivity>,
    marked: &HashMap<String, Instant>,
    now: Instant,
) -> bool {
    activities.values().any(|activity| matches!(activity, InstanceActivity::Syncing))
        || marked.iter().any(|(id, since)| match activities.get(id) {
            Some(InstanceActivity::Preparing | InstanceActivity::Running { .. }) => true,
            // Between its sync and the launch itself.
            _ => now.saturating_duration_since(*since) < LAUNCH_BEGINS,
        })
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

/// Bring an instance and its copy in the cloud in step. The activity dock shows how
/// it ends, so only a sync that cannot begin is an error here. If both have changed,
/// nothing happens but returning the cloud's versions, until it is called again with
/// the user's choice in `keep`.
#[tauri::command]
pub async fn sync_instance(
    app: AppHandle,
    id: String,
    keep: Option<SyncChoice>,
    state: State<'_, AppState>,
) -> Result<Vec<CloudInstance>, Error> {
    let _activity = state.claim(&id, InstanceActivity::Syncing)?;
    let dir = state.instance_dir(&id)?;
    let name = read_json::<InstanceMeta>(instance_meta_file(&dir))?.name;
    let sync = InstanceSync { job: Job { app: &app, id: &id, name: &name, category: "" }, state: &state, dir: &dir };
    sync.job.step("Checking for changes");
    let outcome = async {
        let storage = state.storage_in_use()?;
        let cloud = CloudFolder::open(&storage).await?;
        sync.run(&cloud, keep.as_ref(), None).await
    }
    .await;
    sync.end(&outcome);
    Ok(match outcome {
        Ok(SyncOutcome::Conflict(cloud)) => cloud,
        _ => Vec::new(),
    })
}

/// Get an instance ready to launch: if it is synced, download what is newer in
/// the cloud. Returns what the user has to decide first, if anything, to be
/// called again with that among the `answers`.
#[tauri::command]
pub async fn prepare_launch(
    app: AppHandle,
    id: String,
    answers: LaunchAnswers,
    state: State<'_, AppState>,
) -> Result<Option<LaunchQuestion>, Error> {
    let dir = state.instance_dir(&id)?;
    if !answers.despite_others && let Some(marker) = running_elsewhere(&dir) {
        return Ok(Some(LaunchQuestion::RunningElsewhere(marker)));
    }
    let name = read_json::<InstanceMeta>(instance_meta_file(&dir))?.name;
    let sync = InstanceSync { job: Job { app: &app, id: &id, name: &name, category: "" }, state: &state, dir: &dir };
    let prepared = sync.prepare_launch(&answers).await;
    if let Ok(Some(_)) = prepared {
        return prepared;
    }
    // Not in place of the version that the user chose.
    if prepared.is_err() && matches!(answers.keep, Some(SyncChoice::Cloud(_))) {
        return prepared;
    }
    // Also after an error, as then what is here already is launched.
    match ask_about_pack(&dir, &answers)? {
        None => prepared,
        question => Ok(question),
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
            let marked = state.marked_running.lock().unwrap().contains_key(&id);
            return if marked { state.unmark_running(state.storage_in_use(), &[id]).await };
        }
        Err(e) => return warn!("cannot tell whether '{id}' is synced: {e}"),
    };
    // The game's process is gone, so nothing may try to stop it.
    state.instance_activity.lock().unwrap().insert(id.clone(), InstanceActivity::Syncing);
    // As the claim of any other sync, this does not begin while the storage is being changed.
    drop(state.storage_change.read().await);
    let name = read_json::<InstanceMeta>(instance_meta_file(&dir)).map_or_else(|_| id.clone(), |meta| meta.name);
    let sync = InstanceSync { job: Job { app: &app, id: &id, name: &name, category: "" }, state: &state, dir: &dir };
    sync.job.step("Checking for changes");
    let outcome = async {
        // The launch only warns if they could not be removed, but a sync would follow them.
        remove_new_links(&dir)?;
        let storage = state.storage_in_use()?;
        let launch_waits = async {
            tokio::time::sleep(CONNECT_TIMEOUT).await;
            state.launch_waits.notified().await;
        };
        let cloud = tokio::select! {
            cloud = CloudFolder::open(&storage) => cloud?,
            () = launch_waits => return Err(Error::Cloud("the storage did not answer in time.".into())),
        };
        sync.run(&cloud, None, None).await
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
        launch: Option<&LaunchAnswers>,
    ) -> Result<SyncOutcome, Error> {
        let launching = launch.is_some();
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
        if done && lacks_pack(self.dir, launch)? {
            reported.store(true, Ordering::Relaxed);
            if let Err(e) = self.restore_pack().await {
                outcome = Err(e);
            }
        }
        // After a sync that failed the mark stays: this computer may have something
        // that the others do not.
        if done {
            // Without its mods the launch is refused, or first asks the user.
            let launches = match launch {
                Some(answers) => {
                    !SyncState::load(self.dir)?.are_mods_missing() && ask_about_pack(self.dir, answers)?.is_none()
                }
                None => false,
            };
            let limit = if launching { LAUNCH_ANSWER_TIMEOUT } else { Duration::MAX };
            self.mark_running(cloud, launches, limit).await;
            // Only to show it, so no failure of the sync.
            match read_json(instance_meta_file(self.dir)) {
                Ok(InstanceMeta { id, played, .. }) => {
                    self.job.app.emit(EVT_PLAYED, PlayTime { instance_id: id, played }).ok();
                }
                Err(e) => warn!("cannot show the play time of '{}': {e}", self.job.name),
            }
        }
        if reported.load(Ordering::Relaxed) {
            self.end(&outcome);
        }
        outcome
    }

    /// Bring a synced instance up to date before its launch, or return what the user
    /// has to decide first.
    async fn prepare_launch(&self, answers: &LaunchAnswers) -> Result<Option<LaunchQuestion>, Error> {
        let Job { app, id, .. } = self.job;
        if !self.state.is_synced(self.dir)? {
            // Left by a sync before it was switched off.
            if lacks_pack(self.dir, Some(answers))? {
                let _activity = self.claim_after_sync().await?;
                if asks_about_last_game(self.dir, answers.game_ended).await? {
                    return Ok(Some(LaunchQuestion::MaybeRunning));
                }
                refuse_while_game_runs(self.dir, false).await?;
                let restored = self.restore_pack().await.map(|()| SyncOutcome::Downloaded);
                self.end(&restored);
                restored?;
            }
            return Ok(None);
        }
        let _activity = self.claim_after_sync().await?;
        if asks_about_last_game(self.dir, answers.game_ended).await? {
            return Ok(Some(LaunchQuestion::MaybeRunning));
        }
        emit_log(app, id, "Checking the cloud for a newer version...");
        let storage = self.state.storage_in_use()?;
        let check = async {
            let cloud = CloudFolder::open(&storage).await?;
            if answers.despite_others {
                return Ok((cloud, None));
            }
            let question = match last_elsewhere(cloud.uploading(id).await?) {
                Some(marker) => Some(LaunchQuestion::UploadingElsewhere(marker)),
                None => last_elsewhere(cloud.running(id).await?).map(LaunchQuestion::RunningElsewhere),
            };
            Ok((cloud, question))
        };
        // Without a connection the game must not wait for all the repeats.
        let (cloud, question) = answer_within(LAUNCH_ANSWER_TIMEOUT, check).await?;
        if question.is_some() {
            return Ok(question);
        }
        Ok(match self.run(&cloud, answers.keep.as_ref(), Some(answers)).await? {
            SyncOutcome::Conflict(cloud) => Some(LaunchQuestion::Conflict(cloud)),
            SyncOutcome::Removed => {
                emit_log(app, id, "Its copy in the cloud was deleted, so this instance is no longer synced.");
                None
            }
            _ => None,
        })
    }

    /// Claim the instance for a sync, once one that is under way is over, such as the
    /// upload after the last game.
    async fn claim_after_sync(&self) -> Result<ActivityGuard, Error> {
        let Job { app, id, .. } = self.job;
        let mut waiting = false;
        loop {
            let busy = match self.state.claim(id, InstanceActivity::Syncing) {
                Err(e @ Error::Busy(_)) => e,
                claimed => return claimed,
            };
            let ends_soon =
                matches!(self.state.instance_activity.lock().unwrap().get(id), None | Some(InstanceActivity::Syncing));
            if !ends_soon {
                return Err(busy);
            }
            if !waiting {
                waiting = true;
                emit_log(app, id, "Waiting for the current sync to finish...");
            }
            // shortcut: also wakes the sync of another instance, which then tries
            // again at its next one; name the instance if that turns out to matter.
            self.state.launch_waits.notify_waiters();
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    async fn mark_running(&self, cloud: &CloudFolder<'_>, runs: bool, limit: Duration) {
        let Job { id, name, .. } = self.job;
        let marked = &self.state.marked_running;
        // Before, as an upload whose answer is lost may still have arrived.
        if runs {
            marked.lock().unwrap().insert(id.to_string(), Instant::now());
        }
        match answer_within(limit, cloud.set_running(id, &crate::computer_name(), runs)).await {
            Ok(()) if !runs => { marked.lock().unwrap().remove(id); }
            Ok(()) => {}
            Err(e) => warn!("cannot tell other computers whether '{name}' runs here: {e}"),
        }
    }

    /// Download the modpack's version that a synced instance came with, or only its
    /// mods that did not arrive before. What is synced stays, and so do the instance's
    /// settings, which another computer may have changed since it installed that version.
    async fn restore_pack(&self) -> Result<(), Error> {
        let meta: InstanceMeta = read_json(instance_meta_file(self.dir))?;
        let state = SyncState::load(self.dir)?;
        let (synced, usual) = (state.synced_folders(), SyncState::usual_folders());
        let keep = Keep { all: &synced, present: &usual };
        let task = PackTask { job: self.job, dir: self.dir, keep, state: self.state };
        if state.pack() == PackState::Incomplete {
            // No failure of the sync: a launch asks about the mods that are still missing.
            if let Err(e) = mod_repo::retry_modpack(task, meta.origin).await {
                warn!("cannot download the missing mods of '{}': {e}", self.job.name);
            }
        } else {
            let restored = mod_repo::upgrade_modpack(task, meta.origin.clone()).await;
            write_json(instance_meta_file(self.dir), &meta)?;
            restored?;
        }
        // Synced mods come with the other computer's list, whose user knows of these.
        let is_whole = task.keeps_mods() || missing_mods(self.dir)?.is_empty();
        SyncState::set_pack(self.dir, if is_whole { PackState::Complete } else { PackState::Incomplete })
    }

    /// Show in the activity dock how a sync ended.
    fn end(&self, outcome: &Result<SyncOutcome, Error>) {
        match outcome {
            Ok(SyncOutcome::Conflict(_)) => self.job.fail(
                "It has changed here and on another computer. Its next launch or sync asks which version to keep.",
            ),
            Ok(SyncOutcome::Removed) => self.job.fail(
                "Its copy in the cloud was deleted, so it is no longer synced here. Its files on this computer stay.",
            ),
            Ok(outcome) => self.job.done(*outcome != SyncOutcome::Downloaded),
            Err(e) => self.job.fail(e),
        }
    }
}

/// Whether to download the modpack in `dir`, again if some of its mods did not
/// arrive, as the connection may have been lost. Not if the user plays without it.
fn lacks_pack(dir: &Path, launch: Option<&LaunchAnswers>) -> Result<bool, Error> {
    Ok(match SyncState::load(dir)?.pack() {
        PackState::Complete => false,
        PackState::Missing => !launch.is_some_and(|answers| answers.without_pack),
        PackState::Incomplete => !launch.is_some_and(|answers| answers.without_mods) && !missing_mods(dir)?.is_empty(),
    })
}

/// Ask about what the download of the modpack in `dir` could not bring, until it is
/// here or the user has chosen to play without it. Without any mods there is no
/// such choice: the launch is refused.
fn ask_about_pack(dir: &Path, answers: &LaunchAnswers) -> Result<Option<LaunchQuestion>, Error> {
    let state = SyncState::load(dir)?;
    match state.pack() {
        PackState::Complete => return Ok(None),
        PackState::Missing => {
            let asks = !state.are_mods_missing() && !answers.without_pack;
            return Ok(asks.then_some(LaunchQuestion::PackMissing));
        }
        PackState::Incomplete => {}
    }
    let missing = missing_mods(dir)?;
    if !answers.without_mods && !missing.is_empty() {
        return Ok(Some(LaunchQuestion::ModsMissing(missing)));
    }
    SyncState::set_pack(dir, PackState::Complete)?;
    Ok(None)
}

/// The instances in the cloud, for the Library. Empty while there is no storage.
#[tauri::command]
pub async fn get_cloud_library(state: State<'_, AppState>) -> Result<CloudLibrary, Error> {
    if !state.is_connected() {
        return Ok(CloudLibrary::default());
    }
    let storage = state.storage_in_use()?;
    let cloud = CloudFolder::open(&storage).await?;
    let in_cloud = cloud.repair().await?.instances;
    let (install_dir, sync_all) = {
        let settings = state.settings.read().unwrap();
        (settings.instance_install_dir.clone(), settings.sync_all)
    };
    cloud_library(Path::new(&install_dir), sync_all, cloud.id(), in_cloud)
}

/// Compare the instances under `root` with those in the cloud with the ID `cloud`.
fn cloud_library(
    root: &Path,
    sync_all: bool,
    cloud: &str,
    mut in_cloud: Vec<CloudInstance>,
) -> Result<CloudLibrary, Error> {
    let mut synced = Vec::new();
    for entry in std::fs::read_dir(root)?.flatten() {
        let dir = entry.path();
        // Not an instance, or one the library reports as unreadable.
        let Ok(meta) = read_json::<InstanceMeta>(instance_meta_file(&dir)) else { continue };
        let Some(index) = in_cloud.iter().position(|cloud| cloud.id == meta.id) else { continue };
        let there = in_cloud.remove(index);
        let state = SyncState::load(&dir)?;
        if state.is_enabled(sync_all) {
            synced.push(SyncedInstance { id: meta.id, newer: state.is_behind(cloud, &there) });
        }
    }
    Ok(CloudLibrary { available: in_cloud, synced })
}

/// Download an instance that this computer does not have. One from a modpack is first
/// installed from its site, and then gets what the cloud holds. If only the modpack
/// fails, its next launch tries that again. If the cloud's part fails, nothing stays here.
#[tauri::command]
pub async fn download_cloud_instance(
    app: AppHandle,
    instance: CloudInstance,
    state: State<'_, AppState>,
) -> Result<(), Error> {
    let CloudInstance { id, name, .. } = instance;
    let _activity = state.claim(&id, InstanceActivity::Syncing)?;
    let job = Job { app: &app, id: &id, name: &name, category: "" };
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
        let storage = state.storage_in_use()?;
        let cloud = CloudFolder::open(&storage).await?;
        let new_dir = || create_instance_dir(&install_dir, &free_name(Path::new(&install_dir), &name));
        let mut dir = new_dir()?;
        let report = |step: &str| job.step(step);
        let transfer = Transfer { cloud: &cloud, dir: dir.path(), report: &report };
        let (mut manifest, InstanceMeta { category, origin, .. }) = transfer.find_new(&id).await?;
        let job = Job { category: &category, ..job };
        let report = |step: &str| job.step(step);
        let mut pack = PackState::Complete;
        if origin.is_managed() {
            // What the cloud holds comes over it below, so that is not downloaded twice.
            let task = PackTask { job, dir: dir.path(), keep: Keep { all: &manifest.instance.folders, present: &[] }, state: &state };
            if let Err(e) = mod_repo::install_modpack_into(task, category.clone(), origin.clone()).await {
                warn!("cannot install the modpack of '{name}', so its launch tries it again: {e}");
                pack = PackState::Missing;
                // The next try must not take what this one has written for the user's.
                drop(dir);
                dir = new_dir()?;
            } else if !task.keeps_mods() && !missing_mods(dir.path())?.is_empty() {
                pack = PackState::Incomplete;
            }
            // That can take long, and the cloud only keeps the last two revisions.
            let transfer = Transfer { cloud: &cloud, dir: dir.path(), report: &report };
            let (newest, meta) = transfer.find_new(&id).await?;
            if newest.instance.folders != manifest.instance.folders || meta.origin != origin {
                pack = PackState::Missing;
                // As above: that version's files would count as the user's.
                drop(dir);
                dir = new_dir()?;
            }
            manifest = newest;
        }
        let own = InstanceMeta { id: id.clone(), ram_mb, origin, ..Default::default() };
        let transfer = Transfer { cloud: &cloud, dir: dir.path(), report: &report };
        transfer.download_new(&manifest, own, pack).await?;
        dir.finish();
        Ok(())
    }
    .await;
    job.end(&downloaded);
    downloaded
}

/// Delete an instance's copy in the cloud for good. What is on this computer stays,
/// but is no longer synced. The other computers stop at their next sync.
#[tauri::command]
pub async fn delete_cloud_instance(id: String, state: State<'_, AppState>) -> Result<(), Error> {
    let _activity = state.claim(&id, InstanceActivity::Syncing)?;
    let dir = match state.instance_dir(&id) {
        Ok(dir) => Some(dir),
        Err(Error::NotExists(_)) => None,
        Err(e) => return Err(e),
    };
    let storage = state.storage_in_use()?;
    CloudFolder::open(&storage).await?.delete_instance(&id, &crate::computer_name()).await?;
    dir.map_or(Ok(()), |dir| SyncState::stop_in(&dir))
}

/// `name`, or with a number if another instance's folder has it already. One that
/// is not a plain name is not looked up, and `create_instance_dir` refuses it.
pub fn free_name(root: &Path, name: &str) -> String {
    let is_free = |name: &String| {
        let folder = name.trim().to_lowercase();
        !is_bare_file_name(&folder) || !root.join(folder).exists()
    };
    std::iter::once(name.to_string())
        .chain((2..).map(|n| format!("{} ({n})", name.trim())))
        .find(is_free)
        .expect("the numbers do not end")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Stop;
    use crate::commands::instance::modlist_file;
    use yaminabe_launcher_shared::datamodels::{DownloadSource, ModListEntry, ModState, ProjectFileTarget};

    #[test]
    fn missing_mods_are_asked_about_until_added_or_done_without() {
        let dir = std::env::temp_dir().join(format!("yaminabe-missing-mods-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let list = |state| {
            let entry = ModListEntry {
                file_name: "a.jar".into(),
                project_name: "Mod A".into(),
                icon_url: None,
                sha1: String::new(),
                source: DownloadSource::Manual,
                target: ProjectFileTarget::Mod,
                size: 0,
                state,
                disabled_when_linked: false,
            };
            write_json(modlist_file(&dir), &[entry]).unwrap();
        };
        let ask = |without_mods| {
            let answers = LaunchAnswers { without_mods, ..Default::default() };
            let question = ask_about_pack(&dir, &answers).unwrap();
            assert_eq!(lacks_pack(&dir, Some(&answers)).unwrap(), question.is_some(), "downloaded again before it asks");
            question
        };
        let question = Some(LaunchQuestion::ModsMissing(vec!["Mod A".into()]));
        list(ModState::DownloadFailed);
        assert_eq!(ask(false), None, "not a download of the sync");

        SyncState::set_pack(&dir, PackState::Incomplete).unwrap();
        assert_eq!([ask(false), ask(false)], [question.clone(), question.clone()]);
        assert_eq!([ask(true), ask(false)], [None, None], "the choice is kept");

        SyncState::set_pack(&dir, PackState::Incomplete).unwrap();
        assert_eq!(ask(false), question, "asked again for the next version");
        list(ModState::Enabled);
        assert_eq!(ask(false), None);

        // Only with the mods synced can the rest be done without.
        SyncState::set_pack(&dir, PackState::Missing).unwrap();
        let without_pack = LaunchAnswers { without_pack: true, ..Default::default() };
        assert_eq!(ask_about_pack(&dir, &LaunchAnswers::default()).unwrap(), None, "refused at the launch");
        SyncState::save_settings(&dir, None, Some(vec!["mods".into()])).unwrap();
        assert_eq!(ask(false), Some(LaunchQuestion::PackMissing));
        assert_eq!(ask_about_pack(&dir, &without_pack).unwrap(), None);
        assert_eq!(ask(false), Some(LaunchQuestion::PackMissing), "asked until it is here");
        std::fs::remove_dir_all(&dir).unwrap();
    }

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
        let library = cloud_library(&root, false, "here", vec![cloud("1"), cloud("2"), cloud("3")]).unwrap();
        assert_eq!(library.available, [cloud("3")]);
        assert_eq!(library.synced, [SyncedInstance { id: "1".into(), newer: true }]);

        assert_eq!(free_name(&root, "Pack"), "Pack (2)");
        assert_eq!(free_name(&root, "Other"), "Other");
        assert_eq!(free_name(&root, "../"), "../");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_storage_is_kept_while_a_synced_instance_is_busy() {
        let (since, later) = (Instant::now(), Instant::now() + LAUNCH_BEGINS);
        let marks = |marked: &[&str]| marked.iter().map(|id| (id.to_string(), since)).collect();
        let needed = |activity, marked: &[&str]| {
            is_storage_needed(&HashMap::from([("1".into(), activity)]), &marks(marked), later)
        };
        let running = || InstanceActivity::Running { pid: 1, stop: Stop::No };
        assert!(needed(running(), &["1"]));
        assert!(needed(InstanceActivity::Preparing, &["1"]));
        assert!(needed(InstanceActivity::Syncing, &[]));
        // Not synced, or the mark is of a game that has ended.
        assert!(!needed(running(), &["2"]));
        assert!(!needed(InstanceActivity::Modifying, &["1"]));
        // Its launch is about to begin.
        assert!(is_storage_needed(&HashMap::new(), &marks(&["1"]), since));
        assert!(!is_storage_needed(&HashMap::new(), &marks(&["1"]), later));
    }
}
