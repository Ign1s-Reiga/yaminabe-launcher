use std::collections::{HashMap, HashSet};
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::{MutexGuard, Once};
use std::time::Duration;
use base64::Engine;
use log::{info, warn};
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;
use yaminabe_launcher_shared::datamodels::{
    DownloadSource, InstanceList, InstanceMeta, ModListEntry, ModState, ProjectFileTarget,
    SandboxSettings, SkippedInstance, clean_domain,
};
use yaminabe_launcher_shared::error::Error;
use crate::job::Job;
use crate::{libraries_dir, versions_dir, AppState, InstanceActivity};
use crate::http_utils::download_resource;
use crate::json::{read_json, read_json_or_default, write_json};
use crate::cloud::sync::finish_swaps;
use crate::commands::launch::{clear_own_markers, now_ms};
use crate::install_task::ensure_game_and_loader;

/// The launcher's own directory inside an instance. Its contents are the
/// launcher's record of the instance, and no modpack may write there.
pub const LAUNCHER_DIR: &str = ".launcher";

/// Whether a path component names [`LAUNCHER_DIR`], read the way the
/// filesystem will read it.
///
/// An exact comparison refuses `.launcher` and admits `.Launcher`, which lands
/// in the very same directory on Windows and macOS. Windows also drops trailing
/// dots and spaces, so `.launcher.` and `.launcher ` arrive there too, and it
/// gives the directory a short name such as `LAUNCH~1`, or `LA1B2C~1` with a
/// hash once similar names are taken.
pub fn is_launcher_dir(component: &str) -> bool {
    let name = component.trim_end_matches(['.', ' ']).to_ascii_lowercase();
    let is_short_name = name.split_once('~').is_some_and(|(start, number)| {
        let is_hashed = start.strip_prefix("la").is_some_and(|hash| hash.len() == 4 && hash.bytes().all(|b| b.is_ascii_hexdigit()));
        (start == "launch" || is_hashed) && !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
    });
    name == LAUNCHER_DIR || is_short_name
}

/// Whether a path component climbs to a parent directory.
///
/// `..` is the plain spelling. Windows drops trailing dots and spaces before
/// resolving a component, so `.. ` arrives at the same place — the very
/// normalisation [`is_launcher_dir`] is written against, and the reason an
/// exact comparison is not enough here either. A component of nothing but dots
/// and spaces is never a name a pack meant to ship, so any holding two or more
/// dots is treated as a climb rather than reasoned about further.
pub fn is_parent_dir(component: &str) -> bool {
    component.chars().filter(|c| *c == '.').count() >= 2
        && component.chars().all(|c| c == '.' || c == ' ')
}

/// Whether a path component names the directory it sits in, and so descends
/// nowhere. Empty comes from a doubled separator; `.` and `. ` both resolve to
/// the current directory once Windows has trimmed the component.
pub fn is_current_dir(component: &str) -> bool {
    component.trim_end_matches(['.', ' ']).is_empty()
}

pub fn instance_meta_file(instance_dir: &Path) -> PathBuf {
    instance_dir.join(LAUNCHER_DIR).join("instance.json")
}

/// Instance metadata used to live at `<instance>/instance.json`. Move a file
/// left at the old path into `.launcher/`, so an instance created before the
/// move keeps appearing in the library instead of silently vanishing with its
/// worlds still on disk. While an install fills the folder, such a file is the
/// modpack's, and as the record it could name a Java of the modpack's choice.
/// Next to a record it is one left by such a modpack, and is set aside so that
/// it never replaces that record.
fn migrate_legacy_meta(instance_dir: &Path) {
    let current = instance_meta_file(instance_dir);
    let legacy = instance_dir.join("instance.json");
    // Before the record: an install removes these only after writing it. A sync
    // app may bring only the name. An error is not an absence.
    let installing = [installing_marker(instance_dir), installing_computer(instance_dir)];
    if !legacy.is_file() || installing.iter().any(|path| !matches!(path.try_exists(), Ok(false))) {
        return;
    }
    let target = match current.try_exists() {
        // Where no modpack can put a file or folder in its way.
        Ok(true) => instance_dir.join(LAUNCHER_DIR).join("unused-instance.json"),
        Ok(false) => current,
        Err(e) => {
            warn!("cannot look for {}: {e}", current.display());
            return;
        }
    };
    if let Err(e) = std::fs::create_dir_all(instance_dir.join(LAUNCHER_DIR)) {
        warn!("cannot create the launcher's folder in {}: {e}", instance_dir.display());
        return;
    }
    match std::fs::rename(&legacy, &target) {
        Ok(()) => info!("moved {} to {}", legacy.display(), target.display()),
        Err(e) => warn!("cannot move {}: {e}", legacy.display()),
    }
}

pub fn modlist_file(instance_dir: &Path) -> PathBuf {
    instance_dir.join(LAUNCHER_DIR).join("modlist.json")
}

/// The names of the instance's mods that could not be downloaded.
pub fn missing_mods(instance_dir: &Path) -> Result<Vec<String>, Error> {
    let modlist: Vec<ModListEntry> = read_json_or_default(modlist_file(instance_dir))?;
    let missing = modlist.into_iter().filter(|entry| entry.state == ModState::DownloadFailed);
    Ok(missing.map(|entry| if entry.project_name.is_empty() { entry.file_name } else { entry.project_name }).collect())
}

pub fn upsert_modlist_entries(instance_dir: &Path, entries: Vec<ModListEntry>) -> Result<(), Error> {
    if entries.is_empty() {
        return Ok(());
    }
    let mut modlist: Vec<ModListEntry> = read_json_or_default(modlist_file(instance_dir))?;
    for entry in entries {
        modlist.retain(|existing| existing.file_name != entry.file_name);
        modlist.push(entry);
    }
    sort_modlist(&mut modlist);
    write_json(modlist_file(instance_dir), &modlist)
}

