mod args;
mod assets;
mod classpath;
mod game_log;
mod manifest;
mod running;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use log::{info, warn};
use tauri::{AppHandle, Emitter, State};
use yaminabe_launcher_shared::datamodels::{DEFAULT_JVM_ARGS, InstanceMeta, LaunchMode, NetworkLevel};
use yaminabe_launcher_shared::error::Error;
use yaminabe_launcher_shared::ipc::{LogLine, EVT_ACCOUNTS_CHANGED, EVT_INSTANCE_LOG, EVT_PROCESS_STARTED};
use yaminabe_launcher_shared::datamodels::ClientManifest;
use crate::{assets_dir, libraries_dir, runtimes_dir, versions_dir, AppState, InstanceActivity, Stop};
use crate::auth::{hydrate_account, MinecraftAccount, MinecraftAccountRecord};
use crate::auth::session::{renew_session, save_renewal, Renewal};
use crate::commands::cloud::sync_after_launch;
use crate::commands::instance::instance_meta_file;
use crate::commands::java::download_java_runtime;
use crate::commands::statistics::{record_play, time_game};
use crate::install_task::{ensure_game_and_loader, has_game_files};
use crate::job::Job;
use crate::sandbox::{Process, Sandbox, forget_links, remember_links, remove_new_links, spawn_unsandboxed};

use self::args::{
    LaunchVars, collect_default_jvm, dedup_preserve_order, process_args, substitute_vars,
};
use self::assets::download_assets;
use self::classpath::{build_classpath, extract_natives, find_main_class_jar, jar_contains_class};
use self::game_log::{drain, Entry};
use self::manifest::merge_manifest;
use self::running::RunningHere;
pub use self::running::{asks_about_last_game, clear_own_markers, last_elsewhere, refuse_while_game_runs, running_elsewhere};
use crate::install_task::load_manifest;

/// How long after a Stop that failed the game may take to end and still count as
/// stopped. One that goes on can still crash.
const STOP_TAKES: Duration = Duration::from_secs(30);

/// The exit code of a Java that was asked to end on Linux or macOS: 128 and SIGTERM's number.
const ENDED_AS_ASKED: i32 = 143;

/// Emit a progress line (`done: false`) to an instance's `instance-log` stream.
pub fn emit_log(app: &AppHandle, instance_id: &str, line: impl Into<String>) {
    app.emit(EVT_INSTANCE_LOG, LogLine {
        instance_id: instance_id.to_string(), line: line.into(), event: None, done: false, error: None, crashed: false,
    }).ok();
}

/// Emit a terminal line (`done: true`, no error).
fn emit_done(app: &AppHandle, instance_id: &str, exit_code: i32, crashed: bool) {
    app.emit(EVT_INSTANCE_LOG, LogLine {
        instance_id: instance_id.to_string(), line: format!("Done (exit code {exit_code})"), event: None, done: true, error: None,
        crashed,
    }).ok();
}

/// Emit a terminal failure line (`done: true`) carrying the error text.
fn emit_fail(app: &AppHandle, instance_id: &str, message: String) {
    app.emit(EVT_INSTANCE_LOG, LogLine {
        instance_id: instance_id.to_string(), line: message.clone(), event: None, done: true, error: Some(message),
        crashed: false,
    }).ok();
}

#[tauri::command]
pub async fn launch_instance(
    app_handle: tauri::AppHandle,
    instance_id: String,
    launch_mode: LaunchMode,
    launch_anyway: bool,
    state: State<'_, AppState>,
) -> Result<(), Error> {
    // Claim this id for the whole launch lifecycle (PID filled in once the
    // process spawns) so delete_instance refuses during prep too. `claim` fails
    // if another exclusive instance activity is already in flight: a stale or
    // duplicate IPC call (e.g. after a WebView reload, whose registry no longer
    // remembers the live process) must not disturb the existing entry. The guard
    // frees only our own claim, and only on paths that reach here after claiming it.
    // Changing the storage takes a while if the old one does not answer. Else the claim fails.
    drop(state.storage_change.read().await);
    let activity = state.claim(&instance_id, InstanceActivity::Preparing)?;
    // A second copy would share the first one's worlds.
    refuse_while_game_runs(&state.instance_dir(&instance_id)?, true).await?;
    let launched = run_launch(app_handle.clone(), instance_id.clone(), launch_mode, launch_anyway, state).await;
    // In the background, as the page need not wait for the upload. It keeps the
    // claim, so nothing else gets at the instance before.
    tokio::spawn(sync_after_launch(app_handle, instance_id, activity));
    launched
}

