mod archive;
mod auth;
mod cloud;
mod commands;
mod http_utils;
mod install_task;
mod job;
mod json;
mod maven;
mod mod_repo;
mod sandbox;
mod yaminabe;

use crate::auth::{AccountStore, load_account_store};
use crate::commands::auth::{
    cancel_microsoft_login, check_account_session, get_accounts, get_selected_account,
    remove_account, set_selected_account, start_microsoft_login,
};
use crate::commands::bookmark::{add_bookmark, get_bookmarks, load_bookmarks, remove_bookmark};
use crate::commands::cloud::{
    cancel_google_drive_sign_in, check_storage, connect_google_drive, delete_cloud_instance, download_cloud_instance,
    get_cloud_library, get_sync_settings, get_sync_storages, is_cloud_connected, prepare_launch, remove_storage,
    save_sync_settings, set_sync_all, set_sync_excluded, set_up_sync_folder, set_up_webdav, sync_instance, use_storage,
};
use crate::commands::instance::{
    create_instance, delete_instance, find_instance_dir, get_instance_icon, get_instances, list_instance_mods,
    is_sandbox_supported, pick_instance_icon, save_instance_settings, save_sandbox_settings, set_sandbox_all,
    toggle_state_instance_mod,
};
use crate::commands::java::{detect_java_installs, get_java_installs};
use crate::commands::launch::{kill_instance, launch_instance};
use crate::commands::minecraft::{
    VersionManifest, get_minecraft_versions, get_modloader_versions, minecraft_versions,
};
use crate::commands::modfile::{
    download_mods, get_modpack_description, get_pack_backup, get_popular_modpacks, install_modpack, install_modpack_from_file,
    link_mods, list_project_files, open_project_page, read_modpack_file,
    search_projects, swap_pack_backup, upgrade_modpack,
};
use crate::commands::settings::{
    get_instance_subfolders, get_settings, open_instance_subfolder, pick_folder, pick_mod_files, pick_modpack_file,
    save_settings,
};
use crate::commands::statistics::{delete_play_sessions, get_play_sessions, set_record_statistics};
use crate::commands::update::{
    PendingUpdate, check_for_update, checks_updates_on_launch, install_update,
};
use crate::commands::window::{close_splashscreen, on_window_event, show_running_launcher, watch_splashscreen};
use crate::commands::yaminabe::{
    get_room, join_room, leave_room, open_room, retry_room, reveal_mods, set_room_mods, set_room_recipe, start_room,
};
use log::warn;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use tauri::Manager;
use yaminabe_launcher_shared::datamodels::{AppSettings, JavaInstall, ModProjectInfo};
use yaminabe_launcher_shared::error::{Error, InitializationError};

/// Whether the user has stopped a game.
#[derive(Clone, Copy, PartialEq)]
pub enum Stop {
    No,
    /// Asked for at this time, and not known to have worked.
    Asked(std::time::Instant),
    Worked,
}

/// What an instance id is currently busy with. Its presence in
/// [`AppState::instance_activity`] makes launching, a second launch,
/// deletion, and content modification mutually exclusive.
pub enum InstanceActivity {
    /// A launch is in flight but its process hasn't spawned yet.
    Preparing,
    /// A launch's process is running with this OS PID.
    Running { pid: u32, stop: Stop },
    /// A delete is removing the instance directory.
    Deleting,
    /// A partial edit — a manual mod add or remove (the Mods tab stays usable).
    Modifying,
    /// A whole-instance rewrite — a modpack upgrade or mod-loader version
    /// change. The UI sends the user back to the library and tracks progress in
    /// the activity dock while this is in flight.
    Upgrading,
    /// A sync with the cloud, which may replace the instance's folders.
    Syncing,
}

/// Map of instance id → its in-flight exclusive activity.
pub type InstanceActivityMap = Arc<Mutex<HashMap<String, InstanceActivity>>>;

/// RAII claim on an instance id's activity slot. [`ActivityGuard::claim`] inserts
/// it under the lock (failing if already busy) and the guard frees it on drop,
/// covering every exit path out of guarded commands (success, `?`, early return).
pub struct ActivityGuard {
    map: InstanceActivityMap,
    id: String,
}