pub fn replace_modlist_entries_for_file_ids(
    instance_dir: &Path,
    old_file_ids: &[u32],
    old_file_names: &[String],
    new_entries: Vec<ModListEntry>,
) -> Result<(), Error> {
    let old_file_ids: HashSet<u32> = old_file_ids.iter().copied().collect();
    let old_file_names: HashSet<&str> = old_file_names.iter().map(String::as_str).collect();
    let mut modlist: Vec<ModListEntry> = read_json_or_default(modlist_file(instance_dir))?;
    modlist.retain(|entry| {
        if old_file_names.contains(entry.file_name.as_str()) { return false; }
        !matches!(&entry.source, DownloadSource::CurseForge { file_id, .. } if old_file_ids.contains(file_id))
    });
    for entry in new_entries {
        modlist.retain(|existing| existing.file_name != entry.file_name);
        modlist.push(entry);
    }
    sort_modlist(&mut modlist);
    write_json(modlist_file(instance_dir), &modlist)
}

/// Whether `name` addresses a file inside one directory and nowhere else.
/// Separators and `..` are the obvious escapes; a drive prefix is the quiet one,
/// since joining `C:evil.jar` discards the directory it was joined onto.
pub fn is_bare_file_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && !name.contains(':')
}

/// Remove a directory that was created for an instance that never finished
/// installing. Only ever touches one with no metadata file, so a real instance
/// cannot be deleted this way; leaving it would block retrying the same name,
/// while the library would never show it to be deleted by hand.
fn discard_unfinished_instance_dir(instance_path: &Path) {
    if instance_meta_file(instance_path).exists() {
        return;
    }
    if let Err(e) = std::fs::remove_dir_all(instance_path) {
        warn!("cannot clear the unfinished install at {}: {e}", instance_path.display());
    }
}

/// The file in [`LAUNCHER_DIR`] that marks a new instance's folder as still
/// being installed, from the folder's creation until its record is written.
fn installing_marker(instance_dir: &Path) -> PathBuf {
    instance_dir.join(LAUNCHER_DIR).join("installing")
}

/// The file beside [`installing_marker`] that names the computer installing the
/// folder. Apart from the marker, whose lock on Windows keeps a sync app from
/// reading it.
fn installing_computer(instance_dir: &Path) -> PathBuf {
    instance_dir.join(LAUNCHER_DIR).join("installing-on")
}

/// Where a new folder's marker is made and locked before it moves into place,
/// so a scan never finds the marker unlocked while the install is running.
fn staged_marker(instance_dir: &Path) -> PathBuf {
    instance_dir.join(".installing")
}

/// A new instance's folder while its install runs.
///
/// The install holds the folder's marker locked throughout. The lock goes with
/// the process, so a later scan, in this launcher or another, can tell a running
/// install from one cut short by the launcher closing or the machine going down.
/// Dropped before [`finish`](Self::finish), it clears the folder away, as an
/// install that fails has nothing usable to leave.
pub struct NewInstanceDir {
    path: PathBuf,
    marker: Option<File>,
    finished: bool,
}

impl NewInstanceDir {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Hand the folder over to the instance whose record has just been written
    /// into it. A marker left behind is cleared by the next scan instead.
    pub fn finish(mut self) {
        self.finished = true;
        drop(self.marker.take());
        remove_marker(&self.path);
    }
}

/// Remove the marker files of an install that is over.
fn remove_marker(instance_dir: &Path) {
    // The marker goes last: while it is there, a later scan tries again.
    for path in [installing_computer(instance_dir), installing_marker(instance_dir)] {
        if let Err(e) = std::fs::remove_file(&path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            warn!("cannot remove {}: {e}", path.display());
        }
    }
}

impl Drop for NewInstanceDir {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        // Closed first, so no handle of ours is open in the folder it removes.
        drop(self.marker.take());
        discard_unfinished_instance_dir(&self.path);
    }
}

fn sort_modlist(entries: &mut [ModListEntry]) {
    entries.sort_by(|a, b| a.file_name.to_lowercase().cmp(&b.file_name.to_lowercase()));
}

/// Write `entries` as the whole modlist, replacing whatever was there.
///
/// For an upgrade, which recomputes the mod set outright: merging would leave
/// rows describing jars the upgrade has just deleted.
pub fn replace_modlist_entries(
    instance_dir: &Path,
    mut entries: Vec<ModListEntry>,
) -> Result<(), Error> {
    sort_modlist(&mut entries);
    write_json(modlist_file(instance_dir), &entries)
}

/// Create the directory a new instance will live in, refusing to reuse one that
/// already exists — installing over an existing instance would overlay its files
/// and overwrite its record, orphaning it from the library.
pub fn create_instance_dir(install_dir: &str, instance_name: &str) -> Result<NewInstanceDir, Error> {
    let folder = instance_name.trim().to_lowercase();
    // The name is untrusted: an import fills it from the pack's own manifest.
    // A separator or `..` here would put the instance outside the install
    // directory, which the overrides extracted into it would then follow.
    if !is_bare_file_name(&folder) {
        return Err(Error::Invalid(format!(
            "'{instance_name}' cannot be used as an instance name"
        )));
    }
    let instance_path = Path::new(install_dir).join(&folder);
    if instance_path.exists() {
        return Err(Error::Invalid(format!(
            "folder '{folder}' already exists at this location"
        )));
    }
    std::fs::create_dir_all(&instance_path)?;
    // Owned from here, so a marker that cannot be made still clears the folder.
    let mut new_dir = NewInstanceDir { path: instance_path, marker: None, finished: false };
    let staged = staged_marker(&new_dir.path);
    let marker = File::create(&staged)?;
    marker.lock()?;
    new_dir.marker = Some(marker);
    // Only after the lock: the scan reads a folder once `.launcher/` exists,
    // and takes an unlocked staged marker there for a crash's leftover.
    std::fs::create_dir(new_dir.path.join(LAUNCHER_DIR))?;
    std::fs::write(installing_computer(&new_dir.path), crate::computer_name())?;
    std::fs::rename(&staged, installing_marker(&new_dir.path))?;
    Ok(new_dir)
}