/// Prepare and run the game until it ends. The caller holds the activity slot.
async fn run_launch(
    app_handle: AppHandle,
    instance_id: String,
    launch_mode: LaunchMode,
    launch_anyway: bool,
    state: State<'_, AppState>,
) -> Result<(), Error> {
    let instance_location = state.instance_dir(&instance_id)?.to_string_lossy().into_owned();
    // A sync that broke off may have left it without its worlds.
    crate::cloud::sync::finish_swap(Path::new(&instance_location))?;
    if crate::cloud::sync::SyncState::load(Path::new(&instance_location))?.are_mods_missing() {
        return Err(Error::Invalid(
            "the synced version of this modpack is not downloaded yet, and its worlds could lose items without it. \
             Connect to the internet and launch it again, or upgrade the modpack to another version".into()
        ));
    }
    // Before the preparation, which can take minutes, so that other computers
    // see this launch from its start.
    let running_here = RunningHere::mark(Path::new(&instance_location));
    let instance_meta: Option<InstanceMeta> = crate::json::read_json(
        instance_meta_file(Path::new(&instance_location))
    ).ok();

    let (instance_jre_path, ram_mb, jvm_args, window_width, window_height) = {
        let s = state.settings.read().unwrap();
        let jre = instance_meta.as_ref()
            .and_then(|m| if m.jre_path.is_empty() { None } else { Some(m.jre_path.clone()) });
        let ram = instance_meta.as_ref().map(|m| if m.ram_mb > 0 { m.ram_mb } else { s.memory_mb }).unwrap_or(s.memory_mb);
        let jvm_args = instance_meta.as_ref()
            .map(|m| m.jvm_args.clone())
            .filter(|a| !a.trim().is_empty())
            .unwrap_or_else(|| s.jvm_args.clone());
        let width = instance_meta.as_ref().map(|m| if m.window_width > 0 { m.window_width } else { s.window_width }).unwrap_or(s.window_width);
        let height = instance_meta.as_ref().map(|m| if m.window_height > 0 { m.window_height } else { s.window_height }).unwrap_or(s.window_height);
        (jre, ram, jvm_args, width, height)
    };

    // Clone the selected record out under the mutex; secrets are pulled from
    // the OS keyring after the macros are defined so a missing entry can fail
    // through `fail!` with a friendly message.
    let auth_record: Option<MinecraftAccountRecord> = if launch_mode == LaunchMode::Offline {
        None
    } else {
        let store = state.account_store.lock().unwrap();
        store.selected.as_ref().and_then(|uuid| {
            store.accounts.iter().find(|a| &a.uuid == uuid).cloned()
        })
    };

    for dir in [versions_dir(), libraries_dir()] {
        std::fs::create_dir_all(dir)?;
    }

    macro_rules! log {
        ($line:expr) => { emit_log(&app_handle, &instance_id, $line) };
    }
    macro_rules! fail {
        ($e:expr) => {{
            let err = $e;
            // Before the page offers to launch again.
            running_here.end().await;
            emit_fail(&app_handle, &instance_id, err.to_string());
            return Err(err);
        }};
    }

    // Remember this as the most recently launched instance so the navbar's
    // Instant-Play button can relaunch it across sessions. A write failure is
    // non-fatal — it only costs the convenience shortcut.
    {
        let mut s = state.settings.write().unwrap();
        s.last_played_instance_id = instance_id.clone();
        if let Err(e) = crate::json::write_json(crate::settings_path(), &*s) {
            log::warn!("failed to persist last_played_instance_id: {e}");
        }
    }

    let auth_account = match resolve_account(auth_record, launch_mode, &state, &app_handle, &instance_id).await {
        Ok(a) => a,
        Err(e) => fail!(e),
    };

    log!("Resolving version JSON...");
    // Source of truth: the version_id captured at install time and recorded
    // in `.launcher/instance.json`. Pre-refactor instances with no version_id field must
    // be re-created — we don't attempt to guess the on-disk folder name.
    // The Minecraft version comes from there too: another computer can have
    // upgraded the instance since the library was loaded.
    let (version_id, mc_version) = match instance_meta.as_ref() {
        Some(m) if !m.version_id.is_empty() => (m.version_id.clone(), m.game_version.clone()),
        _ => fail!(Error::Invalid(
            "Instance is missing versionId. Please re-create the instance after the latest refactor.".to_string()
        )),
    };
    // The game files live outside the instance, so one synced from another
    // computer arrives without them: install what its record names.
    if !has_game_files(versions_dir(), &version_id, &mc_version) {
        let Some(meta) = instance_meta.as_ref() else {
            fail!(Error::Invalid("The required versions for launch could not be found.".to_string()));
        };
        log!(format!("Minecraft {} is not installed on this computer; installing it...", meta.game_version));
        let job = Job { app: &app_handle, id: &instance_id, name: &meta.name, category: "" };
        let installed = ensure_game_and_loader(
            job, &meta.game_version, &meta.mod_loader, &meta.mod_loader_version, &state,
        ).await;
        let installed = installed.and_then(|id| if id == version_id {
            Ok(())
        } else {
            Err(Error::Invalid(format!("installing it gave version '{id}', not '{version_id}'")))
        });
        if let Err(e) = installed {
            job.fail(&e);
            fail!(e);
        }
        job.done(true);
    }
    let child_manifest = match load_manifest(&version_id) {
        Ok(m) => m,
        Err(e) => fail!(e),
    };
    let has_parent_manifest = child_manifest.inherits_from.is_some();
    let manifest = match merge_manifest(&version_id) {
        Ok(m) => m,
        Err(e) => fail!(e),
    };

    // Stamp the instance so the Home page can rank by recency rather than
    // knowing only which one was last. Placed past the account, version and
    // manifest checks, so a launch that never gets going does not claim to have
    // been played. Non-fatal: losing the ordering beats failing the launch.
    let stamped = {
        // So that it cannot undo a save of the instance's settings.
        let _saving = state.instance_activity.lock().unwrap();
        stamp_last_played(&instance_meta_file(Path::new(&instance_location)), now_ms())
    };
    if let Err(e) = stamped {
        log::warn!("failed to record last_played for '{instance_id}': {e}");
    }

    // jrePath in `.launcher/instance.json` wins; otherwise fetch the JRE the manifest
    // recommends. We pick `java.exe` (not `javaw.exe`) so JVM startup errors
    // surface on the captured stdio; CREATE_NO_WINDOW keeps the console hidden.
    let java = match resolve_java(instance_jre_path, &manifest, &state.http_client, &app_handle, &instance_id).await {
        Ok(j) => j,
        Err(e) => fail!(e),
    };

    log!("Downloading libraries...");
    if let Err(e) = crate::install_task::ensure_libraries(&version_id, &state.http_client).await {
        fail!(e);
    }

    let asset_index = match manifest.asset_index.as_ref() {
        Some(idx) => idx,
        None => fail!(Error::Invalid("assetIndex not found in version JSON".into())),
    };
    let asset_index_file_name = format!("{}.json", asset_index.id);
    log!(format!(
        "[AssetManager/INFO]: Loading asset index: {} (id: {})",
        asset_index_file_name, asset_index.id
    ));
    if let Err(e) = download_assets(assets_dir(), asset_index, &state.http_client, |line| {
        log!(line);
    }).await {
        fail!(e);
    }

    let natives_dir = libraries_dir().join("natives");
    log!("Extracting natives...");
    let native_dirs = match extract_natives(&manifest.libraries, libraries_dir(), &natives_dir) {
        Ok(dirs) => dedup_preserve_order(dirs.into_iter().map(|p| p.to_string_lossy().into_owned())),
        Err(e) => {
            log!(format!("Warning: natives: {e}"));
            Vec::new()
        }
    };

    if manifest.main_class.is_empty() {
        fail!(Error::Invalid("mainClass not found in version JSON".into()));
    }

    let entry_libraries = if has_parent_manifest {
        &child_manifest.libraries
    } else {
        &manifest.libraries
    };
    let entry_jar = find_main_class_jar(entry_libraries, libraries_dir(), &manifest.main_class)
        .or_else(|| {
            if has_parent_manifest {
                return None;
            }
            let vanilla_jar = versions_dir().join(&mc_version).join(format!("{mc_version}.jar"));
            (vanilla_jar.exists() && jar_contains_class(&vanilla_jar, &manifest.main_class)).then_some(vanilla_jar)
        });
    let Some(entry_jar) = entry_jar else {
        fail!(Error::Invalid(format!(
            "could not resolve entry jar containing mainClass {}",
            manifest.main_class
        )));
    };
    log!(format!("Entry jar: {}", entry_jar.display()));

    let (classpath, missing_libs) = build_classpath(&manifest.libraries, libraries_dir(), versions_dir(), &mc_version, &version_id);
    for m in &missing_libs {
        log!(format!("Warning: manifest library missing on disk: {m}"));
    }
    if classpath.is_empty() {
        fail!(Error::Invalid("classpath is empty — libraries may not have downloaded correctly".into()));
    }

    let game_dir = PathBuf::from(&instance_location);
    std::fs::create_dir_all(&game_dir)?;
    let game_dir_str = game_dir.to_string_lossy().into_owned();
    let sandbox_all = state.settings.read().unwrap().sandbox_all;
    let sandbox = match instance_meta.as_ref().filter(|meta| meta.sandbox.is_enabled(sandbox_all)) {
        Some(meta) => match prepare_sandbox(meta, &game_dir, &java, |line| log!(line)) {
            Ok(sandbox) => Some(sandbox),
            // Never without it, as the user counts on it.
            Err(e) => fail!(Error::ChildProcess(format!(
                "the sandbox could not be set up, so the game was not started. {e}"
            ))),
        },
        None => None,
    };
    let natives_str = if let Some(sandbox) = sandbox.as_ref().filter(|_| native_dirs.is_empty()) {
        // Newer versions unpack their libraries there themselves.
        sandbox.temp_dir().to_string_lossy().into_owned()
    } else if native_dirs.is_empty() {
        natives_dir.to_string_lossy().into_owned()
    } else {
        native_dirs.join(if cfg!(windows) { ";" } else { ":" })
    };
    let asset_index_name = asset_index.id.clone();
    let assets_dir = assets_dir().to_string_lossy().into_owned();

    let res_width = if window_width > 0 { window_width.to_string() } else { String::new() };
    let res_height = if window_height > 0 { window_height.to_string() } else { String::new() };
    let libraries_dir_str = libraries_dir().to_string_lossy().into_owned();
    let classpath_separator = if cfg!(windows) { ";" } else { ":" };

    // When an account is selected its tokens replace the offline defaults so
    // ${auth_*} args expand into real credentials.
    let (auth_player_name, auth_uuid_str, auth_access_token, auth_xuid_str, user_type) = match &auth_account {
        Some(a) => (
            a.username.clone(),
            a.uuid_dashed(),
            a.mc_access_token.clone(),
            if a.xuid.is_empty() { "0".to_string() } else { a.xuid.clone() },
            "msa",
        ),
        None => (
            "OfflinePlayer".to_string(),
            "00000000-0000-0000-0000-000000000000".to_string(),
            "0".to_string(),
            "0".to_string(),
            "offline",
        ),
    };

    let vars = LaunchVars {
        natives_directory: &natives_str,
        classpath: &classpath,
        classpath_separator,
        library_directory: &libraries_dir_str,
        launcher_name: "yaminabe",
        launcher_version: "0.1.0",
        auth_player_name: &auth_player_name,
        version_name: &mc_version,
        game_directory: &game_dir_str,
        assets_root: &assets_dir,
        assets_index_name: &asset_index_name,
        auth_uuid: &auth_uuid_str,
        auth_access_token: &auth_access_token,
        user_type,
        user_properties: "{}",
        version_type: "release",
        clientid: "0",
        auth_xuid: &auth_xuid_str,
        resolution_width: &res_width,
        resolution_height: &res_height,
    };

    // Gated on debug builds so user-facing release logs don't leak the
    // local Java path, instance directory, or main class.
    if cfg!(debug_assertions) {
        log!(format!("Java: {java}"));
        log!(format!("Main class: {}", manifest.main_class));
        log!(format!("Game dir: {game_dir_str}"));
    }

    // Build the full argument list up front so we can log it verbatim before
    // spawning — useful for diagnosing crashes where Java exits before printing.
    let log_config = log_config_argument(&manifest);
    let launch_args = build_launch_args(&manifest, &vars, &classpath, &natives_str, ram_mb, &jvm_args, log_config);

    // Gated to debug builds so the live MC bearer token can't reach a user's
    // log viewer; `cmd.args` below still receives the real values. `{:?}`
    // surfaces hidden whitespace / control chars in dev.
    if cfg!(debug_assertions) {
        log!("Launch command:");
        log!(format!("  {java}"));
        for arg in &launch_args {
            log!(format!("    {arg:?}"));
        }
    }
    // Asked again, as another computer may have started during the preparation.
    if !launch_anyway && let Some(marker) = running_elsewhere(&game_dir) {
        fail!(Error::Invalid(format!(
            "{} started running this instance in the meantime. Launch it again to choose what to do.",
            marker.computer
        )));
    }
    spawn_and_drain(sandbox, &java, &launch_args, &game_dir, &app_handle, &instance_id, &state, running_here).await
}

