use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use log::{info, warn};
use serde::{Deserialize, Serialize};
use yaminabe_launcher_shared::datamodels::{
    CloudInstance, InstanceMeta, OTHER_FILES, SyncChoice, SyncFolder, SyncOutcome, SyncSettings,
};
use yaminabe_launcher_shared::error::Error;
use super::drive::Target;
use super::registry::{ArchiveRef, CloudFolder, Manifest, archive_name};
use crate::archive::{self, Archive, is_instance_record, is_plain_name};
use crate::commands::instance::{LAUNCHER_DIR, instance_meta_file, is_launcher_dir};
use crate::commands::launch::now_ms;
use crate::http_utils::sha1_hex;
use crate::json::{read_json, read_json_or_default, replace_file, write_json};

/// What an instance syncs until the user chooses otherwise: the folders that
/// Minecraft and its mod loaders know by name, and the files beside them.
const DEFAULT_FOLDERS: [&str; 8] =
    ["saves", "mods", "config", "resourcepacks", "shaderpacks", "screenshots", "options.txt", OTHER_FILES];

/// Of these, what a modpack's own download brings to each computer.
const FROM_PACK: [&str; 2] = ["mods", "resourcepacks"];

/// The same up to 1.7.1, where [`OTHER_FILES`] also stood for all other folders.
const OLD_DEFAULT_FOLDERS: [&str; 7] =
    ["saves", "config", "mods", "resourcepacks", "shaderpacks", "options.txt", OTHER_FILES];

/// What no other computer has a use for, so it is not offered. The launcher
/// itself moves an `instance.json` away.
const NEVER_SYNCED: [&str; 6] = ["logs", "crash-reports", ".cache", ".mixin.out", ".fabric", "instance.json"];

/// All of these are in `.launcher/`, so on the instance's drive, where moving a
/// folder is one step.
const STATE_FILE: &str = "sync.json";
/// Files on their way up or down. Worthless after a sync that failed.
const STAGING_DIR: &str = "sync-staging";
/// A download that is complete, and is being swapped with the instance's files.
const READY_DIR: &str = "sync-ready";
/// What the last download replaced.
const BACKUP_DIR: &str = "sync-backup";

const SWAP_FILE: &str = "swap.json";

/// The launcher's records of the files that the mods and the modpack brought.
const MOD_RECORDS: [&str; 3] = ["modlist.json", "pack_files.json", "untracked_files.json"];

/// How long a launch waits for each answer of the cloud. A download it then
/// starts may take longer.
pub const LAUNCH_ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// Gets each step of a sync, in words for the user.
pub type Report<'a> = dyn Fn(&str) + Send + Sync + 'a;

/// What this computer knows about an instance's sync.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SyncState {
    /// Whether the user switched this instance's sync on or off. Without a choice
    /// the launcher's setting for all instances counts.
    enabled: Option<bool>,
    /// The files and folders to sync, once the user chose them or they were
    /// synced. With [`OTHER_FILES`] also the names of those files at the last
    /// sync, so that one deleted since is known.
    folders: Option<Vec<String>>,
    /// The revision this computer last had in common with the cloud.
    synced: Option<Revision>,
    /// One being published. It becomes `synced` if the cloud turns out to have
    /// it, as after a crash in between.
    publishing: Option<Revision>,
    /// Whether this computer still has to download the modpack's version that
    /// the instance came with, as its mods are not synced.
    #[serde(default)]
    pack_missing: bool,
}

impl SyncState {
    /// The files and folders of the instance `meta` to sync. `excluded` is the
    /// launcher's setting.
    fn folders(&self, meta: &InstanceMeta, excluded: &[String]) -> Vec<String> {
        self.folders.clone().unwrap_or_else(|| {
            let is_excluded = |name: &str| {
                excluded.iter().any(|e| e.eq_ignore_ascii_case(name))
                    || (meta.origin.is_managed() && FROM_PACK.contains(&name))
            };
            DEFAULT_FOLDERS.iter().filter(|name| !is_excluded(name)).map(|name| name.to_string()).collect()
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Revision {
    manifest: Manifest,
    /// The state of each synced path that exists, by which a change is noticed.
    fingerprints: Fingerprints,
}

type Fingerprints = BTreeMap<String, String>;

impl Revision {
    /// The archive of `path`, if `path` is still as it was in this revision.
    fn unchanged(&self, path: &str, current: &Fingerprints) -> Option<&ArchiveRef> {
        let same = current.contains_key(path) && self.fingerprints.get(path) == current.get(path);
        archive_of(&self.manifest, path).filter(|_| same)
    }
}

fn archive_of<'a>(manifest: &'a Manifest, path: &str) -> Option<&'a ArchiveRef> {
    manifest.archives.iter().find(|a| a.path == path)
}

/// What a finished download still has to do. Kept beside it, so that a swap cut
/// short by a crash can be finished. `new/` also holds the state to save.
#[derive(Serialize, Deserialize)]
struct Swap {
    /// Paths that `new/` holds.
    replaced: Vec<String>,
    /// Paths that the revision no longer has.
    removed: Vec<String>,
}

#[derive(Debug, PartialEq)]
enum Step<'a> {
    Nothing,
    Upload,
    Download(&'a Manifest),
    Ask,
}

/// Choose what to do, given whether this computer changed something and the
/// cloud's newest revision, of which there are several after uploads at once.
fn decide<'a>(
    synced: Option<&Manifest>,
    changed: bool,
    newest: &'a [Manifest],
    keep: Option<&SyncChoice>,
) -> Step<'a> {
    let in_step = matches!(newest, [only] if Some(only) == synced);
    if in_step && !changed {
        return Step::Nothing;
    }
    // Another computer may have uploaded since the question, which is then asked again.
    match keep {
        Some(SyncChoice::Here(shown)) => {
            let known = newest.iter().all(|m| Some(m) == synced || shown.contains(&m.instance));
            return if known { Step::Upload } else { Step::Ask };
        }
        Some(SyncChoice::Cloud(chosen)) => {
            return newest.iter().find(|m| m.instance == *chosen).map_or(Step::Ask, Step::Download);
        }
        None => {}
    }
    match newest {
        // Never uploaded, or the user deleted it in Google Drive.
        [] => Step::Upload,
        _ if in_step => Step::Upload,
        // An older one than before is Google not showing the newest yet, or the
        // user having deleted that.
        [only] if !changed && synced.is_some_and(|s| s.instance.revision < only.instance.revision) => Step::Download(only),
        _ => Step::Ask,
    }
}

/// Bring an instance and the cloud in step. The caller holds the instance's
/// activity slot. `keep` answers an earlier [`SyncOutcome::Conflict`]. With
/// `launching`, changes made only here wait for a later sync, as uploading them
/// would hold up the game, and count as up to date. `excluded` is the launcher's
/// setting.
pub async fn sync(
    cloud: &CloudFolder<'_>,
    instance_dir: &Path,
    excluded: &[String],
    keep: Option<&SyncChoice>,
    launching: bool,
    report: &Report<'_>,
) -> Result<SyncOutcome, Error> {
    let dir = instance_dir.to_path_buf();
    blocking(move || {
        finish_swap(&dir)?;
        clear_staging(&dir.join(LAUNCHER_DIR))
    })
    .await?;
    let outcome = sync_instance(cloud, instance_dir, excluded, keep, launching, report).await;
    let launcher = instance_dir.join(LAUNCHER_DIR);
    if let Err(e) = blocking(move || clear_staging(&launcher)).await {
        warn!("cannot remove what a sync left behind: {e}");
    }
    outcome
}

/// Do `work` in the cloud, but give up after `limit`, before all the repeats.
pub async fn answer_within<T>(limit: Duration, work: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
    let answer = tokio::time::timeout(limit, work).await;
    answer.unwrap_or_else(|_| Err(Error::Cloud("it did not answer in time.".into())))
}

/// Download an instance this computer does not have into its new folder `dir`,
/// and keep it synced. `ram_mb` is the memory it gets here.
pub async fn download_new(
    cloud: &CloudFolder<'_>,
    id: &str,
    dir: &Path,
    ram_mb: u32,
    report: &Report<'_>,
) -> Result<(), Error> {
    // Of several after uploads at once, the next sync asks which to keep.
    let manifest = cloud.newest(id).await?.into_iter().max_by_key(|m| m.instance.synced_at);
    let manifest = manifest.ok_or_else(|| Error::Cloud("this instance is not there any more.".into()))?;
    check_manifest(&manifest, id)?;
    let own = InstanceMeta { id: id.to_string(), ram_mb, ..Default::default() };
    let state = SyncState { enabled: Some(true), ..Default::default() };
    download(cloud, dir, &own, &state, &Fingerprints::new(), &manifest, report).await?;
    Ok(())
}

/// Whether the instance in `dir` is synced. `sync_all` is the launcher's setting.
pub fn is_enabled(dir: &Path, sync_all: bool) -> Result<bool, Error> {
    Ok(load_state(dir)?.enabled.unwrap_or(sync_all))
}

/// Whether the instance in `dir` is synced, and then whether the `cloud` has a
/// newer revision of it. What changed here is not looked for, as that takes long.
pub fn is_cloud_newer(dir: &Path, sync_all: bool, cloud: &CloudInstance) -> Result<Option<bool>, Error> {
    let state = load_state(dir)?;
    let newer = state.synced.is_none_or(|synced| synced.manifest.instance.revision < cloud.revision);
    Ok(state.enabled.unwrap_or(sync_all).then_some(newer))
}