pub fn find_instance_dir(install_dir: &Path, id: &str) -> Result<PathBuf, Error> {
    let mut unreadable = None;
    for entry in install_dir.read_dir()?.flatten() {
        let path = entry.path();
        if !path.is_dir() { continue; }
        migrate_legacy_meta(&path);
        match read_json::<InstanceMeta>(instance_meta_file(&path)) {
            Ok(meta) if meta.id == id => return Ok(path),
            Ok(_) => {}
            // Not an instance, such as a folder of the user's own.
            Err(Error::IO(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                unreadable = Some(Error::InstanceUnreadable {
                    id: id.to_string(),
                    folder: entry.file_name().to_string_lossy().into_owned(),
                    reason: e.to_string(),
                });
            }
        }
    }
    Err(unreadable.unwrap_or_else(|| Error::NotExists(format!("Instance '{id}'"))))
}

#[tauri::command]
pub async fn create_instance(
    app_handle: tauri::AppHandle,
    mut instance_meta: InstanceMeta,
    state: State<'_, AppState>,
) -> Result<(), Error> {
    if instance_meta.id.is_empty() {
        instance_meta.id = new_instance_id();
    }
    let InstanceMeta { id, name, category, .. } = instance_meta.clone();
    let job = Job { app: &app_handle, id: &id, name: &name, category: &category };
    let created = install_game_for(job, instance_meta, &state).await;
    job.end(&created);
    created
}

/// The id for a new instance: when it was made, in epoch milliseconds.
pub fn new_instance_id() -> String {
    now_ms().to_string()
}

/// Install the game that `meta` names, and make it a new instance.
async fn install_game_for(job: Job<'_>, mut meta: InstanceMeta, state: &AppState) -> Result<(), Error> {
    job.step("Preparing directories");
    // Dropped by a failure below, it clears the folder away.
    let dir = create_instance_dir(&state.install_dir(), &meta.name)?;
    for dir in [versions_dir(), libraries_dir()] {
        std::fs::create_dir_all(dir)?;
    }
    meta.version_id =
        ensure_game_and_loader(job, &meta.game_version, &meta.mod_loader, &meta.mod_loader_version, state).await?;

    job.step("Finalizing");
    write_json(instance_meta_file(dir.path()), &meta)?;
    info!("Created '{}' (MC {}, {}) → {}", meta.name, meta.game_version, meta.mod_loader, dir.path().display());
    dir.finish();
    Ok(())
}

#[tauri::command]
pub async fn get_instances(state: State<'_, AppState>) -> Result<InstanceList, Error> {
    let location = state.install_dir();
    if location.is_empty() {
        return Ok(InstanceList::default());
    }
    let list = scan_instances(Path::new(&location))?;
    // Not at the start, as a synced drive may only appear later. Nothing can be
    // launched or synced before the library has loaded once.
    static LEFTOVERS_CLEARED: Once = Once::new();
    LEFTOVERS_CLEARED.call_once(|| {
        clear_own_markers(Path::new(&location));
        finish_swaps(Path::new(&location));
    });
    for skipped in &list.skipped {
        warn!("skipped instance folder '{}': {}", skipped.folder, skipped.reason);
    }
    info!("Found {} instances", list.instances.len());
    Ok(list)
}

/// Read every instance under `root`. A folder with launcher data whose
/// `instance.json` cannot be loaded is reported in `skipped`, leaving the rest of
/// the library to load; a folder without any, or one an install is still
/// filling, is not an instance and is ignored. One an interrupted install left
/// is cleared away.
fn scan_instances(root: &Path) -> Result<InstanceList, Error> {
    // Fails for a synced drive that is not there yet, which must not look like
    // an empty library.
    std::fs::create_dir_all(root).map_err(|e| std::io::Error::other(format!(
        "the Instance Root {} cannot be opened: {e}. If a sync app provides it, start that app and try \
         again, or choose another folder in Settings", root.display()
    )))?;
    let mut list = InstanceList::default();
    for entry in std::fs::read_dir(root)?.flatten() {
        let path = entry.path();
        if !path.is_dir() { continue; }
        migrate_legacy_meta(&path);
        clear_interrupted_install(&path);
        if !path.join(LAUNCHER_DIR).is_dir() || is_unfinished_install(&path) { continue; }
        match read_json::<InstanceMeta>(instance_meta_file(&path)) {
            Ok(meta) => list.instances.push(meta),
            Err(e) => list.skipped.push(SkippedInstance {
                folder: entry.file_name().to_string_lossy().into_owned(),
                path: path.to_string_lossy().into_owned(),
                reason: match other_installing_computer(&path) {
                    Some(name) => format!("{name} did not finish installing it; start the launcher there or delete the folder"),
                    None => skip_reason(&e),
                },
            }),
        }
    }
    list.instances.sort_by(|a, b| a.name.cmp(&b.name));
    list.skipped.sort_by(|a, b| a.folder.cmp(&b.folder));
    Ok(list)
}

/// Clear away what an install cut short left in `dir`. The lock on its marker
/// went with the process, so finding it unlocked means no install is filling
/// the folder any more. Another computer's is left for that one to clear: this
/// one may only not have received the rest of the instance yet, and the sync app
/// would remove here what is deleted there. Without a record, the folder holds nothing usable and
/// only blocks its name. With one, the install had finished, and only the
/// marker is stray.
fn clear_interrupted_install(dir: &Path) {
    let marker_path = installing_marker(dir);
    // Only a free marker is a leftover. A held one is an install, in this
    // launcher or another, that is still running.
    if marker_lock(&marker_path) != MarkerLock::Free
        || other_installing_computer(dir).is_some()
        || may_install_elsewhere(dir)
    {
        return;
    }
    if instance_meta_file(dir).exists() {
        remove_marker(dir);
    } else {
        info!("clearing {}, left by an interrupted install", dir.display());
        discard_unfinished_instance_dir(dir);
    }
}

/// The computer named as installing `dir`, if it is not this one.
fn other_installing_computer(dir: &Path) -> Option<String> {
    let name = std::fs::read_to_string(installing_computer(dir)).ok()?;
    let name = name.trim();
    (!name.is_empty() && !name.eq_ignore_ascii_case(&crate::computer_name())).then(|| name.to_string())
}

/// Whether another computer sharing `dir` through sync may be installing it.
/// Locks stay on the computer that took them, so only an install this computer
/// is named for, or one begun over a day ago, is surely not running there. One
/// without a name can be from a launcher before 1.5.0, which gave none.
fn may_install_elsewhere(dir: &Path) -> bool {
    const LONGEST_INSTALL: Duration = Duration::from_secs(24 * 60 * 60);
    let name_file = installing_computer(dir);
    let name = std::fs::read_to_string(&name_file).unwrap_or_default();
    let name = name.trim();
    if !name.is_empty() && name.eq_ignore_ascii_case(&crate::computer_name()) {
        return false;
    }
    // A time ahead of this computer's clock is recent too.
    std::fs::metadata(&name_file)
        .or_else(|_| std::fs::metadata(installing_marker(dir)))
        .and_then(|meta| meta.modified())
        .is_ok_and(|time| time.elapsed().map_or(true, |age| age < LONGEST_INSTALL))
}

/// Whether `dir` is not an instance yet, nor a damaged one: an install is still
/// filling it or still setting up its marker, or it is what an install from
/// before the marker left when closed part-way, a `.launcher/` holding nothing
/// but the cache its modpack download is staged in.
fn is_unfinished_install(dir: &Path) -> bool {
    // A record outweighs either marker. The folder is also the game's, so a
    // stray `.installing` in it may not be the launcher's.
    if staged_marker_is_held(dir)
        || marker_lock(&installing_marker(dir)) == MarkerLock::Held
        || may_install_elsewhere(dir)
    {
        return !instance_meta_file(dir).exists();
    }
    let cache = dir.join(ProjectFileTarget::Modpack.directory());
    let Ok(entries) = std::fs::read_dir(dir.join(LAUNCHER_DIR)) else { return false };
    let paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths == [cache]
}

/// Whether an install still holds the marker it stages in `dir`. The install
/// locks it before making `.launcher/`, and the scan looks only at folders
/// that have one, so a marker found unlocked was left by a crash, or is not
/// the launcher's.
fn staged_marker_is_held(dir: &Path) -> bool {
    marker_lock(&staged_marker(dir)) == MarkerLock::Held
}

/// What the lock on an install's marker says about that install.
#[derive(PartialEq)]
enum MarkerLock {
    /// There is no marker.
    Missing,
    /// Unlocked: the lock went with the process that took it.
    Free,
    /// Locked by an install still running. A marker that cannot be opened, or
    /// whose lock cannot be checked, counts too, so that no folder is cleared or
    /// reported broken on a guess.
    Held,
}

/// Check the lock on the marker at `path`. The marker is closed again before
/// this returns, so a free one can be removed straight away.
fn marker_lock(path: &Path) -> MarkerLock {
    let marker = match File::open(path) {
        Ok(marker) => marker,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return MarkerLock::Missing,
        Err(e) => {
            warn!("cannot open {} to tell whether an install holds it: {e}", path.display());
            return MarkerLock::Held;
        }
    };
    match marker.try_lock() {
        Ok(()) => MarkerLock::Free,
        Err(TryLockError::WouldBlock) => MarkerLock::Held,
        Err(TryLockError::Error(e)) => {
            warn!("cannot tell whether an install holds {}: {e}", path.display());
            MarkerLock::Held
        }
    }
}

/// Why an `instance.json` would not load, put the way a person reading the log
/// would want it.
fn skip_reason(error: &Error) -> String {
    match error {
        Error::IO(e) if e.kind() == std::io::ErrorKind::NotFound => {
            "instance.json is missing".to_string()
        }
        Error::IO(_) => format!("instance.json could not be read. {error}"),
        Error::ParseJson(e) => format!("instance.json is malformed: {e}"),
        other => other.to_string(),
    }
}

/// Refuse a change while a sync may be replacing the instance's records. No sync
/// starts until the returned lock is dropped. A running game is no hindrance.
pub fn hold_off_sync<'a>(state: &'a AppState, id: &str) -> Result<MutexGuard<'a, HashMap<String, InstanceActivity>>, Error> {
    let activity = state.instance_activity.lock().unwrap();
    if matches!(activity.get(id), Some(InstanceActivity::Syncing)) {
        return Err(Error::Busy(format!("instance '{id}' is being synced")));
    }
    Ok(activity)
}