/// Set up the sandbox that `meta`'s game is to run in, and tell in its log what applies.
fn prepare_sandbox(
    meta: &InstanceMeta, game_dir: &Path, java: &str, log: impl Fn(String),
) -> Result<Sandbox, Error> {
    let network = match meta.sandbox.network {
        NetworkLevel::Standard => "the internet",
        NetworkLevel::Strict => "only what the game and mod loaders need",
        NetworkLevel::Custom => "only what the game and mod loaders need, and your domains",
    };
    log(format!("Sandbox: on. The game can write only to its own folder, and connect to {network}."));
    Sandbox::for_game(&meta.id, game_dir, java, &meta.sandbox)
}

/// Record in the instance's `meta_file` that it was played at `played_at`. Read
/// again here, as its settings can be saved while the launch installs the game.
fn stamp_last_played(meta_file: &Path, played_at: i64) -> Result<(), Error> {
    let mut meta: InstanceMeta = crate::json::read_json(meta_file)?;
    meta.last_played = Some(played_at);
    crate::json::write_json(meta_file, &meta)
}

/// Resolve the launch identity: hydrate the selected account (if any), refresh
/// its Minecraft token when near expiry or turned down by Minecraft services,
/// and emit the matching status lines.
/// Returns `None` for offline / no selected account. Errors are returned for the
/// caller to surface via `fail!`.
async fn resolve_account(
    auth_record: Option<MinecraftAccountRecord>,
    launch_mode: LaunchMode,
    state: &State<'_, AppState>,
    app: &AppHandle,
    instance_id: &str,
) -> Result<Option<MinecraftAccount>, Error> {
    let Some(record) = auth_record else {
        emit_log(app, instance_id, if launch_mode == LaunchMode::Offline {
            "Offline mode selected — launching as OfflinePlayer."
        } else {
            "No Microsoft account selected — launching as OfflinePlayer."
        });
        return Ok(None);
    };
    let mut account = hydrate_account(&record).map_err(|e| Error::Auth(format!(
        "Stored credentials for {} are missing or unreadable ({e}). \
         Sign in again from Settings → Accounts.",
        record.username
    )))?;

    let renewal = renew_session(&state.http_client, &mut account, |line| emit_log(app, instance_id, line)).await;
    match renewal {
        Ok(Renewal::Current) => {}
        Ok(renewal @ (Renewal::Updated | Renewal::Renamed)) => {
            // Failure is non-fatal: `account` still holds good tokens for this
            // launch. The store's lock is let go before emitting.
            let with_secret = matches!(renewal, Renewal::Updated);
            let saved = save_renewal(&mut state.account_store.lock().unwrap(), &account, &record, with_secret);
            if let Some(e) = saved.failure {
                emit_log(app, instance_id, format!("warning: failed to save the renewed sign-in: {e}"));
            }
            if !saved.applied {
                emit_log(app, instance_id,
                    "note: the saved sign-in changed during this launch, as it does when the \
                     account is removed, signed in again or renewed by the launcher's own check, \
                     so this launch's renewal was not saved.",
                );
            }
            if saved.renamed
                && let Err(e) = app.emit(EVT_ACCOUNTS_CHANGED, account.uuid_dashed())
            {
                emit_log(app, instance_id, format!("warning: could not show the new player name: {e}"));
            }
        }
        Ok(Renewal::Unchecked(e)) => emit_log(app, instance_id, format!(
            "warning: could not check the sign-in ({e}); launching with it as saved."
        )),
        Err(e @ Error::GameNotOwned) => return Err(Error::Auth(format!(
            "{} cannot launch the game. {e} Select another account in Settings → Accounts.",
            account.username
        ))),
        Err(e) if e.is_inconclusive() => return Err(Error::Auth(format!(
            "The sign-in for {} could not be renewed, because Microsoft or Minecraft \
             services did not answer as expected: {e}. Try again in a moment.",
            account.username
        ))),
        Err(e) => return Err(Error::Auth(format!(
            "The sign-in for {} could not be renewed: {e}. \
             Sign in again from Settings → Accounts.",
            account.username
        ))),
    }
    emit_log(app, instance_id, format!("Signed in as {}.", account.username));
    Ok(Some(account))
}