impl ActivityGuard {
    /// Atomically claim `id` for `activity` if it isn't already occupied.
    /// Returns `None` — leaving the map untouched — when the id is already busy.
    pub fn claim(map: &InstanceActivityMap, id: &str, activity: InstanceActivity) -> Option<Self> {
        let mut guarded = map.lock().unwrap();
        if guarded.contains_key(id) {
            return None;
        }
        guarded.insert(id.to_string(), activity);
        Some(Self {
            map: map.clone(),
            id: id.to_string(),
        })
    }
}

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        self.map.lock().unwrap().remove(&self.id);
    }
}

pub struct AppState {
    pub settings: RwLock<AppSettings>,
    pub http_client: reqwest::Client,
    pub mc_versions: OnceLock<VersionManifest>,
    pub java_installs: Mutex<Vec<JavaInstall>>,
    /// In-flight exclusive activity per instance id. Launch, delete, upgrade,
    /// and manual mod-edit commands claim a slot via `ActivityGuard` under this
    /// lock, so they are mutually exclusive; `kill_instance` reads the
    /// `Running` PID.
    pub instance_activity: InstanceActivityMap,
    /// Persisted Microsoft accounts plus the currently selected UUID. Backed
    /// by `accounts.json`.
    pub account_store: Mutex<AccountStore>,
    /// Cooperative cancel flag for an in-flight `start_microsoft_login` poll
    /// loop. `cancel_microsoft_login` flips it to `true` to abort cleanly.
    pub ms_login_cancel: Arc<AtomicBool>,
    /// Wakes a Google Drive sign-in that waits for the browser, to cancel it.
    pub google_sign_in_cancel: tokio::sync::Notify,
    /// Woken again and again while a launch waits for a sync to end.
    pub launch_waits: tokio::sync::Notify,
    /// The instances that the cloud says run on this computer, to take that
    /// back also if their sync is switched off meanwhile, and since when.
    pub marked_running: Mutex<HashMap<String, std::time::Instant>>,
    /// Write-locked while the storage is being left. No sync or launch can begin then.
    pub storage_change: tokio::sync::RwLock<()>,
    /// Bookmarked modpacks, newest first. Backed by `bookmarks.json`.
    pub bookmarks: Mutex<Vec<ModProjectInfo>>,
    /// The yaminabe room that this launcher is in.
    pub room: Mutex<Option<Arc<yaminabe::Room>>>,
    /// Held while a room is being opened or joined.
    pub entering_room: tokio::sync::Mutex<()>,
    /// Tells that the settings were reset, once the main window is there.
    pub reset_notice: Mutex<Option<String>>,
}

impl AppState {
    /// The folder that holds the instances.
    pub fn install_dir(&self) -> String {
        self.settings.read().unwrap().instance_install_dir.clone()
    }

    /// The folder of the instance `id`.
    pub fn instance_dir(&self, id: &str) -> Result<PathBuf, Error> {
        find_instance_dir(Path::new(&self.install_dir()), id)
    }

    pub fn curseforge_api_key(&self) -> String {
        self.settings.read().unwrap().curseforge_api_key.clone()
    }

    /// Claim the instance `id` for `activity`, or fail while it is busy.
    pub fn claim(&self, id: &str, activity: InstanceActivity) -> Result<ActivityGuard, Error> {
        let claimed = self.claim_unchecked(id, activity)?;
        // Left there if the launcher ended together with a sandboxed game.
        if let Ok(dir) = self.instance_dir(id) {
            sandbox::remove_new_links(&dir)?;
        }
        Ok(claimed)
    }

    /// As [`Self::claim`], but whatever a sandboxed game left there, for deleting it.
    pub fn claim_unchecked(&self, id: &str, activity: InstanceActivity) -> Result<ActivityGuard, Error> {
        let uses_storage = matches!(activity, InstanceActivity::Syncing | InstanceActivity::Preparing);
        let claimed = ActivityGuard::claim(&self.instance_activity, id, activity)
            .ok_or_else(|| Error::Busy(format!("instance '{id}' is already busy")))?;
        // Only now, as a change that begins later sees the claim.
        if uses_storage && self.storage_change.try_read().is_err() {
            return Err(Error::Busy("the storage of Cloud Sync is being changed. Try again in a moment".into()));
        }
        Ok(claimed)
    }
}