async fn sync_instance(
    cloud: &CloudFolder<'_>,
    dir: &Path,
    excluded: &[String],
    keep: Option<&SyncChoice>,
    launching: bool,
    report: &Report<'_>,
) -> Result<SyncOutcome, Error> {
    let meta: InstanceMeta = read_json(instance_meta_file(dir))?;
    let mut state = load_state(dir)?;
    let limit = if launching { LAUNCH_ANSWER_TIMEOUT } else { Duration::MAX };
    let newest = answer_within(limit, cloud.newest(&meta.id)).await?;
    // Another computer may have uploaded a later one since.
    if let Some(p) = &state.publishing
        && (newest.contains(&p.manifest) || answer_within(limit, cloud.has(&p.manifest)).await?)
    {
        state.synced = state.publishing.take();
        save_state(dir, &state)?;
        if let [only] = &newest[..] {
            answer_within(limit, cloud.save_entry(&only.instance)).await?;
        }
    }

    let mut folders = without_links(dir, state.folders(&meta, excluded));
    if has(&folders, OTHER_FILES) {
        folders.extend(other_files(dir)?);
        let mut seen = HashSet::new();
        folders.retain(|name| seen.insert(name.to_lowercase()));
        in_order(&mut folders);
    }
    let mut paths = synced_paths(&folders);
    for manifest in &newest {
        check_manifest(manifest, &meta.id)?;
        paths.extend(synced_paths(&without_links(dir, manifest.instance.folders.clone())));
        // Also those that only this computer has, or a download would mix them in unasked.
        if has(&manifest.instance.folders, OTHER_FILES) {
            let mut there = other_files(dir)?;
            there.retain(|name| !paths.iter().any(|path| path.eq_ignore_ascii_case(name)));
            paths.extend(there);
        }
    }
    let current = {
        let (dir, paths, with_mods) = (dir.to_path_buf(), paths.clone(), has(&folders, "mods"));
        blocking(move || fingerprints(&dir, &paths, with_mods)).await?
    };
    // A folder new in the cloud also counts as changed if this computer has one.
    let changed = state.synced.as_ref().is_none_or(|synced| {
        synced_paths(&synced.manifest.instance.folders) != synced_paths(&folders)
            || has(&synced.manifest.instance.folders, OTHER_FILES) != has(&folders, OTHER_FILES)
            || paths.iter().any(|path| current.get(path) != synced.fingerprints.get(path))
    });
    state.folders = Some(folders);

    match decide(state.synced.as_ref().map(|s| &s.manifest), changed, &newest, keep) {
        Step::Nothing => Ok(SyncOutcome::UpToDate),
        Step::Ask => Ok(conflict(&newest, &state)),
        // One the user chose is uploaded, or the question would come back.
        Step::Upload if launching && keep.is_none() => Ok(SyncOutcome::UpToDate),
        Step::Upload => {
            // It stays if the upload breaks off, as this computer then has what the others lack.
            if let Err(e) = cloud.set_uploading(&meta.id, &crate::computer_name(), true).await {
                warn!("cannot tell other computers that '{}' is being uploaded: {e}", meta.name);
            }
            let work = async {
                let revision = upload(cloud, dir, &meta, &state, &current, &newest, report).await?;
                publish(cloud, dir, &mut state, revision).await
            };
            if cloud.locked(&meta.id, &crate::computer_name(), work).await? {
                return Ok(SyncOutcome::Uploaded);
            }
            Ok(conflict(&cloud.newest(&meta.id).await?, &state))
        }
        Step::Download(manifest) => {
            let mut state = download(cloud, dir, &meta, &state, &current, manifest, report).await?;
            // An upload that broke off earlier is given up for this version.
            let computer = crate::computer_name();
            let settled = cloud.set_uploading(&meta.id, &computer, false);
            if let Err(e) = answer_within(limit, settled).await {
                warn!("cannot tell other computers that '{}' is not being uploaded: {e}", meta.name);
            }
            if newest.len() > 1 {
                // Published again as the only newest one, so that no other
                // computer has to choose as well.
                let mut revision = state.synced.clone().expect("a download sets it");
                revision.manifest.instance = CloudInstance {
                    revision: manifest.instance.revision + 1,
                    synced_at: now_ms(),
                    synced_by: crate::computer_name(),
                    ..manifest.instance.clone()
                };
                let work = publish(cloud, dir, &mut state, revision);
                // The files are swapped in already, so this is no failure. The next sync asks again.
                match cloud.locked(&meta.id, &crate::computer_name(), work).await {
                    Ok(true) => {}
                    Ok(false) => warn!("another computer has uploaded '{}' meanwhile", meta.name),
                    Err(e) => warn!("cannot make the chosen version of '{}' the only one: {e}", meta.name),
                }
            }
            Ok(SyncOutcome::Downloaded)
        }
    }
}

/// The question for the user, without the revision this computer has itself.
fn conflict(newest: &[Manifest], state: &SyncState) -> SyncOutcome {
    let own = [&state.synced, &state.publishing].map(|r| r.as_ref().map(|r| &r.manifest));
    SyncOutcome::Conflict(newest.iter().filter(|m| !own.contains(&Some(*m))).map(|m| m.instance.clone()).collect())
}

fn state_path() -> String {
    format!("{LAUNCHER_DIR}/{STATE_FILE}")
}

fn state_file(dir: &Path) -> std::path::PathBuf {
    dir.join(state_path())
}

fn load_state(dir: &Path) -> Result<SyncState, Error> {
    let state = read_json_or_default(state_file(dir)).and_then(|mut state: SyncState| {
        if let Some(folders) = &state.folders {
            check_folders(folders)?;
            // Never synced, so this is only what 1.7.1 began with.
            if *folders == OLD_DEFAULT_FOLDERS && state.synced.is_none() && state.publishing.is_none() {
                state.folders = None;
            }
        }
        Ok(state)
    });
    match state {
        // As if never synced, which asks before it replaces anything.
        Err(e @ (Error::ParseJson(_) | Error::Invalid(_))) => {
            warn!("the sync state of {} is damaged: {e}", dir.display());
            Ok(SyncState::default())
        }
        state => state,
    }
}

fn save_state(dir: &Path, state: &SyncState) -> Result<(), Error> {
    write_json(state_file(dir), state)
}

/// Whether and what an instance syncs. `sync_all` and `excluded` are the
/// launcher's settings.
pub fn settings(dir: &Path, sync_all: bool, excluded: &[String]) -> Result<SyncSettings, Error> {
    let state = load_state(dir)?;
    let chosen = state.folders(&read_json(instance_meta_file(dir))?, excluded);
    let mut names = chosen.clone();
    names.extend(DEFAULT_FOLDERS.map(String::from));
    names.extend(folders_in(dir)?);
    let others = other_files(dir)?;
    names.retain(|name| !others.contains(name));
    // The chosen names come first, so a folder in another case is not a second one.
    let mut seen = HashSet::new();
    names.retain(|name| seen.insert(name.to_lowercase()));
    in_order(&mut names);
    // For the user the rest comes last.
    names.sort_by_key(|name| name == OTHER_FILES);
    let mut others_size = None;
    for name in &others {
        *others_size.get_or_insert(0) += size(&dir.join(name))?.unwrap_or(0);
    }
    let folders = names
        .into_iter()
        .map(|name| {
            let link = is_link(&dir.join(&name));
            let size = match name.as_str() {
                OTHER_FILES => others_size,
                _ if link => None,
                name => size(&dir.join(name))?,
            };
            Ok(SyncFolder { chosen: !link && chosen.contains(&name), link, size, name })
        })
        .collect::<Result<_, Error>>()?;
    let last = state.synced.map(|s| s.manifest.instance);
    Ok(SyncSettings { enabled: state.enabled.unwrap_or(sync_all), folders, last })
}

/// Whether the modpack of the instance in `dir` is still to be downloaded. Its
/// worlds would lose what the missing mods brought.
pub fn is_pack_missing(dir: &Path) -> Result<bool, Error> {
    Ok(load_state(dir)?.pack_missing)
}

/// Note that the modpack of the instance in `dir` is downloaded.
pub fn pack_arrived(dir: &Path) -> Result<(), Error> {
    let state = load_state(dir)?;
    if state.pack_missing { save_state(dir, &SyncState { pack_missing: false, ..state }) } else { Ok(()) }
}

/// The files and folders that the instance in `dir` had at its last sync.
pub fn synced_folders(dir: &Path) -> Result<Vec<String>, Error> {
    Ok(load_state(dir)?.folders.unwrap_or_default())
}

/// Save what `Some` holds. Switching the sync off leaves the cloud's copy.
pub fn save_settings(dir: &Path, enabled: Option<bool>, folders: Option<Vec<String>>) -> Result<(), Error> {
    let mut state = load_state(dir)?;
    if enabled.is_some() {
        state.enabled = enabled;
    }
    if let Some(mut folders) = folders {
        check_folders(&folders)?;
        in_order(&mut folders);
        state.folders = Some(folders);
    }
    save_state(dir, &state)
}

/// The names in `dir` of the kind that `wanted` says, without what is never synced.
fn names_in(dir: &Path, wanted: impl Fn(fs::FileType) -> bool) -> Result<Vec<String>, Error> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let never = NEVER_SYNCED.iter().any(|never| never.eq_ignore_ascii_case(&name));
        if !never && is_plain_name(&name) && !is_launcher_dir(&name) && wanted(entry.file_type()?) {
            names.push(name);
        }
    }
    Ok(names)
}

/// The folders in `dir` that the user can choose to sync, and the links.
fn folders_in(dir: &Path) -> Result<Vec<String>, Error> {
    names_in(dir, |kind| !kind.is_file())
}