/// Resolve the Java executable: the instance's configured `jrePath` wins;
/// otherwise download the JRE the manifest recommends. Picks `java.exe` (not
/// `javaw.exe`) so JVM startup errors surface on captured stdio.
async fn resolve_java(
    instance_jre_path: Option<String>,
    manifest: &ClientManifest,
    client: &reqwest::Client,
    app: &AppHandle,
    instance_id: &str,
) -> Result<String, Error> {
    if let Some(custom) = instance_jre_path {
        if is_usable_java(&custom) {
            return Ok(custom);
        }
        emit_log(app, instance_id, format!("Java at {custom} is not on this computer; using the recommended runtime"));
    }
    let Some(component) = manifest.java_version.as_ref().map(|jv| jv.component.clone()) else {
        return Ok("java".to_string());
    };
    let runtime_dir = runtimes_dir().join(&component);
    let java_exe = runtime_dir.join("bin").join("java.exe");
    // `java.exe` alone may be from a cut-off download; only the marker
    // `download_java_runtime` writes at the end proves the runtime is whole.
    if !runtime_dir.join(".complete").exists() || !java_exe.exists() {
        emit_log(app, instance_id, format!("Recommended runtime '{component}' missing or incomplete; downloading..."));
        download_java_runtime(&component, client).await
            .map_err(|e| Error::Invalid(format!("failed to download recommended JRE '{component}': {e}")))?;
    }
    if !java_exe.exists() {
        return Err(Error::Invalid(format!("java.exe not found after downloading runtime '{component}'")));
    }
    Ok(java_exe.to_string_lossy().into_owned())
}