static TEMP_DIR: OnceLock<PathBuf> = OnceLock::new();
static SETTINGS_PATH: OnceLock<PathBuf> = OnceLock::new();
static ACCOUNTS_PATH: OnceLock<PathBuf> = OnceLock::new();
static BOOKMARKS_PATH: OnceLock<PathBuf> = OnceLock::new();
static PLAY_SESSIONS_PATH: OnceLock<PathBuf> = OnceLock::new();
static COMPUTER_ID: OnceLock<String> = OnceLock::new();
static BIN_DIR: OnceLock<PathBuf> = OnceLock::new();
static VERSIONS_DIR: OnceLock<PathBuf> = OnceLock::new();
static ASSETS_DIR: OnceLock<PathBuf> = OnceLock::new();
static LIBRARIES_DIR: OnceLock<PathBuf> = OnceLock::new();
static RUNTIMES_DIR: OnceLock<PathBuf> = OnceLock::new();
static CACHES_DIR: OnceLock<PathBuf> = OnceLock::new();
static LOGS_DIR: OnceLock<PathBuf> = OnceLock::new();

/// The settings in `path`, and whether they had to be reset. A first start has none yet.
/// Unreadable ones are kept in a backup named by the time, so no save or later bad
/// start replaces it. They may have sandboxed all instances, so the new ones do, even
/// if the sandbox cannot be set up right now.
fn load_settings(path: &Path) -> (AppSettings, bool) {
    // Settings that another program has open for a moment are not damaged.
    let error = match json::retry_while_open(|| std::fs::read(path)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (AppSettings::default(), false),
        read => match read.map_err(Error::from).and_then(|bytes| Ok(serde_json::from_slice(&bytes)?)) {
            Ok(settings) => return (settings, false),
            Err(e) => e,
        },
    };
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    let backup = path.with_extension(format!("json.{secs}.bak"));
    warn!("cannot read the settings in {}, keeping them in {}: {error}", path.display(), backup.display());
    let settings = AppSettings { sandbox_all: cfg!(windows), has_google_sign_in: None, ..AppSettings::default() };
    // Replaced in one step, as a start without a file would pass for the first one.
    // A link needs no read access, which may be what failed. Not every drive has links.
    // shortcut: a file this user has no rights on at all gets no backup, do more once someone meets it.
    let kept = std::fs::hard_link(path, &backup).or_else(|_| std::fs::copy(path, &backup).map(|_| ()))
        .or_else(|_| std::fs::rename(path, &backup));
    if let Err(e) = kept.map_err(Error::from).and_then(|()| json::write_json(path, &settings)) {
        warn!("cannot replace the unreadable settings: {e}");
        if !path.exists() && let Err(e) = std::fs::rename(&backup, path) {
            warn!("cannot put the unreadable settings back: {e}");
        }
    }
    (settings, true)
}

fn settings_path() -> &'static PathBuf {
    SETTINGS_PATH.get().unwrap()
}
pub fn accounts_path() -> &'static PathBuf {
    ACCOUNTS_PATH.get().unwrap()
}

/// Point `accounts_path` at a temporary file for tests, removed when the
/// returned guard drops, even if the test fails. Every test in a run that
/// saves accounts shares it, so none may rely on what it holds.
#[cfg(test)]
pub(crate) fn test_accounts_path() -> TestAccountsFile {
    TestAccountsFile(ACCOUNTS_PATH.get_or_init(|| {
        std::env::temp_dir().join(format!("yaminabe-accounts-test-{}.json", std::process::id()))
    }))
}