/// The names of the instance's [`OTHER_FILES`]. Logs, as Java writes one when it
/// crashes, are of no use elsewhere.
fn other_files(dir: &Path) -> Result<Vec<String>, Error> {
    let mut names = names_in(dir, |kind| kind.is_file())?;
    names.retain(|name| {
        let is_known = DEFAULT_FOLDERS.iter().any(|known| known.eq_ignore_ascii_case(name));
        !is_known && !name.to_ascii_lowercase().ends_with(".log")
    });
    Ok(names)
}

/// Whether `path` leads elsewhere, also as a junction on Windows.
fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_symlink())
}

/// Leave out what is a link here: it leads to files that are not the instance's,
/// so they are neither uploaded nor replaced.
fn without_links(dir: &Path, mut folders: Vec<String>) -> Vec<String> {
    folders.retain(|name| !is_link(&dir.join(name)));
    folders
}

fn has(folders: &[String], name: &str) -> bool {
    folders.iter().any(|f| f == name)
}

/// The usual folders first, then by name. Always the same order, as another one
/// would count as a change.
fn in_order(names: &mut [String]) {
    names.sort_by_key(|name| (DEFAULT_FOLDERS.iter().position(|d| d == name).unwrap_or(usize::MAX), name.clone()));
}

/// The bytes in a file or folder, without what a link in it leads to.
fn size(path: &Path) -> Result<Option<u64>, Error> {
    let meta = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        meta => meta?,
    };
    if !meta.is_dir() {
        return Ok(Some(meta.len()));
    }
    let mut total = 0;
    for entry in fs::read_dir(path)? {
        total += size(&entry?.path())?.unwrap_or(0);
    }
    Ok(Some(total))
}

/// The folders to sync, and always the launcher's record of the instance.
fn synced_paths(folders: &[String]) -> BTreeSet<String> {
    folders.iter().filter(|f| *f != OTHER_FILES).cloned().chain([LAUNCHER_DIR.to_string()]).collect()
}

/// Refuse a manifest that is not about the instance `id`.
fn check_manifest(manifest: &Manifest, id: &str) -> Result<(), Error> {
    if manifest.instance.id != id {
        return Err(Error::Invalid(format!("the cloud's copy belongs to another instance, '{}'", manifest.instance.name)));
    }
    check_folders(&manifest.instance.folders)
}

/// Refuse folders that would lead out of the instance, into the
/// launcher's own folder, or to the same place twice.
pub fn check_folders(folders: &[String]) -> Result<(), Error> {
    let mut seen = HashSet::new();
    let is_bad = |f: &str| f != OTHER_FILES && (!is_plain_name(f) || is_launcher_dir(f));
    match folders.iter().find(|f| is_bad(f) || !seen.insert(f.to_lowercase())) {
        Some(folder) => Err(Error::Invalid(format!("the list of folders to sync holds '{folder}'"))),
        None => Ok(()),
    }
}

/// Whether a swap may touch `path`: a file or folder of the instance, or one of
/// the launcher's records.
fn is_swap_path(path: &str) -> bool {
    match path.split_once('/') {
        Some((dir, record)) => dir == LAUNCHER_DIR && is_plain_name(record) && is_instance_record(record),
        None => is_plain_name(path) && !is_launcher_dir(path),
    }
}

/// Upload what changed. The result does not count until it is published.
async fn upload(
    cloud: &CloudFolder<'_>,
    dir: &Path,
    meta: &InstanceMeta,
    state: &SyncState,
    current: &Fingerprints,
    newest: &[Manifest],
    report: &Report<'_>,
) -> Result<Revision, Error> {
    let synced = state.synced.as_ref();
    let last = newest.iter().chain(synced.map(|s| &s.manifest)).map(|m| m.instance.revision).max();
    let revision = last.unwrap_or(0) + 1;
    let folder = cloud.instance_folder(&meta.id).await?;
    let mut archives = Vec::new();
    let mut fingerprints = Fingerprints::new();
    let folders = state.folders.clone().unwrap_or_default();
    for path in synced_paths(&folders) {
        let Some(fingerprint) = current.get(&path) else { continue };
        // Only the newest revision's archives are sure not to be cleaned away.
        let known = synced
            .and_then(|s| s.unchanged(&path, current))
            .filter(|known| newest.iter().any(|m| m.archives.contains(known)));
        archives.push(match known {
            Some(known) => known.clone(),
            None => upload_path(cloud, dir, &folder, &path, revision, report).await?,
        });
        fingerprints.insert(path, fingerprint.clone());
    }
    let instance = CloudInstance {
        id: meta.id.clone(),
        name: meta.name.clone(),
        game_version: meta.game_version.clone(),
        mod_loader: meta.mod_loader.clone(),
        folders,
        revision,
        synced_at: now_ms(),
        synced_by: crate::computer_name(),
    };
    Ok(Revision { manifest: Manifest::new(instance, archives), fingerprints })
}

async fn upload_path(
    cloud: &CloudFolder<'_>,
    dir: &Path,
    folder: &str,
    path: &str,
    revision: u64,
    report: &Report<'_>,
) -> Result<ArchiveRef, Error> {
    report(&format!("Packing {}", label(path)));
    let staging = dir.join(LAUNCHER_DIR).join(STAGING_DIR);
    let packed = staging.join("upload.tar.gz");
    let Archive { size, sha1 } = {
        let (dir, path, packed) = (dir.to_path_buf(), path.to_string(), packed.clone());
        blocking(move || {
            fs::create_dir_all(&staging)?;
            archive::pack(&dir, &path, &packed)
        })
        .await?
    };
    // Without the dot, as some systems hide such files.
    let name = archive_name(path.trim_start_matches('.'), revision);
    let mut file = tokio::fs::File::open(&packed).await?;
    let progress = percent(report, format!("Uploading {}", label(path)), size);
    let uploaded = cloud.drive.upload(Target::New { folder, name: &name }, &mut file, size, &sha1, progress).await?;
    drop(file);
    tokio::fs::remove_file(&packed).await?;
    Ok(ArchiveRef { path: path.to_string(), file_id: uploaded.id, size, sha1 })
}

/// Make an uploaded revision count. `false` is a conflict.
async fn publish(cloud: &CloudFolder<'_>, dir: &Path, state: &mut SyncState, revision: Revision) -> Result<bool, Error> {
    let manifest = revision.manifest.clone();
    state.publishing = Some(revision);
    save_state(dir, state)?;
    if !cloud.publish(&manifest).await? {
        return Ok(false);
    }
    state.synced = state.publishing.take();
    save_state(dir, state)?;
    if let Err(e) = cloud.clean(&manifest.instance.id).await {
        warn!("cannot delete old revisions of '{}': {e}", manifest.instance.name);
    }
    Ok(true)
}

/// Download what `manifest` has different, then swap it in. Until all of it has
/// arrived, the instance stays as it is. `own` has this computer's settings.
async fn download(
    cloud: &CloudFolder<'_>,
    dir: &Path,
    own: &InstanceMeta,
    state: &SyncState,
    current: &Fingerprints,
    manifest: &Manifest,
    report: &Report<'_>,
) -> Result<SyncState, Error> {
    if archive_of(manifest, LAUNCHER_DIR).is_none() {
        return Err(Error::Invalid("the cloud's revision has no instance settings".into()));
    }
    let staging = dir.join(LAUNCHER_DIR).join(STAGING_DIR);
    let new = staging.join("new");
    fs::create_dir_all(&new)?;
    let mut fingerprints = Fingerprints::new();
    let (mut replaced, mut removed) = (Vec::new(), Vec::new());
    let folders = without_links(dir, manifest.instance.folders.clone());
    if has(&folders, OTHER_FILES) {
        // The next sync would upload what is only here, although not chosen.
        let only_here = |name: &String| current.contains_key(name) && !folders.iter().any(|f| f.eq_ignore_ascii_case(name));
        removed.extend(other_files(dir)?.into_iter().filter(only_here));
    }
    let mut pack_missing = state.pack_missing;
    for path in synced_paths(&folders) {
        let Some(archive) = archive_of(manifest, &path) else {
            if current.contains_key(&path) {
                removed.push(path);
            }
            continue;
        };
        if state.synced.as_ref().and_then(|s| s.unchanged(&path, current)) == Some(archive) {
            fingerprints.insert(path.clone(), current[&path].clone());
            continue;
        }
        let packed = staging.join("download.tar.gz");
        let progress = percent(report, format!("Downloading {}", label(&path)), archive.size);
        cloud.drive.download(&archive.file_id, archive.size, &packed, progress).await?;
        report(&format!("Unpacking {}", label(&path)));
        let expected = Archive { size: archive.size, sha1: archive.sha1.clone() };
        let (name, new, out) = (path.clone(), new.clone(), staging.join("out"));
        let fingerprint = blocking(move || {
            archive::unpack(&packed, &name, &expected, &out)?;
            fs::remove_file(&packed)?;
            replace_file(&out.join(&name), &new.join(&name))?;
            fs::remove_dir(&out)?;
            if name != LAUNCHER_DIR {
                return fingerprint(&new.join(&name), &name);
            }
            Ok(None)
        })
        .await?;
        if path != LAUNCHER_DIR {
            fingerprints.extend(fingerprint.map(|f| (path.clone(), f)));
            replaced.push(path);
            continue;
        }
        // The folder itself stays, as it also holds what is this computer's own.
        let meta = keep_own_settings(own, &staging.join("new"))?;
        pack_missing |= meta.origin.is_managed() && meta.origin != own.origin;
        if !has(&folders, "mods") {
            keep_own_mod_records(dir, &staging.join("new"))?;
        }
        fingerprints.insert(path, records_fingerprint(&staging.join("new"), has(&folders, "mods"))?);
        let arrived = records(&staging.join("new"))?;
        let outdated = records(dir)?.into_iter().filter(|name| !arrived.contains(name));
        removed.extend(outdated.map(|name| format!("{LAUNCHER_DIR}/{name}")));
        replaced.extend(arrived.iter().map(|name| format!("{LAUNCHER_DIR}/{name}")));
    }
    pack_missing &= !has(&folders, "mods");
    let state = SyncState {
        enabled: state.enabled,
        folders: Some(folders),
        synced: Some(Revision { manifest: manifest.clone(), fingerprints }),
        publishing: None,
        pack_missing,
    };
    write_json(state_file(&new), &state)?;
    let swap = Swap { replaced, removed };
    let dir = dir.to_path_buf();
    blocking(move || {
        write_json(staging.join(SWAP_FILE), &swap)?;
        replace_file(&staging, &dir.join(LAUNCHER_DIR).join(READY_DIR))?;
        finish_swap(&dir)
    })
    .await?;
    Ok(state)
}