/// Whether the instance's own Java can be used here: a command left to `PATH`,
/// or a path that exists. One synced from another computer may name a Java
/// installed only there.
fn is_usable_java(path: &str) -> bool {
    !Path::new(path).is_absolute() || Path::new(path).exists()
}

/// The JVM argument pointing log4j at Mojang's log config for this version, as
/// the official launcher passes it, so the game writes its log as XML events
/// the viewer can read. `None` if the version has no config, or it was not
/// downloaded at install.
fn log_config_argument(manifest: &ClientManifest) -> Option<String> {
    let client = manifest.logging.as_ref()?.client.as_ref()?;
    let path = assets_dir().join("log_configs").join(&client.file.id);
    if !path.is_file() {
        return None;
    }
    Some(client.argument.as_deref()?.replace("${path}", &path.to_string_lossy()))
}

/// Assemble the JVM + main-class + game argument vector from the merged
/// manifest. Always launches via mainClass + populated classpath (never
/// `-jar`): Forge's bootstrap needs `${classpath}` and module-path JVM args
/// from the manifest, which `-jar` would ignore. The user's memory and
/// `jvm_args` come after the manifest's JVM flags, since the JVM takes the last.
/// The manifest's `default-user-jvm`, if any, is used in place of an empty `jvm_args`
/// and the launcher's own default.
fn build_launch_args(
    manifest: &ClientManifest,
    vars: &LaunchVars,
    classpath: &str,
    natives_str: &str,
    ram_mb: u32,
    jvm_args: &str,
    log_config: Option<String>,
) -> Vec<String> {
    // Mojang's own are made for that version and its Java. As in Mojang's launcher, the
    // user's replace them: both may pick a garbage collector, and Java refuses two.
    let version_jvm = manifest.arguments.as_ref()
        .filter(|_| ["", DEFAULT_JVM_ARGS].contains(&jvm_args.trim()))
        .map(|args| collect_default_jvm(&args.default_user_jvm))
        .unwrap_or_default();
    let jvm_args = if version_jvm.is_empty() { jvm_args } else { "" };
    let user_jvm = ["-Xms512M".to_string(), format!("-Xmx{ram_mb}M")]
        .into_iter()
        .chain(split_jvm_args(jvm_args));
    let mut launch_args: Vec<String> = Vec::new();
    if let Some(args) = &manifest.arguments {
        launch_args.extend(version_jvm);
        launch_args.extend(process_args(&args.jvm, vars));
        launch_args.extend(log_config);
        launch_args.extend(user_jvm);

        launch_args.push(manifest.main_class.clone());
        launch_args.extend(process_args(&args.game, vars));
    } else {
        launch_args.push(format!("-Djava.library.path={natives_str}"));
        launch_args.push("-Dminecraft.launcher.brand=yaminabe".to_string());
        launch_args.extend(log_config);
        launch_args.extend(user_jvm);
        launch_args.push("-cp".to_string());
        launch_args.push(classpath.to_string());
        launch_args.push(manifest.main_class.clone());
        if let Some(s) = &manifest.minecraft_arguments {
            launch_args.extend(s.split_whitespace().map(|s| substitute_vars(s, vars)));
        }
    }
    launch_args
}