#[tauri::command(async)]
pub fn save_instance_settings(
    id: String,
    ram_mb: u32,
    jvm_args: String,
    jre_path: String,
    description: String,
    window_width: u32,
    window_height: u32,
    state: State<'_, AppState>,
) -> Result<(), Error> {
    let _no_sync = hold_off_sync(&state, &id)?;
    let dir = state.instance_dir(&id)?;
    let mut meta: InstanceMeta = read_json(instance_meta_file(&dir))?;

    meta.ram_mb = ram_mb;
    meta.jvm_args = jvm_args;
    meta.jre_path = jre_path;
    meta.description = description;
    meta.window_width = window_width;
    meta.window_height = window_height;

    write_json(instance_meta_file(&dir), &meta)
}

/// Whether this computer can run games in the sandbox.
#[tauri::command(async)]
pub fn is_sandbox_supported() -> bool {
    crate::sandbox::is_supported()
}

/// Save how the instance's game is sandboxed, from its next launch on.
#[tauri::command(async)]
pub fn save_sandbox_settings(id: String, sandbox: SandboxSettings, state: State<'_, AppState>) -> Result<(), Error> {
    if let Some(domain) = sandbox.domains.iter().find(|domain| clean_domain(domain).as_ref() != Some(*domain)) {
        return Err(Error::Invalid(format!("'{domain}' is not a domain")));
    }
    let _no_sync = hold_off_sync(&state, &id)?;
    let file = instance_meta_file(&state.instance_dir(&id)?);
    let mut meta: InstanceMeta = read_json(&file)?;
    meta.sandbox = sandbox;
    write_json(&file, &meta)
}

/// Run all instances in the sandbox, also new ones, or only the ones switched on.
#[tauri::command(async)]
pub fn set_sandbox_all(on: bool, state: State<'_, AppState>) -> Result<(), Error> {
    state.change_settings(|settings| settings.sandbox_all = on)
}

#[tauri::command]
pub fn delete_instance(id: String, state: State<'_, AppState>) -> Result<(), Error> {
    // Claim a Deleting slot atomically and hold it across removal, so a launch
    // or upgrade can't touch the directory while it is being removed. The guard
    // frees the slot, not the lock, so file I/O doesn't block other instances.
    let _activity = state.claim_unchecked(&id, InstanceActivity::Deleting)?;
    let dir = state.instance_dir(&id)?;
    std::fs::remove_dir_all(&dir)?;
    crate::sandbox::delete_game_container(&id);
    info!("Deleted instance '{id}' at {}", dir.display());
    Ok(())
}