/// The names of the launcher's files that describe the instance.
fn records(dir: &Path) -> Result<BTreeSet<String>, Error> {
    let mut names = BTreeSet::new();
    for entry in fs::read_dir(dir.join(LAUNCHER_DIR))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_instance_record(&name) && entry.file_type()?.is_file() {
            names.insert(name);
        }
    }
    Ok(names)
}

/// Another computer's Java path and memory may not fit this one, and it may have
/// been played there earlier than here. Returns the settings with these kept.
fn keep_own_settings(own: &InstanceMeta, new: &Path) -> Result<InstanceMeta, Error> {
    let mut meta: InstanceMeta = read_json(instance_meta_file(new))?;
    if meta.id != own.id {
        return Err(Error::Invalid(format!("the cloud's copy belongs to another instance, '{}'", meta.name)));
    }
    meta.jre_path = own.jre_path.clone();
    meta.ram_mb = own.ram_mb;
    meta.last_played = meta.last_played.max(own.last_played);
    write_json(instance_meta_file(new), &meta)?;
    Ok(meta)
}

/// Without the mods themselves, another computer's list of them would be wrong here.
fn keep_own_mod_records(dir: &Path, new: &Path) -> Result<(), Error> {
    for name in MOD_RECORDS {
        let (own, new) = (dir.join(LAUNCHER_DIR).join(name), new.join(LAUNCHER_DIR).join(name));
        if own.try_exists()? {
            fs::copy(own, new)?;
        } else if new.try_exists()? {
            fs::remove_file(new)?;
        }
    }
    Ok(())
}

/// Swap a complete download with the instance's files, and keep those as the
/// backup. Does nothing without one. If a step fails, as while a program has a
/// file open, the instance gets its files back and the download is dropped. Each
/// step can be done again, so this also finishes a swap that a crash cut short.
/// Nothing may use the instance before.
pub fn finish_swap(dir: &Path) -> Result<(), Error> {
    let launcher = dir.join(LAUNCHER_DIR);
    let ready = launcher.join(READY_DIR);
    if ready.try_exists()? {
        let swap: Swap = read_json(ready.join(SWAP_FILE))?;
        // The instance's folder can be shared or copied, so its files are not trusted.
        if let Some(path) = swap.replaced.iter().chain(&swap.removed).find(|path| !is_swap_path(path)) {
            return Err(Error::Invalid(format!("an unfinished sync holds the path '{path}'")));
        }
        if let Err(e) = swap_in(dir, &ready, &swap) {
            if let Err(undo) = undo_swap(dir, &ready, &swap) {
                warn!("cannot undo the failed sync of {}, so it is finished later: {undo}", dir.display());
            }
            return Err(e);
        }
        info!("swapped in the synced files of {}", dir.display());
    }
    if let Err(e) = clear_staging(&launcher) {
        warn!("cannot remove what a sync left in {}: {e}", dir.display());
    }
    Ok(())
}

fn swap_in(dir: &Path, ready: &Path, swap: &Swap) -> Result<(), Error> {
    let (new, old) = (ready.join("new"), ready.join("old"));
    // Made only once needed, as its absence says that there is nothing to back up.
    let set_aside = |path: &str| {
        let to = old.join(path);
        fs::create_dir_all(to.parent().unwrap_or(&old)).map(|()| to)
    };
    for path in &swap.removed {
        if dir.join(path).try_exists()? {
            replace_file(&dir.join(path), &set_aside(path)?)?;
        }
    }
    // The state comes last, as it says that the instance has the revision.
    for path in swap.replaced.iter().chain([&state_path()]) {
        let (from, to) = (new.join(path), dir.join(path));
        // Already moved, before the swap was cut short.
        if !from.try_exists()? {
            continue;
        }
        if to.is_file() && from.is_file() {
            // Copied, so that instance.json is never missing.
            fs::copy(&to, set_aside(path)?)?;
        } else if to.try_exists()? {
            replace_file(&to, &set_aside(path)?)?;
        }
        replace_file(&from, &to)?;
    }
    // From here on the swap is done, and only its backup and leftovers remain.
    Ok(replace_file(ready, &dir.join(LAUNCHER_DIR).join(STAGING_DIR))?)
}

/// Put everything back as it was before [`swap_in`], and drop the download. After
/// each step the swap could also still be finished.
fn undo_swap(dir: &Path, ready: &Path, swap: &Swap) -> Result<(), Error> {
    let (new, old) = (ready.join("new"), ready.join("old"));
    let state = state_path();
    for path in swap.replaced.iter().chain([&state]) {
        if !new.join(path).try_exists()? && dir.join(path).try_exists()? {
            replace_file(&dir.join(path), &new.join(path))?;
        }
    }
    for path in swap.replaced.iter().chain(&swap.removed).chain([&state]) {
        // One still in place was at most copied, maybe not to its end.
        if !dir.join(path).try_exists()? && old.join(path).try_exists()? {
            replace_file(&old.join(path), &dir.join(path))?;
        }
    }
    // Or it would count as a backup.
    remove_dir(&old)?;
    let launcher = dir.join(LAUNCHER_DIR);
    replace_file(ready, &launcher.join(STAGING_DIR))?;
    clear_staging(&launcher)
}

/// Remove what a sync left behind, once the files that it replaced are the backup.
fn clear_staging(launcher: &Path) -> Result<(), Error> {
    let staging = launcher.join(STAGING_DIR);
    let old = staging.join("old");
    if old.try_exists()? {
        let backup = launcher.join(BACKUP_DIR);
        remove_dir(&backup)?;
        replace_file(&old, &backup)?;
    }
    remove_dir(&staging)
}

/// Finish the swaps that a crash or shutdown cut short in the instances under
/// `root`.
pub fn finish_swaps(root: &Path) {
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        if let Err(e) = finish_swap(&entry.path()) {
            warn!("cannot finish the sync of {}: {e}", entry.path().display());
        }
    }
}

fn remove_dir(path: &Path) -> Result<(), Error> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// `with_mods` says whether the mods are synced.
fn fingerprints(dir: &Path, paths: &BTreeSet<String>, with_mods: bool) -> Result<Fingerprints, Error> {
    let mut found = Fingerprints::new();
    for path in paths {
        let fingerprint = if path == LAUNCHER_DIR {
            Some(records_fingerprint(dir, with_mods)?)
        } else {
            fingerprint(&dir.join(path), path)?
        };
        if let Some(fingerprint) = fingerprint {
            found.insert(path.clone(), fingerprint);
        }
    }
    Ok(found)
}

/// A hash that changes with the file or folder at `path`, or `None` without one.
/// Reading whole worlds would take too long, so it goes by sizes and times.
fn fingerprint(path: &Path, name: &str) -> Result<Option<String>, Error> {
    let mut listing = String::new();
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        meta => list(path, name, &meta?, &mut listing)?,
    }
    Ok(Some(sha1_hex(listing.as_bytes())))
}

/// The same for the launcher's records. They are few, and often saved without a
/// change, so their content counts, without what belongs to this computer and
/// when it was last played, which also a launch that failed changes. The records
/// of the mods only count while those are synced.
fn records_fingerprint(dir: &Path, with_mods: bool) -> Result<String, Error> {
    let mut listing = String::new();
    for record in records(dir)?.into_iter().filter(|r| with_mods || !MOD_RECORDS.contains(&r.as_str())) {
        let bytes = if record == "instance.json" {
            let meta: InstanceMeta = read_json(instance_meta_file(dir))?;
            serde_json::to_vec(&InstanceMeta { jre_path: String::new(), ram_mb: 0, last_played: None, ..meta })?
        } else {
            fs::read(dir.join(LAUNCHER_DIR).join(&record))?
        };
        listing.push_str(&format!("{record}\n{}\n", sha1_hex(&bytes)));
    }
    Ok(sha1_hex(listing.as_bytes()))
}

fn list(path: &Path, name: &str, meta: &fs::Metadata, listing: &mut String) -> Result<(), Error> {
    if !meta.is_dir() {
        let time = meta.modified()?.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        listing.push_str(&format!("{name}\n{} {time}\n", meta.len()));
        return Ok(());
    }
    listing.push_str(&format!("{name}/\n"));
    let mut entries = fs::read_dir(path)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = format!("{name}/{}", entry.file_name().to_string_lossy());
        list(&entry.path(), &name, &entry.metadata()?, listing)?;
    }
    Ok(())
}

fn label(path: &str) -> &str {
    if path == LAUNCHER_DIR { "settings" } else { path }
}