#[cfg(test)]
pub(crate) struct TestAccountsFile(&'static PathBuf);

#[cfg(test)]
impl Drop for TestAccountsFile {
    fn drop(&mut self) {
        std::fs::remove_file(self.0).ok();
    }
}

pub fn bookmarks_path() -> &'static PathBuf {
    BOOKMARKS_PATH.get().unwrap()
}
pub fn play_sessions_path() -> &'static PathBuf {
    PLAY_SESSIONS_PATH.get().unwrap()
}
pub fn temp_dir() -> &'static PathBuf {
    TEMP_DIR.get().unwrap()
}
pub fn bin_dir() -> &'static PathBuf {
    BIN_DIR.get().unwrap()
}
pub fn versions_dir() -> &'static PathBuf {
    VERSIONS_DIR.get().unwrap()
}
pub fn assets_dir() -> &'static PathBuf {
    ASSETS_DIR.get().unwrap()
}
pub fn libraries_dir() -> &'static PathBuf {
    LIBRARIES_DIR.get().unwrap()
}
pub fn runtimes_dir() -> &'static PathBuf {
    RUNTIMES_DIR.get().unwrap()
}
/// Responses cached under `.yaminabe/caches` to spare a round-trip and to keep
/// working offline. Everything here is disposable — deleting it costs a refetch.
pub fn caches_dir() -> &'static PathBuf {
    CACHES_DIR.get().unwrap()
}
/// This computer's name, which tells apart the computers that share an Instance
/// Root through a synced folder. Empty where the system does not say.
pub fn computer_name() -> String {
    // shortcut: macOS sets neither, so there every computer reads as this one;
    // ask the system (gethostname) once macOS is released.
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .map(|name| name.trim().to_string())
        .unwrap_or_default()
}

/// Tells this computer's play time from that of the others, of which one may have the same
/// name. Empty only in tests.
pub fn computer_id() -> &'static str {
    COMPUTER_ID.get().map(String::as_str).unwrap_or_default()
}

/// The ID in `file`, or a new one. One that cannot be read or saved only counts until the
/// launcher quits. What was played under it still adds up.
fn load_computer_id(file: &Path) -> Result<String, Error> {
    let saved = json::retry_while_open(|| std::fs::read_to_string(file));
    if let Ok(id) = &saved && id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(id.clone());
    }
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(std::io::Error::other)?;
    let id = format!("{:032x}", u128::from_le_bytes(random));
    let saved = match saved {
        Err(e) if !matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData) => Err(e.into()),
        _ => json::write_file(file, id.as_bytes()),
    };
    if let Err(e) = saved {
        warn!("cannot keep this computer's ID in {}: {e}", file.display());
    }
    Ok(id)
}

/// The launcher's own log, under `.yaminabe/logs` beside the rest of its data.
pub fn logs_dir() -> &'static PathBuf {
    LOGS_DIR.get().unwrap()
}
/// `line` with what a log viewer may show as the start of another line, or in another
/// order, escaped. Names and output in it can be a mod's choice.
fn on_one_line(line: &str) -> String {
    line.chars().fold(String::with_capacity(line.len()), |mut text, c| {
        match c {
            '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => text.extend(c.escape_default()),
            c if c.is_control() => text.extend(c.escape_default()),
            c => text.push(c),
        }
        text
    })
}

/// The launcher's logger. Stdout serves development; a release build has no
/// console, so with `to_file` the same lines also go to a file in [`logs_dir`].
fn log_plugin<R: tauri::Runtime>(to_file: bool) -> tauri::plugin::TauriPlugin<R> {
    let target = |kind| tauri_plugin_log::Target::new(kind)
        .format(|out, line, _| out.finish(format_args!("{}", on_one_line(&line.to_string()))));
    let builder = tauri_plugin_log::Builder::new()
        // Filter out Trace; the builder's default is LevelFilter::Trace,
        // which surfaces every hyper/h2/reqwest trace call on stdout.
        .level(log::LevelFilter::Debug)
        .target(target(tauri_plugin_log::TargetKind::Stdout));
    if !to_file {
        return builder.build();
    }
    builder
        .target(target(tauri_plugin_log::TargetKind::Folder { path: logs_dir().clone(), file_name: None }))
        // The plugin's 40 KB default would not hold one modpack install.
        .max_file_size(5_000_000)
        .rotation_strategy(tauri_plugin_log::RotationStrategy::KeepSome(2))
        .build()
}