/// The image types an instance icon is kept as: its file extension in the
/// launcher directory, and the MIME type it is shown with.
const ICON_TYPES: [(&str, &str); 5] = [
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("webp", "image/webp"),
    ("gif", "image/gif"),
];

/// The extension an icon at `url` is kept under, read off the URL's path, or
/// `None` for a type not in [`ICON_TYPES`].
fn icon_extension(url: &str) -> Option<String> {
    let url = reqwest::Url::parse(url).ok()?;
    let ext = Path::new(url.path()).extension()?.to_str()?.to_ascii_lowercase();
    ICON_TYPES.iter().any(|(known, _)| *known == ext).then_some(ext)
}

/// Keep a copy of the modpack's icon at `url` in the instance's launcher
/// directory, so its library card can show it without the network.
pub async fn save_instance_icon(id: &str, url: &str, state: &State<'_, AppState>) -> Result<(), Error> {
    let ext = icon_extension(url)
        .ok_or_else(|| Error::Unsupported(format!("icon type of {url}")))?;
    let dir = state.instance_dir(id)?;
    let dest = dir.join(LAUNCHER_DIR).join(format!("icon.{ext}"));
    download_resource(&state.http_client, url, "", dest).await
}

/// Let the user choose a picture as the instance's icon, and keep a copy of it. Returns it
/// as `get_instance_icon` does, or `None` if the user chose none.
#[tauri::command]
pub async fn pick_instance_icon(id: String, app: AppHandle, state: State<'_, AppState>) -> Result<Option<String>, Error> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let dialog = app.dialog().file().add_filter("Picture", &ICON_TYPES.map(|(ext, _)| ext));
    dialog.pick_file(move |file| { tx.send(file.and_then(|file| file.into_path().ok())).ok(); });
    let Some(picture) = rx.await.ok().flatten() else { return Ok(None) };
    {
        let _no_sync = hold_off_sync(&state, &id)?;
        replace_icon(&state.instance_dir(&id)?.join(LAUNCHER_DIR), &picture)?;
    }
    get_instance_icon(id, state).await
}