/// Report a transfer's progress, but only once for each percent.
fn percent(report: &Report<'_>, step: String, size: u64) -> impl Fn(u64) + Send + Sync {
    let last = AtomicU64::new(u64::MAX);
    move |done| {
        let percent = done * 100 / size.max(1);
        if last.swap(percent, Ordering::Relaxed) != percent {
            report(&format!("{step}: {percent}%"));
        }
    }
}

/// Run file work that takes long off the async threads.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, Error> + Send + 'static) -> Result<T, Error> {
    tokio::task::spawn_blocking(work).await.map_err(std::io::Error::other)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::fake::FakeDrive;
    use std::path::PathBuf;
    use yaminabe_launcher_shared::datamodels::DownloadSource;

    /// A computer's folder of the instance "1", removed when dropped.
    struct Computer(PathBuf);

    impl Drop for Computer {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    impl Computer {
        fn new(test: &str, name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("yaminabe-sync-{test}-{name}-{}", std::process::id()));
            fs::remove_dir_all(&dir).ok();
            let computer = Computer(dir);
            computer.set_meta(|_| {});
            computer
        }

        fn set_meta(&self, change: impl FnOnce(&mut InstanceMeta)) {
            let file = instance_meta_file(&self.0);
            let mut meta = read_json(&file)
                .unwrap_or_else(|_| InstanceMeta { id: "1".into(), name: "Pack".into(), ..Default::default() });
            change(&mut meta);
            write_json(file, &meta).unwrap();
        }

        fn meta(&self) -> InstanceMeta {
            read_json(instance_meta_file(&self.0)).unwrap()
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn read(&self, path: &str) -> Option<String> {
            fs::read_to_string(self.0.join(path)).ok()
        }

        fn backup(&self, path: &str) -> Option<String> {
            self.read(&format!("{LAUNCHER_DIR}/{BACKUP_DIR}/{path}"))
        }

        async fn try_sync(&self, fake: &FakeDrive, keep: Option<SyncChoice>) -> Result<SyncOutcome, Error> {
            self.run_sync(fake, keep, false).await
        }

        async fn run_sync(&self, fake: &FakeDrive, keep: Option<SyncChoice>, launching: bool) -> Result<SyncOutcome, Error> {
            let cloud = CloudFolder::open(&fake.drive).await?;
            let outcome = sync(&cloud, &self.0, &[], keep.as_ref(), launching, &|_| {}).await;
            for left in [STAGING_DIR, READY_DIR] {
                assert!(!self.0.join(LAUNCHER_DIR).join(left).exists(), "{left} is left");
            }
            outcome
        }

        async fn sync(&self, fake: &FakeDrive) -> SyncOutcome {
            self.try_sync(fake, None).await.unwrap()
        }

        /// Sync with a conflict, and keep what this computer has.
        async fn keep_here(&self, fake: &FakeDrive, launching: bool) -> SyncOutcome {
            let SyncOutcome::Conflict(cloud) = self.run_sync(fake, None, launching).await.unwrap() else { panic!("no conflict") };
            self.run_sync(fake, Some(SyncChoice::Here(cloud)), launching).await.unwrap()
        }

        /// Sync with a conflict, and take the cloud's only other revision.
        async fn take_cloud(&self, fake: &FakeDrive) -> SyncOutcome {
            let SyncOutcome::Conflict(cloud) = self.sync(fake).await else { panic!("no conflict") };
            let [theirs] = &cloud[..] else { panic!("{} choices", cloud.len()) };
            self.try_sync(fake, Some(SyncChoice::Cloud(theirs.clone()))).await.unwrap()
        }
    }

    #[tokio::test]
    async fn an_answer_is_not_awaited_for_ever() {
        let never = std::future::pending::<Result<(), Error>>();
        assert!(matches!(answer_within(Duration::from_millis(1), never).await, Err(Error::Cloud(_))));
        let soon = async {
            tokio::time::sleep(Duration::from_millis(5)).await;
            Ok(())
        };
        assert!(answer_within(Duration::MAX, soon).await.is_ok());
    }

    /// Two computers that have the same revision.
    async fn in_step(test: &str, fake: &FakeDrive) -> (Computer, Computer) {
        let (desktop, laptop) = (Computer::new(test, "desktop"), Computer::new(test, "laptop"));
        desktop.write("saves/World/level.dat", "day 1");
        desktop.write("mods/a.jar", "a");
        desktop.write("logs/latest.log", "log");
        assert_eq!(desktop.sync(fake).await, SyncOutcome::Uploaded);
        assert_eq!(laptop.take_cloud(fake).await, SyncOutcome::Downloaded);
        assert_eq!(laptop.read("saves/World/level.dat").unwrap(), "day 1");
        assert_eq!(laptop.read("logs/latest.log"), None);
        (desktop, laptop)
    }

    #[tokio::test]
    async fn a_change_goes_from_one_computer_to_the_other() {
        let fake = FakeDrive::start().await;
        let (desktop, laptop) = in_step("one-way", &fake).await;
        let before = fake.uploads();
        for computer in [&desktop, &laptop] {
            assert_eq!(computer.sync(&fake).await, SyncOutcome::UpToDate);
        }
        assert_eq!(fake.uploads(), before);

        desktop.write("saves/World/level.dat", "day 2");
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        // Only the lock, the changed folder, the manifest, and twice the registry.
        assert_eq!(fake.uploads(), before + 5);
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
        assert_eq!(laptop.read("saves/World/level.dat").unwrap(), "day 2");
        assert_eq!(laptop.backup("saves/World/level.dat").unwrap(), "day 1");

        // Deleting is a change too, and the other computer keeps a backup.
        fs::remove_dir_all(laptop.0.join("mods")).unwrap();
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Downloaded);
        assert!(!desktop.0.join("mods").exists());
        assert_eq!(desktop.backup("mods/a.jar").unwrap(), "a");
        assert_eq!(desktop.read("logs/latest.log").unwrap(), "log");
    }

    #[tokio::test]
    async fn two_changed_sides_wait_for_the_user() {
        let fake = FakeDrive::start().await;
        let (desktop, laptop) = in_step("conflict", &fake).await;
        desktop.write("saves/World/level.dat", "desktop");
        laptop.write("saves/World/level.dat", "laptop!");
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        let before = fake.uploads();
        assert!(matches!(laptop.sync(&fake).await, SyncOutcome::Conflict(cloud) if cloud.len() == 1));
        assert_eq!(laptop.read("saves/World/level.dat").unwrap(), "laptop!");
        assert_eq!(fake.uploads(), before);

        assert_eq!(laptop.keep_here(&fake, false).await, SyncOutcome::Uploaded);
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Downloaded);
        assert_eq!(desktop.read("saves/World/level.dat").unwrap(), "laptop!");

        desktop.write("saves/World/level.dat", "desktop 2");
        laptop.write("saves/World/level.dat", "laptop 2");
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(laptop.take_cloud(&fake).await, SyncOutcome::Downloaded);
        assert_eq!(laptop.read("saves/World/level.dat").unwrap(), "desktop 2");
        assert_eq!(laptop.backup("saves/World/level.dat").unwrap(), "laptop 2");
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate);
    }

    #[tokio::test]
    async fn an_upload_after_the_question_is_asked_about_again() {
        let fake = FakeDrive::start().await;
        let (desktop, laptop) = in_step("asked-again", &fake).await;
        desktop.write("saves/World/level.dat", "day 2");
        laptop.write("saves/World/level.dat", "laptop!");
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        let SyncOutcome::Conflict(shown) = laptop.sync(&fake).await else { panic!("no conflict") };
        desktop.write("saves/World/level.dat", "day 3 of the desktop");
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);

        let before = fake.uploads();
        let again = laptop.try_sync(&fake, Some(SyncChoice::Here(shown.clone()))).await.unwrap();
        assert!(matches!(&again, SyncOutcome::Conflict(newer) if newer.len() == 1 && *newer != shown), "{again:?}");
        assert_eq!(fake.uploads(), before);
        assert_eq!(laptop.keep_here(&fake, false).await, SyncOutcome::Uploaded);
    }

    #[tokio::test]
    async fn a_launch_downloads_but_leaves_uploads_for_later() {
        let fake = FakeDrive::start().await;
        let (desktop, laptop) = in_step("launch", &fake).await;
        desktop.write("saves/World/level.dat", "day 2");
        let before = fake.uploads();
        assert_eq!(desktop.run_sync(&fake, None, true).await.unwrap(), SyncOutcome::UpToDate);
        assert_eq!(fake.uploads(), before);
        // The change is still known after the game.
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(laptop.run_sync(&fake, None, true).await.unwrap(), SyncOutcome::Downloaded);
        assert_eq!(laptop.read("saves/World/level.dat").unwrap(), "day 2");

        desktop.write("saves/World/level.dat", "desktop");
        laptop.write("saves/World/level.dat", "laptop!");
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(laptop.keep_here(&fake, true).await, SyncOutcome::Uploaded);
        assert_eq!(laptop.run_sync(&fake, None, true).await.unwrap(), SyncOutcome::UpToDate);
    }

    #[tokio::test]
    async fn uploads_at_once_are_settled_by_one_choice() {
        let fake = FakeDrive::start().await;
        let (desktop, laptop) = in_step("at-once", &fake).await;
        desktop.write("saves/World/level.dat", "desktop");
        laptop.write("saves/World/level.dat", "laptop!");
        let cloud = CloudFolder::open(&fake.drive).await.unwrap();
        let folder = cloud.instance_folder("1").await.unwrap();
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        let theirs = cloud.newest("1").await.unwrap().remove(0);
        // As if the laptop had looked before the desktop's manifest was there.
        let state = load_state(&laptop.0).unwrap();
        let paths = synced_paths(&state.folders(&laptop.meta(), &[]));
        let current = fingerprints(&laptop.0, &paths, true).unwrap();
        let old = [state.synced.clone().unwrap().manifest];
        let ours = upload(&cloud, &laptop.0, &laptop.meta(), &state, &current, &old, &|_| {}).await.unwrap();
        fake.add(&folder, "manifest-2.json", &serde_json::to_vec(&ours.manifest).unwrap());
        save_state(&laptop.0, &SyncState { publishing: Some(ours), ..state }).unwrap();

        assert_eq!(laptop.sync(&fake).await, SyncOutcome::Conflict(vec![theirs.instance]));
        assert!(matches!(desktop.sync(&fake).await, SyncOutcome::Conflict(cloud) if cloud.len() == 1));
        // The download counts, also if the choice does not reach the cloud.
        fake.refuse_uploads_after(0);
        assert_eq!(laptop.take_cloud(&fake).await, SyncOutcome::Downloaded);
        assert_eq!(laptop.read("saves/World/level.dat").unwrap(), "desktop");
        assert_eq!(cloud.newest("1").await.unwrap().len(), 2);
        fake.refuse_uploads_after(u32::MAX);
        assert_eq!(laptop.keep_here(&fake, false).await, SyncOutcome::Uploaded);
        assert_eq!(cloud.newest("1").await.unwrap().len(), 1);
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Downloaded);
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::UpToDate);
    }

    #[tokio::test]
    async fn an_upload_that_breaks_off_does_not_count() {
        let fake = FakeDrive::start().await;
        let (desktop, laptop) = in_step("broken", &fake).await;
        desktop.write("saves/World/level.dat", "day 2");
        desktop.write("config/a.toml", "a");
        for allowed in 0..5 {
            fake.refuse_uploads_after(allowed);
            assert!(desktop.try_sync(&fake, None).await.is_err(), "{allowed}");
            assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate, "{allowed}");
        }
        // The manifest arrives, but the registry does not: no conflict with itself.
        fake.refuse_uploads_after(5);
        assert!(desktop.try_sync(&fake, None).await.is_err());
        fake.refuse_uploads_after(u32::MAX);
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::UpToDate);
        let cloud = CloudFolder::open(&fake.drive).await.unwrap();
        assert_eq!(cloud.registry().await.unwrap().instances[0].revision, 2);
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
        assert_eq!(laptop.read("config/a.toml").unwrap(), "a");

        // Also if the other computer uploads before this one looks again.
        desktop.write("saves/World/level.dat", "day 3 of the desktop");
        fake.refuse_uploads_after(4);
        assert!(desktop.try_sync(&fake, None).await.is_err());
        fake.refuse_uploads_after(u32::MAX);
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
        laptop.write("saves/World/level.dat", "day 4");
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Downloaded);
        assert_eq!(desktop.read("saves/World/level.dat").unwrap(), "day 4");
    }

    #[tokio::test]
    async fn a_download_that_fails_changes_nothing() {
        let fake = FakeDrive::start().await;
        let (desktop, laptop) = in_step("bad-download", &fake).await;
        desktop.write("saves/World/level.dat", "day 2");
        desktop.write("mods/a.jar", "b");
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        let size = fake.size("saves-2.tar.gz");
        fake.overwrite("saves-2.tar.gz", &vec![0; size]);
        assert!(matches!(laptop.try_sync(&fake, None).await, Err(Error::ChecksumMismatch { .. })));
        assert_eq!(laptop.read("saves/World/level.dat").unwrap(), "day 1");
        assert_eq!(laptop.read("mods/a.jar").unwrap(), "a");
    }

    #[tokio::test]
    async fn settings_of_one_computer_stay_there() {
        let fake = FakeDrive::start().await;
        let (desktop, laptop) = in_step("own-settings", &fake).await;
        laptop.set_meta(|m| (m.ram_mb, m.jre_path) = (2048, "C:/laptop/java.exe".into()));
        laptop.write(".launcher/running-LAPTOP.json", "{}");
        // As by a launch that failed before the game.
        laptop.set_meta(|m| m.last_played = Some(5));
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate);
        desktop.set_meta(|m| (m.description, m.last_played) = ("new".into(), Some(3)));
        desktop.write(".launcher/modlist.json", "[]");
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
        let meta = laptop.meta();
        assert_eq!((meta.description.as_str(), meta.ram_mb, meta.jre_path.as_str()), ("new", 2048, "C:/laptop/java.exe"));
        assert_eq!(meta.last_played, Some(5), "the later one");
        assert_eq!(laptop.read(".launcher/modlist.json").unwrap(), "[]");
        assert!(laptop.0.join(".launcher/running-LAPTOP.json").exists());
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate);

        fs::remove_file(desktop.0.join(".launcher/modlist.json")).unwrap();
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
        assert_eq!(laptop.read(".launcher/modlist.json"), None);
    }

    #[tokio::test]
    async fn a_folder_new_to_the_sync_does_not_replace_one_unasked() {
        let fake = FakeDrive::start().await;
        let (desktop, laptop) = in_step("choice", &fake).await;
        let choose = |computer: &Computer, folders: &[&str]| {
            let folders = folders.iter().map(|f| f.to_string()).collect();
            save_state(&computer.0, &SyncState { folders: Some(folders), ..load_state(&computer.0).unwrap() }).unwrap();
        };
        laptop.write("screenshots/1.png", "laptop");
        desktop.write("screenshots/1.png", "desktop");
        choose(&desktop, &["saves", "screenshots"]);
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(laptop.take_cloud(&fake).await, SyncOutcome::Downloaded);
        assert_eq!(laptop.backup("screenshots/1.png").unwrap(), "laptop");
        // Mods are no longer synced, which leaves those of each computer alone.
        assert_eq!(laptop.read("mods/a.jar").unwrap(), "a");
        assert_eq!(load_state(&laptop.0).unwrap().folders.unwrap(), ["saves", "screenshots"]);
    }

    #[tokio::test]
    async fn a_deleted_cloud_copy_is_uploaded_again() {
        let fake = FakeDrive::start().await;
        let (desktop, _laptop) = in_step("deleted", &fake).await;
        let cloud = CloudFolder::open(&fake.drive).await.unwrap();
        fake.drive.delete(&cloud.instance_folder("1").await.unwrap()).await.unwrap();
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        let [manifest] = &cloud.newest("1").await.unwrap()[..] else { panic!("no single revision") };
        assert_eq!(manifest.archives.len(), 3);
        for archive in &manifest.archives {
            assert!(fake.drive.read(&archive.file_id).await.is_ok(), "{}", archive.path);
        }
    }

    /// Stop the swap after each of its steps, as a crash would, and finish it.
    #[test]
    fn a_swap_cut_short_is_finished() {
        for done in 0..=7 {
            let computer = Computer::new("swap", &done.to_string());
            computer.write("saves/level.dat", "old");
            computer.write("mods/a.jar", "old");
            computer.write(".launcher/sync-backup/saves/level.dat", "older");
            let ready = format!("{LAUNCHER_DIR}/{READY_DIR}");
            computer.write(&format!("{ready}/new/saves/level.dat"), "new");
            write_json(state_file(&computer.0.join(&ready).join("new")), &SyncState::default()).unwrap();
            let swap = Swap { replaced: vec!["saves".into()], removed: vec!["mods".into()] };
            write_json(computer.0.join(&ready).join(SWAP_FILE), &swap).unwrap();
            let staging = format!("{LAUNCHER_DIR}/{STAGING_DIR}");
            let steps = [
                ("mods", format!("{ready}/old/mods")),
                ("saves", format!("{ready}/old/saves")),
                (&format!("{ready}/new/saves"), "saves".into()),
                (&format!("{ready}/new/{}", state_path()), state_path()),
                (&ready, staging.clone()),
                (".launcher/sync-backup", "gone".into()),
                (&format!("{staging}/old"), ".launcher/sync-backup".into()),
            ];
            for (from, to) in &steps[..done] {
                fs::create_dir_all(computer.0.join(to).parent().unwrap()).unwrap();
                fs::rename(computer.0.join(from), computer.0.join(to)).unwrap();
            }
            for _ in 0..2 {
                finish_swap(&computer.0).unwrap();
                assert_eq!(computer.read("saves/level.dat").unwrap(), "new", "{done}");
                assert!(!computer.0.join("mods").exists(), "{done}");
                assert_eq!(computer.backup("saves/level.dat").unwrap(), "old", "{done}");
                assert_eq!(computer.backup("mods/a.jar").unwrap(), "old", "{done}");
                assert!(state_file(&computer.0).exists(), "{done}");
                assert!(!computer.0.join(&ready).exists() && !computer.0.join(&staging).exists(), "{done}");
            }
        }
    }

    #[test]
    fn a_swap_that_fails_is_undone() {
        let computer = Computer::new("undo", "desktop");
        for path in ["config/a", "saves/a", "options.txt", "mods/a", ".launcher/sync-backup/x"] {
            computer.write(path, "old");
        }
        let ready = format!("{LAUNCHER_DIR}/{READY_DIR}");
        for path in ["saves/a", "shaderpacks/a", "options.txt", "mods/a"] {
            computer.write(&format!("{ready}/new/{path}"), "new");
        }
        // In the way of the last folder, like a file that a program has open.
        computer.write(&format!("{ready}/old/mods/blocked"), "");
        let replaced = ["saves", "shaderpacks", "options.txt", "mods"].map(String::from).into();
        write_json(computer.0.join(&ready).join(SWAP_FILE), &Swap { replaced, removed: vec!["config".into()] }).unwrap();

        assert!(finish_swap(&computer.0).is_err());
        // What the user changes now is not overwritten later.
        computer.write("mods/b", "mine");
        finish_swap(&computer.0).unwrap();
        for path in ["config/a", "saves/a", "options.txt", "mods/a"] {
            assert_eq!(computer.read(path).unwrap(), "old", "{path}");
        }
        assert_eq!(computer.read("mods/b").unwrap(), "mine");
        assert!(!computer.0.join("shaderpacks").exists() && !computer.0.join(&ready).exists());
        assert_eq!(computer.backup("x").unwrap(), "old");
    }

    #[tokio::test]
    async fn the_choice_of_folders_is_kept_and_no_change_by_itself() {
        let fake = FakeDrive::start().await;
        let (desktop, laptop) = in_step("settings", &fake).await;
        desktop.write("screenshots/1.png", "12345");
        let names = |computer: &Computer, chosen: bool| -> Vec<String> {
            let folders = settings(&computer.0, false, &[]).unwrap().folders;
            folders.into_iter().filter(|f| f.chosen == chosen).map(|f| f.name).collect()
        };
        assert_eq!(names(&desktop, true), DEFAULT_FOLDERS);
        assert!(names(&desktop, false).is_empty(), "neither the logs nor the launcher's folder");
        let sizes: Vec<Option<u64>> = settings(&desktop.0, false, &[]).unwrap().folders.iter().map(|f| f.size).collect();
        assert_eq!(sizes, [Some(5), Some(1), None, None, None, Some(5), None, None]);

        // On without a choice only through the setting for all instances.
        let enabled = |all| settings(&desktop.0, all, &[]).unwrap().enabled;
        assert_eq!((enabled(false), enabled(true)), (false, true));
        save_settings(&desktop.0, Some(false), None).unwrap();
        assert!(!enabled(true));

        // The same folders in another order are the same choice.
        let mut folders = names(&desktop, true);
        folders.reverse();
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        save_settings(&desktop.0, Some(true), Some(folders)).unwrap();
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::UpToDate);
        assert!(save_settings(&desktop.0, None, Some(vec!["../saves".into()])).is_err());

        save_settings(&desktop.0, None, Some(vec!["screenshots".into(), "saves".into()])).unwrap();
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        save_settings(&laptop.0, Some(true), None).unwrap();
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
        assert_eq!(names(&laptop, true), ["saves", "screenshots"]);
        assert!(settings(&laptop.0, false, &[]).unwrap().enabled, "a download keeps the switch");
    }

    #[tokio::test]
    async fn only_chosen_folders_are_synced() {
        let fake = FakeDrive::start().await;
        let (desktop, laptop) = in_step("others", &fake).await;
        for path in ["kubejs/a.js", "Logs/x.log", "instance.json", "hs_err_pid1.log"] {
            desktop.write(path, "12345");
        }
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::UpToDate);
        let offered: Vec<String> = settings(&desktop.0, false, &[]).unwrap().folders.into_iter().map(|f| f.name).collect();
        assert_eq!(offered, [&DEFAULT_FOLDERS[..7], &["kubejs", OTHER_FILES]].concat());

        save_settings(&desktop.0, None, Some(vec!["saves".into(), "kubejs".into()])).unwrap();
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
        assert_eq!(laptop.read("kubejs/a.js").unwrap(), "12345");

        // Another case is no change on a system that ignores it.
        if cfg!(windows) {
            fs::rename(desktop.0.join("kubejs"), desktop.0.join("KubeJS")).unwrap();
            assert_eq!(desktop.sync(&fake).await, SyncOutcome::UpToDate);
            assert_eq!(settings(&desktop.0, false, &[]).unwrap().folders.len(), offered.len());
        }
    }

    #[test]
    fn the_launchers_exclusions_count_until_the_user_chooses() {
        let computer = Computer::new("excluded", "desktop");
        let excluded = ["Screenshots".to_string(), "mods".into()];
        let chosen = || -> Vec<String> {
            let folders = settings(&computer.0, false, &excluded).unwrap().folders;
            folders.into_iter().filter(|f| f.chosen).map(|f| f.name).collect()
        };
        save_settings(&computer.0, Some(true), None).unwrap();
        assert_eq!(chosen(), ["saves", "config", "resourcepacks", "shaderpacks", "options.txt", OTHER_FILES]);
        save_settings(&computer.0, None, Some(vec!["mods".into()])).unwrap();
        assert_eq!(chosen(), ["mods"]);
    }

    #[tokio::test]
    async fn a_modpacks_mods_come_from_its_site() {
        let fake = FakeDrive::start().await;
        let desktop = Computer::new("managed", "desktop");
        let version = |file_id| move |m: &mut InstanceMeta| m.origin = DownloadSource::CurseForge { project_id: 1, file_id };
        desktop.set_meta(version(1));
        for path in ["saves/a", "config/a", "mods/a.jar", "resourcepacks/a.zip"] {
            desktop.write(path, "1");
        }
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(synced_folders(&desktop.0).unwrap(), [&DEFAULT_FOLDERS[..1], &DEFAULT_FOLDERS[2..3], &DEFAULT_FOLDERS[4..]].concat());
        assert!(!is_pack_missing(&desktop.0).unwrap());

        let laptop = Computer::new("managed", "laptop");
        let cloud = CloudFolder::open(&fake.drive).await.unwrap();
        fs::remove_file(instance_meta_file(&laptop.0)).unwrap();
        download_new(&cloud, "1", &laptop.0, 2048, &|_| {}).await.unwrap();
        assert_eq!(laptop.read("config/a").unwrap(), "1");
        assert!(!laptop.0.join("mods").exists());
        assert!(is_pack_missing(&laptop.0).unwrap());

        // A download of something else does not bring the pack.
        desktop.write("saves/a", "22");
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
        assert!(is_pack_missing(&laptop.0).unwrap());
        pack_arrived(&laptop.0).unwrap();
        assert!(!is_pack_missing(&laptop.0).unwrap());
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate);

        desktop.set_meta(version(2));
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
        assert!(is_pack_missing(&laptop.0).unwrap(), "upgraded elsewhere");

        // Unless the mods are synced after all.
        save_settings(&desktop.0, None, Some(vec!["saves".into(), "mods".into()])).unwrap();
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
        assert_eq!(laptop.read("mods/a.jar").unwrap(), "1");
        assert!(!is_pack_missing(&laptop.0).unwrap());
    }

    #[tokio::test]
    async fn files_beside_the_folders_are_synced_without_choosing_them() {
        let fake = FakeDrive::start().await;
        let (desktop, laptop) = in_step("files", &fake).await;
        desktop.write("servers.dat", "12345");
        desktop.write("options.txt", "123");
        let others = settings(&desktop.0, false, &[]).unwrap().folders.pop().unwrap();
        assert_eq!(others, SyncFolder { name: OTHER_FILES.into(), chosen: true, link: false, size: Some(5) });
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
        assert_eq!(laptop.read("servers.dat").unwrap(), "12345");
        assert_eq!(laptop.read("options.txt").unwrap(), "123");
        let rows = settings(&laptop.0, false, &[]).unwrap().folders;
        assert!(!rows.iter().any(|f| f.name == "servers.dat"), "it has no row of its own");

        if cfg!(windows) {
            fs::rename(laptop.0.join("servers.dat"), laptop.0.join("Servers.dat")).unwrap();
            assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate, "only in another case");
        }

        // Deleted on one computer, it goes from the other as well.
        fs::remove_file(laptop.0.join("servers.dat")).unwrap();
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Downloaded);
        assert_eq!(desktop.read("servers.dat"), None);
        assert_eq!(desktop.backup("servers.dat").unwrap(), "12345");

        // One that only the version not chosen has goes to the backup.
        laptop.write("notes.txt", "laptop");
        desktop.write("saves/World/level.dat", "day 2");
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(laptop.take_cloud(&fake).await, SyncOutcome::Downloaded);
        assert_eq!(laptop.read("notes.txt"), None);
        assert_eq!(laptop.backup("notes.txt").unwrap(), "laptop");
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate);

        // Not chosen any more, they stay on every computer as they are.
        laptop.write("notes.txt", "mine");
        save_settings(&desktop.0, None, Some(vec!["saves".into()])).unwrap();
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(laptop.take_cloud(&fake).await, SyncOutcome::Downloaded);
        assert_eq!(laptop.read("notes.txt").unwrap(), "mine");
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate);

        // Nor do they mix in unasked once they are chosen again elsewhere.
        save_settings(&desktop.0, None, Some(vec!["saves".into(), OTHER_FILES.into()])).unwrap();
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        assert!(matches!(laptop.sync(&fake).await, SyncOutcome::Conflict(_)));
    }

    #[tokio::test]
    async fn what_1_7_1_synced_goes_on() {
        let fake = FakeDrive::start().await;
        let desktop = Computer::new("old-list", "desktop");
        // In the order that 1.7.1 had.
        let old = || Some(["saves", "config", "mods", OTHER_FILES, "kubejs", "servers.dat"].map(String::from).to_vec());
        desktop.write("saves/a", "a");
        desktop.write("kubejs/a.js", "a");
        desktop.write("servers.dat", "a");
        // Only switched on, so the list was not the user's choice.
        let folders = Some(OLD_DEFAULT_FOLDERS.map(String::from).to_vec());
        save_state(&desktop.0, &SyncState { folders, ..Default::default() }).unwrap();
        assert_eq!(load_state(&desktop.0).unwrap().folders, None);
        // The same without the screenshots is a choice.
        let folders = DEFAULT_FOLDERS.iter().filter(|f| **f != "screenshots").map(|f| f.to_string()).collect();
        save_settings(&desktop.0, None, Some(folders)).unwrap();
        assert_eq!(load_state(&desktop.0).unwrap().folders.unwrap().len(), 7);

        save_settings(&desktop.0, None, old()).unwrap();
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        let mut state = load_state(&desktop.0).unwrap();
        state.folders = old();
        let manifest = &mut state.synced.as_mut().unwrap().manifest;
        manifest.instance.folders = old().unwrap();
        fake.overwrite("manifest-1.json", &serde_json::to_vec(manifest).unwrap());
        save_state(&desktop.0, &state).unwrap();
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::UpToDate);
        desktop.write("kubejs/b.js", "b");
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(load_state(&desktop.0).unwrap().folders.unwrap(), ["saves", "mods", "config", OTHER_FILES, "kubejs", "servers.dat"]);
    }

    #[tokio::test]
    async fn the_mod_list_stays_with_mods_that_are_not_synced() {
        let fake = FakeDrive::start().await;
        let (desktop, laptop) = in_step("mod-list", &fake).await;
        desktop.write(".launcher/modlist.json", "[1]");
        desktop.write(".launcher/pack_files.json", "[1]");
        laptop.write(".launcher/modlist.json", "[2]");
        save_settings(&desktop.0, None, Some(vec!["saves".into()])).unwrap();
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(laptop.take_cloud(&fake).await, SyncOutcome::Downloaded);
        assert_eq!(laptop.read(".launcher/modlist.json").unwrap(), "[2]");
        assert_eq!(laptop.read(".launcher/pack_files.json"), None);
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate);
        // Which is then no change to sync either.
        desktop.write(".launcher/modlist.json", "[3]");
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::UpToDate);

        // Synced again, the mods bring their list along.
        save_settings(&desktop.0, None, Some(vec!["saves".into(), "mods".into()])).unwrap();
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(laptop.take_cloud(&fake).await, SyncOutcome::Downloaded);
        assert_eq!(laptop.read(".launcher/modlist.json").unwrap(), "[3]");
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate);
    }

    /// A link needs no rights as a junction on Windows.
    fn link(to: &Path, at: &Path) {
        #[cfg(windows)]
        {
            let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(at).arg(to).output().unwrap();
            assert!(made.status.success(), "{made:?}");
        }
        #[cfg(not(windows))]
        std::os::unix::fs::symlink(to, at).unwrap();
    }

    #[tokio::test]
    async fn a_linked_folder_is_left_out_of_the_sync() {
        let fake = FakeDrive::start().await;
        let (desktop, laptop) = in_step("link", &fake).await;
        let shared = Computer::new("link", "shared");
        shared.write("a.jar", "shared");
        fs::remove_dir_all(laptop.0.join("mods")).unwrap();
        link(&shared.0, &laptop.0.join("mods"));
        laptop.write("saves/World/level.dat", "day 2");
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate);
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Downloaded);
        assert_eq!(desktop.read("saves/World/level.dat").unwrap(), "day 2");
        assert_eq!(desktop.read("mods/a.jar").unwrap(), "a", "not taken for deleted");
        assert!(settings(&laptop.0, false, &[]).unwrap().folders.iter().any(|f| f.link && !f.chosen && f.name == "mods"));

        // Chosen again on the other computer, they do not replace the link.
        desktop.write("mods/a.jar", "newer");
        desktop.write("saves/World/level.dat", "day 3");
        save_settings(&desktop.0, None, Some(vec!["saves".into(), "mods".into()])).unwrap();
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::Downloaded);
        assert_eq!(laptop.read("saves/World/level.dat").unwrap(), "day 3");
        assert_eq!(laptop.read("mods/a.jar").unwrap(), "shared");
        assert_eq!(shared.read("a.jar").unwrap(), "shared");
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::Uploaded);
        assert_eq!(laptop.sync(&fake).await, SyncOutcome::UpToDate);
    }

    #[tokio::test]
    async fn an_instance_is_downloaded_to_a_computer_without_it() {
        let fake = FakeDrive::start().await;
        let (desktop, _laptop) = in_step("download-new", &fake).await;
        desktop.set_meta(|m| (m.ram_mb, m.jre_path) = (16384, "C:/desktop/java.exe".into()));
        desktop.write("config/a.toml", "a");
        assert_eq!(desktop.sync(&fake).await, SyncOutcome::Uploaded);
        let cloud = CloudFolder::open(&fake.drive).await.unwrap();
        let listed = cloud.repair().await.unwrap().instances.remove(0);

        let tablet = Computer::new("download-new", "tablet");
        // Only what a new instance's folder holds.
        fs::remove_file(instance_meta_file(&tablet.0)).unwrap();
        tablet.write(".launcher/installing", "");
        download_new(&cloud, "1", &tablet.0, 2048, &|_| {}).await.unwrap();
        assert_eq!(tablet.read("saves/World/level.dat").unwrap(), "day 1");
        assert_eq!(tablet.read("config/a.toml").unwrap(), "a");
        let meta = tablet.meta();
        assert_eq!((meta.name.as_str(), meta.ram_mb, meta.jre_path.as_str()), ("Pack", 2048, ""));
        assert_eq!(tablet.sync(&fake).await, SyncOutcome::UpToDate);
        assert!(!tablet.0.join(".launcher/sync-backup").exists());

        assert_eq!(is_cloud_newer(&tablet.0, false, &listed).unwrap(), Some(false));
        assert_eq!(is_cloud_newer(&tablet.0, false, &CloudInstance { revision: 9, ..listed.clone() }).unwrap(), Some(true));
        assert_eq!(is_cloud_newer(&desktop.0, false, &listed).unwrap(), None, "not switched on");
        assert!(matches!(download_new(&cloud, "2", &tablet.0, 2048, &|_| {}).await, Err(Error::Cloud(_))));
    }

    #[test]
    fn a_swap_out_of_the_instance_is_refused() {
        for bad in ["../evil", "C:/evil", "/evil", "", ".launcher", ".launcher/sync.json", ".launcher/icon.a/../../evil", "saves/x"] {
            let computer = Computer::new("bad-swap", "desktop");
            computer.write("saves/level.dat", "old");
            let ready = format!("{LAUNCHER_DIR}/{READY_DIR}");
            let swap = Swap { replaced: vec![], removed: vec!["saves".into(), bad.into()] };
            write_json(computer.0.join(&ready).join(SWAP_FILE), &swap).unwrap();
            assert!(matches!(finish_swap(&computer.0), Err(Error::Invalid(_))), "{bad}");
            assert_eq!(computer.read("saves/level.dat").unwrap(), "old", "{bad}");
        }
    }

    #[tokio::test]
    async fn a_copy_of_another_instance_is_refused() {
        let fake = FakeDrive::start().await;
        let (desktop, laptop) = in_step("other-id", &fake).await;
        let mut manifest = load_state(&desktop.0).unwrap().synced.unwrap().manifest;
        (manifest.instance.id, manifest.instance.revision) = ("2".into(), 2);
        let cloud = CloudFolder::open(&fake.drive).await.unwrap();
        let manifest = serde_json::to_vec(&manifest).unwrap();
        fake.add(&cloud.instance_folder("1").await.unwrap(), "manifest-2.json", &manifest);
        assert!(matches!(laptop.try_sync(&fake, None).await, Err(Error::Invalid(_))));

        let tablet = Computer::new("other-id", "tablet");
        assert!(matches!(download_new(&cloud, "1", &tablet.0, 2048, &|_| {}).await, Err(Error::Invalid(_))));
        // The manifest is right here, but the settings in its archive are of "1".
        fake.add(&cloud.instance_folder("2").await.unwrap(), "manifest-2.json", &manifest);
        assert!(matches!(download_new(&cloud, "2", &tablet.0, 2048, &|_| {}).await, Err(Error::Invalid(_))));
    }

    #[test]
    fn an_older_revision_in_the_cloud_is_not_taken_unasked() {
        let manifest = |revision| {
            Manifest::new(
                CloudInstance {
                    id: "1".into(),
                    name: "Pack".into(),
                    game_version: "1.20.1".into(),
                    mod_loader: InstanceMeta::default().mod_loader,
                    folders: Vec::new(),
                    revision,
                    synced_at: 1,
                    synced_by: "DESKTOP".into(),
                },
                Vec::new(),
            )
        };
        let (six, seven) = ([manifest(6)], manifest(7));
        assert_eq!(decide(Some(&seven), false, &six, None), Step::Ask);
        assert_eq!(decide(Some(&six[0]), false, std::slice::from_ref(&seven), None), Step::Download(&seven));
        // The chosen one is not the newest any more.
        let chosen = SyncChoice::Cloud(six[0].instance.clone());
        assert_eq!(decide(None, true, std::slice::from_ref(&seven), Some(&chosen)), Step::Ask);
    }

    #[test]
    fn bad_folders_are_refused() {
        for bad in [&["../saves"][..], &["C:"], &[".Launcher"], &[""], &["saves", "Saves"], &["a/b"]] {
            let folders: Vec<String> = bad.iter().map(|f| f.to_string()).collect();
            assert!(check_folders(&folders).is_err(), "{bad:?}");
        }
        assert!(check_folders(&DEFAULT_FOLDERS.map(String::from)).is_ok());
        let computer = Computer::new("bad-folders", "desktop");
        save_state(&computer.0, &SyncState { folders: Some(vec!["../..".into()]), ..Default::default() }).unwrap();
        assert_eq!(load_state(&computer.0).unwrap().folders, None);
    }
}