fn init_dirs(app: &tauri::App) -> Result<(), InitializationError> {
    fn path_err(e: tauri::Error) -> InitializationError {
        InitializationError::PathResolution(e.to_string())
    }
    let app_dir = app
        .path()
        .local_data_dir()
        .map_err(path_err)?
        .join(".yaminabe");
    let bin_dir = app_dir.join("bin");
    TEMP_DIR.set(app.path().temp_dir().map_err(path_err)?)?;
    VERSIONS_DIR.set(bin_dir.join("versions"))?;
    LIBRARIES_DIR.set(bin_dir.join("libraries"))?;
    ASSETS_DIR.set(bin_dir.join("assets"))?;
    RUNTIMES_DIR.set(bin_dir.join("runtimes"))?;
    CACHES_DIR.set(app_dir.join("caches"))?;
    LOGS_DIR.set(app_dir.join("logs"))?;
    BIN_DIR.set(bin_dir)?;
    SETTINGS_PATH.set(app_dir.join("settings.json"))?;
    ACCOUNTS_PATH.set(app_dir.join("accounts.json"))?;
    BOOKMARKS_PATH.set(app_dir.join("bookmarks.json"))?;
    PLAY_SESSIONS_PATH.set(app_dir.join("play_sessions.json"))?;
    for p in [
        versions_dir(),
        libraries_dir(),
        assets_dir(),
        runtimes_dir(),
        caches_dir(),
    ] {
        std::fs::create_dir_all(p)?;
    }
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // First, so that a second launcher quits before it touches any file.
        .plugin(tauri_plugin_single_instance::init(|app, _, _| show_running_launcher(app)))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(PendingUpdate::default())
        .setup(|app| {
            init_dirs(app)?;
            // Registered here rather than on the builder: the log's folder is
            // under `.yaminabe`, which only resolves once the app's paths do.
            if let Err(e) = app.handle().plugin(log_plugin(true)) {
                // A log file that cannot be opened, as in a folder the user may
                // not write to, costs the file, not the launcher.
                app.handle().plugin(log_plugin(false))?;
                warn!("cannot write the log file in {}: {e}", logs_dir().display());
            }

            // With the name, as the file may have been copied along to another computer.
            let id = load_computer_id(&settings_path().with_file_name("computer_id"))?;
            COMPUTER_ID.set(format!("{}-{id}", computer_name()))?;

            // Register the OS-native credential store as the keyring default
            // (DPAPI on Windows, Keychain on macOS, keyutils on Linux). A
            // failure is non-fatal: account secrets simply won't persist and
            // the login flow will surface a clear error next time it's used.
            #[cfg(target_os = "windows")]
            let native_store = windows_native_keyring_store::Store::new();

            // Matches the dependency's own cfg in Cargo.toml — gating this on
            // linux alone leaves other unixes with the crate pulled in and
            // `native_store` unbound.
            #[cfg(all(unix, not(target_os = "macos")))]
            let native_store = dbus_secret_service_keyring_store::Store::new();

            #[cfg(target_os = "macos")]
            let native_store = apple_native_keyring_store::Store::new();

            match native_store {
                Ok(store) => keyring_core::set_default_store(store),
                Err(e) => warn!("failed to register native keyring store: {e}")
            }

            let (mut settings, were_reset) = load_settings(settings_path());
            let reset_notice = were_reset.then(|| {
                let mut text = "The launcher could not read its settings, so all of them are back to their defaults.".to_string();
                if settings.sandbox_all {
                    text.push_str(" To be safe, \"Sandbox all instances\" is now on. You can switch it off in the settings.");
                }
                text
            });
            if settings.instance_install_dir.is_empty() {
                settings.instance_install_dir = app.path().local_data_dir()?.join(".yaminabe").join("instances")
                    .to_string_lossy()
                    .into_owned();
            }

            let java_installs = detect_java_installs();

            // Loads the accounts list, migrating any pre-keyring token fields
            // out of accounts.json into the OS keyring on the way through.
            let account_store: AccountStore = load_account_store();

            // Without these a stalled connection hangs an install or launch for
            // good. The read timeout limits each wait for data, not a download.
            let http_client = reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(20))
                .read_timeout(std::time::Duration::from_secs(60))
                .build()?;

            app.manage(AppState {
                settings: RwLock::new(settings),
                http_client,
                mc_versions: OnceLock::new(),
                java_installs: Mutex::new(java_installs),
                instance_activity: Arc::new(Mutex::new(HashMap::new())),
                account_store: Mutex::new(account_store),
                ms_login_cancel: Arc::new(AtomicBool::new(false)),
                google_sign_in_cancel: tokio::sync::Notify::new(),
                launch_waits: tokio::sync::Notify::new(),
            marked_running: Mutex::default(),
            storage_change: tokio::sync::RwLock::default(),
            room: Mutex::default(),
            entering_room: tokio::sync::Mutex::default(),
                bookmarks: Mutex::new(load_bookmarks()),
                reset_notice: Mutex::new(reset_notice),
            });

            let handle = app.app_handle().clone();
            tauri::async_runtime::spawn(async move {
                let state = handle.state::<AppState>();
                if let Err(e) = minecraft_versions(&state).await {
                    warn!("failed to fetch Minecraft version manifest: {e}");
                }
            });
            watch_splashscreen(app.handle().clone());

            Ok(())
        })
        .on_window_event(on_window_event)
        .invoke_handler(tauri::generate_handler![
            get_settings,
            save_settings,
            pick_folder,
            get_instance_subfolders,
            get_instance_icon,
            pick_instance_icon,
            open_instance_subfolder,
            launch_instance,
            kill_instance,
            search_projects,
            list_project_files,
            install_modpack,
            upgrade_modpack,
            get_pack_backup,
            swap_pack_backup,
            list_instance_mods,
            toggle_state_instance_mod,
            download_mods,
            link_mods,
            get_popular_modpacks,
            read_modpack_file,
            install_modpack_from_file,
            pick_modpack_file,
            open_project_page,
            get_modpack_description,
            pick_mod_files,
            create_instance,
            get_instances,
            save_instance_settings,
            is_sandbox_supported,
            save_sandbox_settings,
            set_sandbox_all,
            delete_instance,
            get_minecraft_versions,
            get_modloader_versions,
            get_java_installs,
            start_microsoft_login,
            cancel_microsoft_login,
            get_accounts,
            get_selected_account,
            set_selected_account,
            remove_account,
            check_account_session,
            get_sync_storages,
            connect_google_drive,
            cancel_google_drive_sign_in,
            set_up_sync_folder,
            set_up_webdav,
            use_storage,
            remove_storage,
            check_storage,
            is_cloud_connected,
            delete_cloud_instance,
            open_room,
            join_room,
            get_room,
            leave_room,
            retry_room,
            set_room_mods,
            set_room_recipe,
            start_room,
            reveal_mods,
            get_sync_settings,
            save_sync_settings,
            prepare_launch,
            set_sync_excluded,
            set_sync_all,
            sync_instance,
            get_cloud_library,
            download_cloud_instance,
            checks_updates_on_launch,
            check_for_update,
            install_update,
            get_bookmarks,
            add_bookmark,
            remove_bookmark,
            set_record_statistics,
            get_play_sessions,
            delete_play_sessions,
            close_splashscreen,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::{load_computer_id, load_settings, on_one_line, AppSettings};

    #[test]
    fn a_computer_keeps_its_id() {
        let file = std::env::temp_dir().join(format!("yaminabe-computer-id-{}", std::process::id()));
        std::fs::remove_file(&file).ok();
        let id = load_computer_id(&file).unwrap();
        assert_eq!((id.len(), &load_computer_id(&file).unwrap()), (32, &id));
        std::fs::write(&file, "../cut off").unwrap();
        let new = load_computer_id(&file).unwrap();
        assert_ne!(new, id);
        assert_eq!(load_computer_id(&file).unwrap(), new);
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn damaged_settings_are_kept_aside_and_do_not_drop_the_sandbox() {
        let dir = std::env::temp_dir().join(format!("yaminabe-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");
        let (first, were_reset) = load_settings(&file);
        assert!(!first.sandbox_all && !were_reset, "a first start");
        assert_eq!(first.has_google_sign_in, Some(false));

        std::fs::write(&file, r#"{"sandboxAll":tr"#).unwrap();
        let (settings, were_reset) = load_settings(&file);
        assert!(were_reset && settings.sandbox_all == cfg!(windows));
        assert_eq!(settings.has_google_sign_in, None, "the user may have signed in");
        let (next, were_reset) = load_settings(&file);
        assert!(!were_reset && next.sandbox_all == settings.sandbox_all, "the next start");
        let is_backup = |name: &str| name.starts_with("settings.json.") && name.ends_with(".bak");
        assert!(std::fs::read_dir(&dir).unwrap().any(|entry| is_backup(&entry.unwrap().file_name().to_string_lossy())));

        // As up to 2.3.1, where it was not noted.
        std::fs::write(&file, r#"{"curseforgeApiKey":"","jvmArgs":"","memoryMb":4096}"#).unwrap();
        let (old, were_reset) = load_settings(&file);
        assert!(!were_reset && old.has_google_sign_in.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn settings_that_another_program_has_open_for_a_moment_are_not_reset() {
        use std::os::windows::fs::OpenOptionsExt;
        let file = std::env::temp_dir().join(format!("yaminabe-settings-open-{}.json", std::process::id()));
        // As up to 2.2.4, where the JVM arguments were empty at first.
        let old = AppSettings { jvm_args: " ".into(), ..AppSettings::default() };
        crate::json::write_json(&file, &old).unwrap();
        assert_eq!(load_settings(&file), (AppSettings::default(), false));

        let saved = AppSettings { sandbox_all: true, ..AppSettings::default() };
        crate::json::write_json(&file, &saved).unwrap();
        let held = std::fs::File::options().read(true).share_mode(0).open(&file).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            drop(held);
        });
        let (settings, were_reset) = load_settings(&file);
        release.join().unwrap();
        std::fs::remove_file(&file).unwrap();
        assert!(!were_reset && settings.sandbox_all);
    }

    /// The file allows no reading, only to be replaced.
    #[cfg(windows)]
    #[test]
    fn settings_that_cannot_be_read_from_disk_are_kept_aside() {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_DELETE: u32 = 4;
        let dir = std::env::temp_dir().join(format!("yaminabe-settings-locked-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");
        std::fs::write(&file, "old").unwrap();
        let held = std::fs::File::options().read(true).share_mode(SHARE_DELETE).open(&file).unwrap();
        let (settings, were_reset) = load_settings(&file);
        assert!(were_reset && settings.sandbox_all);
        drop(held);
        let kept = std::fs::read_dir(&dir).unwrap().map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|ext| ext == "bak"));
        assert_eq!(std::fs::read_to_string(kept.expect("a backup")).unwrap(), "old");
        let (next, were_reset) = load_settings(&file);
        assert!(!were_reset && next.sandbox_all, "the next start");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The permissions allow neither a link nor a copy, only another name. An administrator
    /// with special rights, as on GitHub, may still link it.
    #[cfg(windows)]
    #[test]
    fn settings_without_the_rights_for_a_copy_are_kept_aside() {
        let dir = std::env::temp_dir().join(format!("yaminabe-settings-denied-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");
        std::fs::write(&file, "old").unwrap();
        let icacls = |path: &std::path::Path, args: &[&str]| {
            assert!(std::process::Command::new("icacls").arg(path).args(args).output().unwrap().status.success());
        };
        icacls(&file, &["/deny", "*S-1-1-0:(RD,WA)"]);
        let (settings, were_reset) = load_settings(&file);
        assert!(were_reset && settings.sandbox_all);
        let kept = std::fs::read_dir(&dir).unwrap().map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|ext| ext == "bak")).expect("a backup");
        icacls(&kept, &["/reset"]);
        assert_eq!(std::fs::read_to_string(kept).unwrap(), "old");
        assert!(!load_settings(&file).1, "the next start");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_log_entry_stays_on_its_line_and_is_else_as_it_was() {
        assert_eq!(on_one_line("a\r\nb\u{85}c\u{2028}d\u{202e}e\u{61c}f"), r"a\r\nb\u{85}c\u{2028}d\u{202e}e\u{61c}f");
        assert_eq!(on_one_line(r"C:\Übung\闇鍋 'mod'.jar"), r"C:\Übung\闇鍋 'mod'.jar");
    }
}