/// Split the user's JVM arguments on whitespace, except inside double quotes,
/// so `"-javaagent:C:\Users\John Doe\a.jar"` stays one argument, without its
/// quotes. Backslashes are kept as typed, since Windows paths use them.
fn split_jvm_args(args: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in args.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => out.push(std::mem::take(&mut current)),
            c => current.push(c),
        }
    }
    out.push(current);
    out.retain(|a| !a.is_empty());
    out
}

/// Spawn the Java process, stream its stdout/stderr into the log, wait for exit,
/// and dump the latest crash report on a non-zero exit. Records the PID in
/// `instance_activity` (flipping the entry to `Running`) so `kill_instance` can
/// find it, and emits the terminal `done` line.
async fn spawn_and_drain(
    sandbox: Option<Sandbox>,
    java: &str,
    launch_args: &[String],
    game_dir: &Path,
    app: &AppHandle,
    instance_id: &str,
    state: &State<'_, AppState>,
    running_here: RunningHere,
) -> Result<(), Error> {
    emit_log(app, instance_id, "Starting process...");

    let started = match &sandbox {
        Some(sandbox) => spawn_sandboxed(sandbox, java, launch_args, game_dir, |line| emit_log(app, instance_id, line)),
        None => spawn_free(java, launch_args, game_dir),
    };
    let process = match started {
        Ok(process) => process,
        Err(err) => {
            running_here.end().await;
            emit_fail(app, instance_id, err.to_string());
            return Err(err);
        }
    };
    if let Some(pid) = process.pid {
        state.instance_activity.lock().unwrap().insert(instance_id.to_string(), InstanceActivity::Running { pid, stop: Stop::No });
        // Frontend gates its Stop control on this event — without it, a click
        // during the preparation phase would reach kill_instance before a PID
        // is recorded (the entry is still InstanceActivity::Preparing).
        app.emit(EVT_PROCESS_STARTED, instance_id).ok();
        running_here.game_started(pid);
    }

    let emit_to = |instance_id: String| {
        let app = app.clone();
        move |entry: Entry| {
            app.emit(EVT_INSTANCE_LOG, LogLine {
                instance_id: instance_id.clone(), line: entry.text, event: entry.event, done: false, error: None, crashed: false,
            }).ok();
        }
    };
    let t1 = tokio::spawn(drain(process.stdout, false, emit_to(instance_id.to_string())));
    let t2 = tokio::spawn(drain(process.stderr, true, emit_to(instance_id.to_string())));

    let started = now_ms();
    let (exit_code, played) = time_game(process.exit).await;
    record_play(app, state, game_dir, started, played);
    let exit_code = exit_code?;
    // Windows ends a stopped game with an exit code of its own.
    let stopped = match state.instance_activity.lock().unwrap().get(instance_id) {
        Some(InstanceActivity::Running { stop, .. }) => was_stopped(*stop, Instant::now(), exit_code),
        _ => false,
    };
    if let Err(e) = remove_new_links(game_dir) {
        emit_log(app, instance_id, format!("warning: could not check what the sandboxed game left: {e}"));
    }
    // Before the page shows the game as ended and offers to launch it again.
    running_here.end().await;
    // The active-launches entry is cleared by launch_instance's guard on return.
    t1.await.ok();
    t2.await.ok();

    emit_log(app, instance_id, format!("Process exited with code {exit_code}."));

    if exit_code != 0 {
        let crash_dir = game_dir.join("crash-reports");
        if let Ok(entries) = std::fs::read_dir(&crash_dir) {
            let mut reports: Vec<std::fs::DirEntry> = entries
                .flatten()
                .filter(|e| e.path().extension().map_or(false, |x| x == "txt"))
                .collect();
            reports.sort_by_key(|e| e.metadata().and_then(|m| m.modified()).ok());
            if let Some(latest) = reports.last() {
                if let Ok(content) = std::fs::read_to_string(latest.path()) {
                    emit_log(app, instance_id, "─── Crash Report ──────────────────────────────");
                    for line in content.lines() {
                        emit_log(app, instance_id, line.to_string());
                    }
                }
            }
        }
    }

    emit_done(app, instance_id, exit_code, exit_code != 0 && !stopped);
    info!("Instance {instance_id} exited with code {exit_code}");
    Ok(())
}