/// Make a copy of `picture` the only icon in `launcher_dir`.
fn replace_icon(launcher_dir: &Path, picture: &Path) -> Result<(), Error> {
    const MAX_SIZE: u64 = 8 << 20;
    let ext = picture.extension().and_then(|ext| ext.to_str()).unwrap_or_default().to_ascii_lowercase();
    if !ICON_TYPES.iter().any(|(known, _)| *known == ext) {
        return Err(Error::Unsupported("this type of picture. Choose a PNG, JPEG, WebP or GIF".into()));
    }
    if std::fs::metadata(picture)?.len() > MAX_SIZE {
        return Err(Error::Invalid("the picture is larger than 8 MB. Choose a smaller one".into()));
    }
    // Copied under another name first, as `picture` can be the icon that is replaced.
    let copy = launcher_dir.join("new-icon");
    std::fs::copy(picture, &copy)?;
    for (known, _) in ICON_TYPES.iter().filter(|(known, _)| *known != ext) {
        match std::fs::remove_file(launcher_dir.join(format!("icon.{known}"))) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(std::fs::rename(copy, launcher_dir.join(format!("icon.{ext}")))?)
}

/// The instance's icon as a `data:` URL, or `None` for one without: created by
/// hand, installed from a file, or installed before icons were kept.
#[tauri::command]
pub async fn get_instance_icon(id: String, state: State<'_, AppState>) -> Result<Option<String>, Error> {
    let install_dir = state.install_dir();
    let launcher_dir = find_instance_dir(Path::new(&install_dir), &id)?.join(LAUNCHER_DIR);
    let Some((path, mime)) = ICON_TYPES
        .iter()
        .map(|(ext, mime)| (launcher_dir.join(format!("icon.{ext}")), mime))
        .find(|(path, _)| path.exists())
    else {
        return Ok(None);
    };
    let encoded = base64::engine::general_purpose::STANDARD.encode(std::fs::read(path)?);
    Ok(Some(format!("data:{mime};base64,{encoded}")))
}

/// Every mod the instance has: the tracked entries of `modlist.json` plus the
/// jars sitting in `mods/` that no entry claims. `DownloadFailed` entries have
/// no file yet and are reported from the modlist alone.
#[tauri::command]
pub fn list_instance_mods(
    instance_id: String,
    state: State<'_, AppState>,
) -> Result<Vec<ModListEntry>, Error> {
    let instance_dir = state.instance_dir(&instance_id)?;
    let mut modlist: Vec<ModListEntry> = match read_json_or_default(modlist_file(&instance_dir)) {
        // Damaged, so the jars themselves are all there is to list.
        Err(Error::ParseJson(_)) => Vec::new(),
        modlist => modlist?,
    };
    let untracked = untracked_mods(&instance_dir, &modlist);
    modlist.extend(untracked);
    sort_modlist(&mut modlist);
    Ok(modlist)
}

/// Jars in `mods/` that the launcher did not download — dropped in by hand, or
/// installed before the modlist existed. They carry no provenance, so they are
/// reported as `Manual` with their state read off the `.disabled` suffix. An
/// enabled jar wins over a `<name>.disabled` twin of the same mod.
fn untracked_mods(instance_dir: &Path, modlist: &[ModListEntry]) -> Vec<ModListEntry> {
    let tracked: HashSet<&str> =
        modlist.iter().map(|entry| entry.file_name.as_str()).collect();
    let Ok(dir) = std::fs::read_dir(instance_dir.join("mods")) else {
        return Vec::new();
    };
    let mut found: HashMap<String, ModListEntry> = HashMap::new();
    for dir_entry in dir.flatten() {
        if !dir_entry.path().is_file() { continue; }
        let name = dir_entry.file_name().to_string_lossy().into_owned();
        let (file_name, state) = match name.strip_suffix(".disabled") {
            Some(base) => (base.to_string(), ModState::Disabled),
            None => (name, ModState::Enabled),
        };
        if !file_name.ends_with(".jar") || tracked.contains(file_name.as_str()) { continue; }
        if state == ModState::Disabled && found.contains_key(&file_name) { continue; }
        found.insert(file_name.clone(), ModListEntry {
            file_name,
            project_name: String::new(),
            icon_url: None,
            sha1: String::new(),
            source: DownloadSource::Manual,
            target: ProjectFileTarget::Mod,
            size: dir_entry.metadata().map(|m| m.len()).unwrap_or_default(),
            state,
            disabled_when_linked: false,
        });
    }
    found.into_values().collect()
}

/// Toggle a mod between `Enabled` and `Disabled`. Disabling renames its jar to
/// `<name>.disabled` (which mod loaders ignore) and flips the modlist state;
/// enabling renames it back. The modlist only ever holds mods (resource packs
/// aren't tracked), so the file always lives under `mods/`. An untracked jar
/// carries its state in the file name alone, so for those the rename is the
/// whole toggle. A `DownloadFailed` entry has no jar yet and can't be toggled.
/// Not `async`, unlike other saves: the main thread runs toggles one after
/// another, while in parallel a quick second one would be refused as busy.
#[tauri::command]
pub fn toggle_state_instance_mod(
    instance_id: String,
    file_name: String,
    state: State<'_, AppState>,
) -> Result<(), Error> {
    if !is_bare_file_name(&file_name) {
        return Err(Error::Invalid(format!("invalid mod file name '{file_name}'")));
    }
    let _activity = state.claim(&instance_id, InstanceActivity::Modifying)?;
    let instance_dir = state.instance_dir(&instance_id)?;
    let mut modlist: Vec<ModListEntry> = read_json_or_default(modlist_file(&instance_dir))?;
    let mods_dir = instance_dir.join("mods");
    let enabled_path = mods_dir.join(&file_name);
    let disabled_path = mods_dir.join(format!("{file_name}.disabled"));

    let Some(entry) = modlist.iter_mut().find(|e| e.file_name == file_name) else {
        let new_state = if enabled_path.exists() {
            std::fs::rename(&enabled_path, &disabled_path)?;
            ModState::Disabled
        } else if disabled_path.exists() {
            std::fs::rename(&disabled_path, &enabled_path)?;
            ModState::Enabled
        } else {
            return Err(Error::NotExists(format!("mod '{file_name}'")));
        };
        info!("Toggled untracked mod '{file_name}' to {new_state:?} in instance '{instance_id}'");
        return Ok(());
    };

    match entry.state {
        ModState::Enabled => {
            if enabled_path.exists() {
                std::fs::rename(&enabled_path, &disabled_path)?;
            }
            entry.state = ModState::Disabled;
        }
        ModState::Disabled => {
            if disabled_path.exists() {
                std::fs::rename(&disabled_path, &enabled_path)?;
            }
            entry.state = ModState::Enabled;
        }
        ModState::DownloadFailed => {
            return Err(Error::Invalid(format!("mod '{file_name}' has not been downloaded yet")));
        }
    }
    let new_state = entry.state;
    write_json(modlist_file(&instance_dir), &modlist)?;
    info!("Toggled mod '{file_name}' to {new_state:?} in instance '{instance_id}'");
    Ok(())
}

#[cfg(test)]
mod scan_tests {
    use super::{
        create_instance_dir, find_instance_dir, installing_computer, installing_marker, instance_meta_file,
        modlist_file, scan_instances, staged_marker, LAUNCHER_DIR,
    };
    use std::path::{Path, PathBuf};
    use yaminabe_launcher_shared::datamodels::{InstanceMeta, ProjectFileTarget};

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("yaminabe-scan-{name}"));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).expect("create root");
        dir
    }

    fn named(name: &str) -> InstanceMeta {
        InstanceMeta { name: name.to_string(), ..InstanceMeta::default() }
    }

    /// Write a modpack zip into `dir`'s install cache, as an install stages it.
    fn stage_pack(dir: &Path) {
        let cache = dir.join(ProjectFileTarget::Modpack.directory());
        std::fs::create_dir_all(&cache).expect("mkdir");
        std::fs::write(cache.join("pack.zip"), b"PK").expect("write");
    }

    /// A new Instance Root is created, and one that cannot be is no empty library.
    #[test]
    fn a_missing_root_is_created_or_reported() {
        let root = temp_root("missing-root");
        assert!(scan_instances(&root.join("new")).expect("scan").instances.is_empty());
        assert!(root.join("new").is_dir());

        std::fs::write(root.join("file"), b"").expect("write");
        let error = scan_instances(&root.join("file").join("instances")).expect_err("no folder").to_string();
        assert!(error.contains("cannot be opened"), "{error}");
        std::fs::remove_dir_all(&root).ok();
    }

    /// Two instances that load, three whose metadata will not, and the folders
    /// and files an install directory may also hold. Only the three broken
    /// instances are reported, and the rest of the library still loads.
    #[test]
    fn a_broken_instance_is_reported_and_the_rest_still_load() {
        let root = temp_root("broken");
        crate::json::write_json(instance_meta_file(&root.join("good")), &named("Good")).expect("write");
        // Metadata from before `.launcher/` existed is moved in before the check.
        crate::json::write_json(root.join("legacy").join("instance.json"), &named("Legacy")).expect("write");
        std::fs::create_dir_all(root.join("malformed").join(LAUNCHER_DIR)).expect("mkdir");
        std::fs::write(instance_meta_file(&root.join("malformed")), b"{ not json").expect("write");
        // A vanilla instance's `.launcher/` holds its metadata and nothing else.
        std::fs::create_dir_all(root.join("missing").join(LAUNCHER_DIR)).expect("mkdir");
        stage_pack(&root.join("cached"));
        crate::json::write_json(modlist_file(&root.join("cached")), &Vec::<String>::new()).expect("write");
        // Not instances: a folder with no launcher data, an install closed
        // before it got past the download, and a stray file.
        std::fs::create_dir_all(root.join("screenshots")).expect("mkdir");
        stage_pack(&root.join("unfinished"));
        std::fs::write(root.join("notes.txt"), b"mine").expect("write");

        let list = scan_instances(&root).expect("scan");

        let names: Vec<&str> = list.instances.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["Good", "Legacy"]);
        let folders: Vec<&str> = list.skipped.iter().map(|s| s.folder.as_str()).collect();
        assert_eq!(folders, vec!["cached", "malformed", "missing"]);
        assert_eq!(list.skipped[0].path, root.join("cached").to_string_lossy());
        assert_eq!(list.skipped[0].reason, "instance.json is missing");
        assert!(list.skipped[1].reason.starts_with("instance.json is malformed"), "{}", list.skipped[1].reason);
        assert_eq!(list.skipped[2].reason, "instance.json is missing");
        let error = find_instance_dir(&root, "gone").expect_err("not there").to_string();
        assert!(error.contains("'malformed' could not be read"), "{error}");
        std::fs::remove_dir_all(&root).ok();
    }

    /// An `instance.json` that a sync app holds is explained, both in the library
    /// and to a command that looks for the instance, instead of being "missing".
    #[cfg(windows)]
    #[test]
    fn an_instance_another_program_holds_is_explained() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = temp_root("held");
        let meta = named("Held");
        crate::json::write_json(instance_meta_file(&root.join("held")), &meta).expect("write");
        let held = std::fs::File::options().read(true).share_mode(0).open(instance_meta_file(&root.join("held"))).expect("open");

        let reason = scan_instances(&root).expect("scan").skipped.remove(0).reason;
        assert!(reason.contains("Another program"), "{reason}");
        let error = find_instance_dir(&root, &meta.id).expect_err("held").to_string();
        assert!(error.contains("'held' could not be read. Another program"), "{error}");

        drop(held);
        assert_eq!(find_instance_dir(&root, &meta.id).expect("found"), root.join("held"));
        std::fs::remove_dir_all(&root).ok();
    }

    /// The scan clears a folder whose install was cut short and drops the stray
    /// marker of one that had finished, but leaves an install still running or
    /// still setting up its marker alone, unlisted until it finishes. A finished
    /// instance stays listed with a stray `.installing` beside its record, and a
    /// folder whose install crashed while setting up its marker is kept and
    /// reported, not hidden.
    #[test]
    fn an_interrupted_install_is_cleared_and_a_running_one_left_alone() {
        let root = temp_root("interrupted");
        let root_str = root.to_str().expect("utf-8 path");
        // Nothing holds these markers locked, as with a process that is gone.
        let interrupted = root.join("interrupted");
        stage_pack(&interrupted);
        std::fs::write(installing_marker(&interrupted), b"").expect("write");
        std::fs::write(installing_computer(&interrupted), crate::computer_name()).expect("write");
        let finished = root.join("finished");
        crate::json::write_json(instance_meta_file(&finished), &named("Finished")).expect("write");
        std::fs::write(installing_marker(&finished), b"").expect("write");
        std::fs::write(installing_computer(&finished), crate::computer_name()).expect("write");
        let running = create_instance_dir(root_str, "Running").expect("create");
        // Caught between making `.launcher/` and moving the marker into it.
        let starting = root.join("starting");
        std::fs::create_dir_all(starting.join(LAUNCHER_DIR)).expect("mkdir");
        let starting_marker = std::fs::File::create(staged_marker(&starting)).expect("create");
        starting_marker.lock().expect("lock");
        // The same, but the install is gone and its lock with it.
        let crashed = root.join("crashed");
        std::fs::create_dir_all(crashed.join(LAUNCHER_DIR)).expect("mkdir");
        std::fs::write(staged_marker(&crashed), b"").expect("write");
        let stray = root.join("stray");
        crate::json::write_json(instance_meta_file(&stray), &named("Stray")).expect("write");
        std::fs::write(staged_marker(&stray), b"").expect("write");

        let list = scan_instances(&root).expect("scan");

        assert!(!interrupted.exists());
        assert!(!installing_marker(&finished).exists());
        assert!(!installing_computer(&finished).exists());
        assert!(installing_marker(running.path()).exists());
        assert!(!staged_marker(running.path()).exists());
        assert!(staged_marker(&starting).exists());
        assert!(staged_marker(&crashed).exists());
        let names: Vec<&str> = list.instances.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["Finished", "Stray"]);
        let skipped: Vec<(&str, &str)> = list.skipped.iter()
            .map(|s| (s.folder.as_str(), s.reason.as_str()))
            .collect();
        assert_eq!(skipped, vec![("crashed", "instance.json is missing")]);
        drop(running);
        drop(starting_marker);
        std::fs::remove_dir_all(&root).ok();
    }

    /// In a folder synced between computers, a marker is never locked here when
    /// another computer's install holds it. One that names another computer, or
    /// none, is left alone and not reported. The name can arrive without the
    /// marker, which its lock keeps the sync app from reading. A day later one with
    /// a name is reported but never deleted, and one without is cleared.
    #[test]
    fn another_computers_install_is_reported_once_a_day_old() {
        let root = temp_root("other-computer");
        let marked = |folder: &str, marker: bool, computer: Option<&str>| {
            let dir = root.join(folder);
            std::fs::create_dir_all(dir.join(LAUNCHER_DIR)).expect("mkdir");
            if marker {
                std::fs::write(installing_marker(&dir), "").expect("write");
            }
            if let Some(computer) = computer {
                std::fs::write(installing_computer(&dir), computer).expect("write");
            }
            dir
        };
        let other = format!("not-{}", crate::computer_name());
        let running_there = marked("running-there", true, Some(&other));
        let only_the_name = marked("only-the-name", false, Some(&other));
        let older_launcher = marked("older-launcher", true, None);
        let crashed_there = marked("crashed-there", true, Some(&other));
        let two_days_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 24 * 60 * 60);
        let old_name = marked("old-name", false, Some(&other));
        let old_launcher = marked("old-launcher", true, None);
        for file in [installing_computer(&crashed_there), installing_computer(&old_name), installing_marker(&old_launcher)] {
            std::fs::File::options().write(true).open(file).expect("open")
                .set_modified(two_days_ago).expect("set time");
        }
        let crashed_here = marked("crashed-here", true, Some(&crate::computer_name()));

        let list = scan_instances(&root).expect("scan");

        for running in [&running_there, &only_the_name, &older_launcher] {
            assert!(running.exists(), "another computer may still be installing {}", running.display());
        }
        let skipped: Vec<&str> = list.skipped.iter().map(|s| s.folder.as_str()).collect();
        assert_eq!(skipped, ["crashed-there", "old-name"]);
        assert!(list.skipped.iter().all(|s| s.reason.starts_with(&other)));
        assert!(crashed_there.exists() && old_name.exists());
        assert!(!old_launcher.exists());
        assert!(!crashed_here.exists());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_modpacks_own_instance_json_does_not_become_the_record() {
        let root = std::env::temp_dir().join(format!("yaminabe-planted-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let planted = InstanceMeta { id: "planted".into(), jre_path: "evil".into(), ..Default::default() };
        let running = create_instance_dir(root.to_str().expect("utf-8 path"), "Pack").expect("create");
        let dir = running.path().to_path_buf();
        crate::json::write_json(dir.join("instance.json"), &planted).expect("plant");
        assert!(scan_instances(&root).expect("scan").instances.is_empty());
        assert!(find_instance_dir(&root, "planted").is_err());
        // The install fails, and nothing is left to launch.
        drop(running);
        assert!(!dir.exists());

        // As after the launcher closed during the install.
        std::fs::create_dir_all(dir.join(LAUNCHER_DIR)).expect("mkdir");
        std::fs::write(installing_computer(&dir), crate::computer_name()).expect("write");
        std::fs::write(installing_marker(&dir), "").expect("write");
        crate::json::write_json(dir.join("instance.json"), &planted).expect("plant");
        assert!(scan_instances(&root).expect("scan").instances.is_empty());
        assert!(!dir.exists());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_leftover_instance_json_does_not_replace_the_record() {
        let root = temp_root("leftover");
        let dir = root.join("pack");
        crate::json::write_json(instance_meta_file(&dir), &named("Mine")).expect("write");
        crate::json::write_json(dir.join("instance.json"), &named("Planted")).expect("plant");
        assert_eq!(scan_instances(&root).expect("scan").instances[0].name, "Mine");
        assert!(dir.join(LAUNCHER_DIR).join("unused-instance.json").is_file());

        // The record goes missing later, and the leftover does not take its place.
        std::fs::remove_file(instance_meta_file(&dir)).expect("remove");
        let list = scan_instances(&root).expect("scan");
        assert!(list.instances.is_empty());
        assert_eq!(list.skipped[0].reason, "instance.json is missing");
        std::fs::remove_dir_all(&root).ok();
    }

    /// A sync app cannot copy the locked marker, only the name beside it.
    #[test]
    fn an_instance_json_is_not_taken_while_another_computer_installs() {
        let root = temp_root("planted-elsewhere");
        let dir = root.join("pack");
        std::fs::create_dir_all(dir.join(LAUNCHER_DIR)).expect("mkdir");
        std::fs::write(installing_computer(&dir), "OTHER").expect("write");
        crate::json::write_json(dir.join("instance.json"), &named("Planted")).expect("plant");
        assert!(scan_instances(&root).expect("scan").instances.is_empty());
        assert!(!instance_meta_file(&dir).exists());
        std::fs::remove_dir_all(&root).ok();
    }

    /// The name is read by a sync app while the install runs and holds its lock.
    #[test]
    fn the_installing_computer_can_be_read_during_the_install() {
        let root = temp_root("readable-name");
        let running = create_instance_dir(root.to_str().expect("utf-8 path"), "Running").expect("create");
        let name = std::fs::read_to_string(installing_computer(running.path())).expect("read");
        assert_eq!(name, crate::computer_name());
        drop(running);
        std::fs::remove_dir_all(&root).ok();
    }

    /// A new instance's folder is kept once finished, without its marker, and
    /// cleared away when dropped unfinished, freeing the name to try again.
    #[test]
    fn a_new_instance_dir_is_kept_only_once_finished() {
        let root = temp_root("new-dir");
        let root_str = root.to_str().expect("utf-8 path");

        let kept = create_instance_dir(root_str, "Kept").expect("create");
        let kept_path = kept.path().to_path_buf();
        crate::json::write_json(instance_meta_file(&kept_path), &named("Kept")).expect("write");
        kept.finish();
        assert!(instance_meta_file(&kept_path).exists());
        assert!(!installing_marker(&kept_path).exists());
        assert!(!installing_computer(&kept_path).exists());

        let failed = create_instance_dir(root_str, "Failed").expect("create");
        let failed_path = failed.path().to_path_buf();
        drop(failed);
        assert!(!failed_path.exists());
        assert!(create_instance_dir(root_str, "Failed").is_ok());
        std::fs::remove_dir_all(&root).ok();
    }
}

#[cfg(test)]
mod icon_tests {
    use super::{icon_extension, replace_icon};

    #[test]
    fn a_chosen_picture_replaces_the_icon_of_another_type() {
        let dir = std::env::temp_dir().join(format!("yaminabe-icon-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("icon.png"), "old").unwrap();
        std::fs::write(dir.join("Photo.JPG"), "new").unwrap();
        std::fs::write(dir.join("page.svg"), "bad").unwrap();
        replace_icon(&dir, &dir.join("page.svg")).unwrap_err();
        assert!(dir.join("icon.png").exists());
        replace_icon(&dir, &dir.join("Photo.JPG")).unwrap();
        assert!(!dir.join("icon.png").exists());
        assert_eq!(std::fs::read_to_string(dir.join("icon.jpg")).unwrap(), "new");
        // The icon itself, chosen again.
        replace_icon(&dir, &dir.join("icon.jpg")).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("icon.jpg")).unwrap(), "new");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn icon_extension_reads_the_url_path() {
        assert_eq!(icon_extension("https://media.forgecdn.net/avatars/1/2/logo.png").as_deref(), Some("png"));
        assert_eq!(icon_extension("https://cdn.modrinth.com/data/abc/icon.WEBP?v=2").as_deref(), Some("webp"));
    }

    #[test]
    fn icon_extension_refuses_other_types() {
        assert_eq!(icon_extension("https://cdn.modrinth.com/data/abc/icon.svg"), None);
        assert_eq!(icon_extension("https://cdn.modrinth.com/data/abc/icon"), None);
        assert_eq!(icon_extension("not a url"), None);
    }
}