/// Whether a game that ended at `ended` was stopped by the user.
fn was_stopped(stop: Stop, ended: Instant, exit_code: i32) -> bool {
    match stop {
        Stop::No => false,
        // Saving a large world can take longer.
        Stop::Asked(at) => exit_code == ENDED_AS_ASKED || ended.saturating_duration_since(at) < STOP_TAKES,
        Stop::Worked => true,
    }
}

/// The links are noted only now, as those that the user makes until then are theirs.
fn spawn_sandboxed(
    sandbox: &Sandbox, java: &str, args: &[String], dir: &Path, log: impl Fn(String),
) -> Result<Process, Error> {
    for link in remember_links(dir)? {
        log(format!("Sandbox: {} is a link to another folder, which the game cannot open.", link.display()));
    }
    sandbox.spawn(java, args, dir).inspect_err(|_| {
        if let Err(e) = forget_links(dir) {
            warn!("cannot remove the record of the links in {}: {e}", dir.display());
        }
    })
}

fn spawn_free(java: &str, args: &[String], dir: &Path) -> Result<Process, Error> {
    let mut cmd = tokio::process::Command::new(java);
    cmd.args(args);
    cmd.current_dir(dir);
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    // CREATE_NO_WINDOW = 0x08000000 — suppress the console window that `java.exe`
    // (a console subsystem binary) would otherwise pop up when launched from a
    // GUI parent. Redirected stdio still works, unlike javaw.
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    let mut child = spawn_unsandboxed(&mut cmd).map_err(|e| Error::ChildProcess(format!("spawning Java process: {e}")))?;
    Ok(Process {
        pid: child.id(),
        stdout: child.stdout.take().unwrap(),
        stderr: child.stderr.take().unwrap(),
        exit: Box::pin(async move { Ok(child.wait().await?.code().unwrap_or(-1)) }),
        stop: None,
    })
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|since| since.as_millis() as i64).unwrap_or_default()
}

/// Terminate the Java process tree for a running instance. We shell out to
/// `taskkill /F /T /PID <pid>` rather than calling `tokio::Child::kill` because
/// the `Child` is owned by `launch_instance` (which holds it across an `await`
/// on `wait()`) and forwarding ownership would require restructuring the entire
/// drain/wait pipeline. `/T` walks the descendant tree so child JVMs/launchers
/// spawned by the game (e.g. crash reporters) get cleaned up too.
#[tauri::command]
pub async fn kill_instance(
    instance_id: String,
    state: tauri::State<'_, AppState>,
) -> Result<(), Error> {
    // Only a spawned (Running) launch has a killable PID; a still-preparing or
    // being-deleted entry has none.
    let pid = match state.instance_activity.lock().unwrap().get_mut(&instance_id) {
        // Noted before the game ends, as its exit is handled at once.
        Some(InstanceActivity::Running { pid, stop }) => {
            if *stop != Stop::Worked {
                *stop = Stop::Asked(Instant::now());
            }
            Some(*pid)
        }
        _ => None,
    };
    let Some(pid) = pid else {
        return Err(Error::NotExists(format!("running instance '{instance_id}'")));
    };
    kill_process_tree(pid).await?;
    // It is ending, however long that takes. Elsewhere it was only asked to, and may go on.
    // Not a game started since.
    if cfg!(windows)
        && let Some(InstanceActivity::Running { pid: now, stop }) = state.instance_activity.lock().unwrap().get_mut(&instance_id)
        && *now == pid
    {
        *stop = Stop::Worked;
    }
    Ok(())
}

/// Terminate `pid` and, on Windows, everything it started.
pub async fn kill_process_tree(pid: u32) -> Result<(), Error> {
    #[cfg(windows)]
    {
        let status = tokio::process::Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .creation_flags(0x08000000)
            .status().await
            .map_err(|e| Error::ChildProcess(format!("invoking taskkill for pid {pid}: {e}")))?;
        if !status.success() {
            return Err(Error::ChildProcess(format!("taskkill for pid {pid} exited with {status}")));
        }
    }
    #[cfg(not(windows))]
    {
        let status = tokio::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status().await
            .map_err(|e| Error::ChildProcess(format!("invoking kill for pid {pid}: {e}")))?;
        if !status.success() {
            return Err(Error::ChildProcess(format!("kill for pid {pid} exited with {status}")));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use yaminabe_launcher_shared::datamodels::ClientManifest;
    use super::{build_launch_args, was_stopped, LaunchVars, Stop, ENDED_AS_ASKED, STOP_TAKES};
    use std::time::{Duration, Instant};

    #[test]
    fn a_game_that_goes_on_after_a_stop_can_still_crash() {
        let stop = Instant::now();
        assert!(!was_stopped(Stop::No, stop, ENDED_AS_ASKED));
        assert!(was_stopped(Stop::Asked(stop), stop + Duration::from_secs(20), 1));
        assert!(!was_stopped(Stop::Asked(stop), stop + STOP_TAKES, 1));
        assert!(was_stopped(Stop::Asked(stop), stop + STOP_TAKES, ENDED_AS_ASKED));
        assert!(was_stopped(Stop::Worked, stop + STOP_TAKES, 1));
    }

    #[test]
    fn the_users_memory_wins_and_their_jvm_arguments_replace_the_manifest_defaults() {
        use yaminabe_launcher_shared::datamodels::DEFAULT_JVM_ARGS;

        let modern = r#"{"mainClass": "net.minecraft.client.main.Main", "arguments": {
            "default-user-jvm": [{"value": ["-Xmx2G", "-XX:+UseG1GC"]}], "jvm": ["-cp", "${classpath}"]
        }}"#;
        let legacy = r#"{"mainClass": "net.minecraft.launchwrapper.Launch", "minecraftArguments": "--username x"}"#;
        for manifest in [modern, legacy] {
            let manifest: ClientManifest = serde_json::from_str(manifest).unwrap();
            let args = build_launch_args(&manifest, &LaunchVars::default(), "cp", "natives", 8192, " -XX:+UseZGC  -Dx=1 ", None);
            let main = args.iter().position(|a| *a == manifest.main_class).unwrap();
            let memory: Vec<&String> = args[..main].iter().filter(|a| a.starts_with("-Xmx")).collect();
            assert_eq!(memory.last().unwrap().as_str(), "-Xmx8192M", "{args:?}");
            assert!(args[..main].windows(3).any(|w| w == ["-Xmx8192M", "-XX:+UseZGC", "-Dx=1"]), "{args:?}");
            assert!(!args.iter().any(|a| a == "-XX:+UseG1GC"), "{args:?}");
        }
        let manifest: ClientManifest = serde_json::from_str(modern).unwrap();
        for unchanged in [" ", DEFAULT_JVM_ARGS] {
            let args = build_launch_args(&manifest, &LaunchVars::default(), "cp", "natives", 8192, unchanged, None);
            assert!(args.windows(2).any(|w| w == ["-Xmx2G", "-XX:+UseG1GC"]), "{args:?}");
            assert_eq!(args.iter().filter(|a| a.starts_with("-Xmx")).last().unwrap(), "-Xmx8192M", "{args:?}");
            assert!(!args.iter().any(|a| a.starts_with("-XX:G1")), "{args:?}");
        }
        // A version without its own, such as all older ones, gets the launcher's.
        for manifest in [legacy, &modern.replace("default-user-jvm", "other")] {
            let manifest: ClientManifest = serde_json::from_str(manifest).unwrap();
            let args = build_launch_args(&manifest, &LaunchVars::default(), "cp", "natives", 8192, DEFAULT_JVM_ARGS, None);
            assert!(DEFAULT_JVM_ARGS.split(' ').all(|flag| args.iter().any(|a| a == flag)), "{args:?}");
        }
    }

    #[test]
    fn quoted_jvm_arguments_keep_their_spaces() {
        let args = super::split_jvm_args(r#" -Xss2M  "-javaagent:C:\Users\John Doe\a.jar" -Dp="C:\Program Files\x" "" -Dq"#);
        assert_eq!(args, [r"-Xss2M", r"-javaagent:C:\Users\John Doe\a.jar", r"-Dp=C:\Program Files\x", "-Dq"]);
    }

    /// A Java named by a path missing here, as from another computer, is not
    /// used; one that exists, or a bare command, is.
    #[test]
    fn only_a_java_path_missing_here_is_passed_over() {
        let missing = std::env::temp_dir().join("yaminabe-no-such-java").join("java.exe");
        assert!(!super::is_usable_java(&missing.to_string_lossy()));
        let present = std::env::current_exe().expect("current exe");
        assert!(super::is_usable_java(&present.to_string_lossy()));
        assert!(super::is_usable_java("java"));
    }
}
