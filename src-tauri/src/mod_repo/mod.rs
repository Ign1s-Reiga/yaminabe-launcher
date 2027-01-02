use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::AppState;
use crate::commands::instance::is_bare_file_name;
use crate::http_utils::download_resource;
use crate::job::Job;
use log::warn;
use reqwest::Client;
use tokio::sync::Semaphore;
use yaminabe_launcher_shared::datamodels::ModState;
use yaminabe_launcher_shared::datamodels::{
    DownloadSource, LocalModpackInfo, ModListEntry, ModLoader, ModProjectSearchResults,
    ModpackFormat, Platform, ProjectFileInfo, ProjectFileTarget, ProjectId, SearchOptions,
};
use yaminabe_launcher_shared::error::Error;

mod backup;
mod curseforge;
mod description;
mod modrinth;
mod overrides;
mod pack_files;
mod site;

pub use backup::PackBackup;
use curseforge::CurseForge;
pub use description::project_description;
use modrinth::Modrinth;
use overrides::open_zip;
pub use pack_files::{Keep, untracked_files, write_untracked_files};
use site::PackSite;
pub use site::PackTask;

pub async fn search_projects(
    option: &SearchOptions,
    client: &Client,
    api_key: &str,
) -> Result<ModProjectSearchResults, Error> {
    match option.platform {
        Platform::CurseForge => curseforge::search_projects(option, client, api_key).await,
        Platform::Modrinth => modrinth::search_projects(option, client).await,
    }
}

/// List one project's downloadable files. The id names its own platform, so a
/// Modrinth project cannot be sent to a CurseForge endpoint that could not
/// answer for it.
pub async fn list_project_files(
    project_id: ProjectId,
    target: ProjectFileTarget,
    game_version: Option<String>,
    mod_loader: Option<ModLoader>,
    index: u32,
    client: &Client,
    api_key: &str,
) -> Result<Vec<ProjectFileInfo>, Error> {
    match &project_id {
        ProjectId::CurseForge(mod_id) => {
            curseforge::list_project_files(
                *mod_id,
                target,
                game_version.as_deref(),
                mod_loader.as_ref(),
                index,
                client,
                api_key,
            )
            .await
        }
        ProjectId::Modrinth(id) => {
            modrinth::list_project_files(
                id,
                target,
                game_version.as_deref(),
                mod_loader.as_ref(),
                index,
                client,
            )
            .await
        }
    }
}

/// One build of a mod, for drawing it at random.
#[derive(Debug, Clone)]
pub struct ModBuild {
    pub file: ProjectFileInfo,
    /// The mods that must be there with it, and those that must not.
    pub needs: Vec<ProjectId>,
    pub conflicts: Vec<ProjectId>,
}

impl ModBuild {
    pub fn is_of(&self, id: &ProjectId) -> bool {
        self.file.source.project_id().as_ref() == Some(id)
    }
}

/// The builds of a mod for a game version and loader, newest first.
pub async fn list_mod_builds(
    id: &ProjectId,
    game_version: &str,
    mod_loader: &ModLoader,
    client: &Client,
    api_key: &str,
) -> Result<Vec<ModBuild>, Error> {
    match id {
        ProjectId::CurseForge(id) => {
            curseforge::list_mod_builds(*id, game_version, mod_loader, client, api_key).await
        }
        ProjectId::Modrinth(id) => modrinth::list_mod_builds(id, game_version, mod_loader, client).await,
    }
}

/// Download the mods `sources` into an instance. They can come from another computer,
/// so only what the sites themselves say about each ID counts.
pub async fn download_mods_of(
    sources: &[DownloadSource],
    instance_path: &Path,
    client: &Client,
    api_key: &str,
    report: impl Fn(usize, usize),
) -> Result<Vec<ModListEntry>, Error> {
    let file_ids: Vec<u32> = sources.iter().filter_map(DownloadSource::curseforge_ids).map(|(_, file)| file).collect();
    let version_ids: Vec<&str> = sources
        .iter()
        .filter_map(|source| match source {
            DownloadSource::Modrinth { version_id, .. } => Some(version_id.as_str()),
            _ => None,
        })
        .collect();
    let from_curseforge = curseforge::resolve_project_files(&file_ids, api_key, client).await?;
    let mut files = modrinth::mod_files_of(&version_ids, client).await?;
    files.extend(from_curseforge);
    if files.len() != sources.len() {
        return Err(Error::Room("some of the mods are not on their site any more.".into()));
    }
    if let Some(file) = files.iter().find(|f| f.target != ProjectFileTarget::Mod || !f.file_name.to_lowercase().ends_with(".jar")) {
        return Err(Error::Invalid(format!("'{}' is not a mod", file.file_name)));
    }
    let mut entries = download_and_report(files.clone(), instance_path, client, report).await?;
    // Tried again, as a player who lacks a mod cannot play with the others.
    files.retain(|file| entries.iter().any(|e| e.state == ModState::DownloadFailed && e.file_name == file.file_name));
    entries.retain(|entry| entry.state != ModState::DownloadFailed);
    entries.extend(download_project_files(files, instance_path, client).await?);
    modrinth::name_modrinth_entries(&mut entries, client).await;
    Ok(entries)
}

/// Install the modpack version `source` as a new instance, and return its folder.
pub async fn install_modpack(job: Job<'_>, category: String, source: DownloadSource, state: &AppState) -> Result<PathBuf, Error> {
    match source {
        DownloadSource::CurseForge { .. } => CurseForge::install(job, category, source, state).await,
        DownloadSource::Modrinth { .. } => Modrinth::install(job, category, source, state).await,
        DownloadSource::Manual => Err(no_site()),
    }
}

/// The same into a new instance's folder that the caller made, but without what the
/// task keeps, and without the record that would make the folder an instance.
pub async fn install_modpack_into(task: PackTask<'_>, category: String, source: DownloadSource) -> Result<(), Error> {
    match source {
        DownloadSource::CurseForge { .. } => CurseForge::install_into(task, category, source).await?,
        DownloadSource::Modrinth { .. } => Modrinth::install_into(task, category, source).await?,
        DownloadSource::Manual => return Err(no_site()),
    };
    Ok(())
}

/// Install another version of an instance's modpack over it, or the same one again.
pub async fn upgrade_modpack(task: PackTask<'_>, source: DownloadSource) -> Result<(), Error> {
    match source {
        DownloadSource::CurseForge { .. } => CurseForge::upgrade(task, source).await,
        DownloadSource::Modrinth { .. } => Modrinth::upgrade(task, source).await,
        DownloadSource::Manual => Err(no_site()),
    }
}

/// Download the files of an instance's modpack that did not arrive before.
pub async fn retry_modpack(task: PackTask<'_>, source: DownloadSource) -> Result<(), Error> {
    task.job.step("Downloading missing mods");
    match source {
        DownloadSource::CurseForge { .. } => CurseForge::retry(&task, source).await,
        DownloadSource::Modrinth { .. } => Modrinth::retry(&task, source).await,
        DownloadSource::Manual => Err(no_site()),
    }
}

fn no_site() -> Error {
    Error::Unsupported("a modpack without a site cannot be downloaded".to_string())
}

/// Do `download` for each item, three at a time and each in a task of its own.
/// The results come in the items' order. `report` gets how many of how many are
/// done. Only a task that panics makes this fail.
async fn download_each<T, R, F>(
    items: Vec<T>,
    download: impl Fn(T) -> F,
    report: impl Fn(usize, usize),
) -> Result<Vec<R>, Error>
where
    F: Future<Output = R> + Send + 'static,
    R: Send + 'static,
{
    let semaphore = Arc::new(Semaphore::new(3));
    let start = |item| {
        let (semaphore, download) = (Arc::clone(&semaphore), download(item));
        tokio::spawn(async move {
            let _permit = semaphore.acquire_owned().await;
            download.await
        })
    };
    let tasks: Vec<_> = items.into_iter().map(start).collect();
    let total = tasks.len();
    let mut results = Vec::with_capacity(total);
    for task in tasks {
        results.push(task.await.map_err(|e| Error::ChildProcess(format!("download task panicked: {e}")))?);
        report(results.len(), total);
    }
    Ok(results)
}

/// Download already-resolved project files into the instance, three at a time.
/// Per-file failures never abort the batch: a file that can't be fetched yields
/// a `DownloadFailed` modlist entry (mods only) so the user can link a jar by
/// hand. Resource packs are downloaded but not returned (the modlist is mods
/// only). Only a task panic propagates as `Err`.
pub async fn download_project_files(
    files: Vec<ProjectFileInfo>,
    instance_path: &Path,
    client: &Client,
) -> Result<Vec<ModListEntry>, Error> {
    download_and_report(files, instance_path, client, |_, _| {}).await
}

/// As [`download_project_files`], telling `report` how many of how many are done.
async fn download_and_report(
    files: Vec<ProjectFileInfo>,
    instance_path: &Path,
    client: &Client,
    report: impl Fn(usize, usize),
) -> Result<Vec<ModListEntry>, Error> {
    let download = |file| {
        let (instance_path, client) = (instance_path.to_path_buf(), client.clone());
        async move { download_project_file(file, &instance_path, &client).await }
    };
    let entries = download_each(files, download, report).await?;
    entries.into_iter().filter_map(Result::transpose).collect()
}

/// Download one resolved file to its type-appropriate subdir. A missing SHA-1,
/// a CurseForge file with downloads disabled (mirrored from Modrinth by SHA-1
/// when possible), or a failed fetch all yield a `DownloadFailed` entry rather
/// than an error. Returns `None` for resource packs (downloaded, untracked).
async fn download_project_file(
    file: ProjectFileInfo,
    instance_path: &Path,
    client: &Client,
) -> Result<Option<ModListEntry>, Error> {
    let dir = instance_path.join(file.target.directory());
    std::fs::create_dir_all(&dir)?;
    let dest = dir.join(&file.file_name);
    let written = dest.clone();

    let download_result = if !is_bare_file_name(&file.file_name) {
        // The name is the site's, not ours. A name that would escape its own
        // directory is recorded like any other unfetchable file rather than
        // aborting the batch — link_mods applies the same guard before writing.
        Err(Error::Invalid(format!(
            "project file '{}' is not a plain file name",
            file.file_name
        )))
    } else if file.sha1.is_empty() {
        Err(Error::Invalid(format!(
            "project file {} has no SHA-1 hash",
            file.file_name
        )))
    } else if let Some(url) = &file.download_url {
        download_resource(client, url, &file.sha1, dest).await
    } else if matches!(file.source, DownloadSource::CurseForge { .. }) {
        warn!(
            "CurseForge restricts downloads for file {}, falling back to Modrinth lookup by SHA-1",
            file.file_name
        );
        modrinth::download_file_by_sha1(&file.sha1, dest, client).await
    } else {
        Err(Error::Invalid(format!(
            "project file {} has no download URL",
            file.file_name
        )))
    };

    let state = match download_result {
        Ok(()) => ModState::Enabled,
        Err(e) => {
            warn!(
                "download failed for {}: {e}; marking for manual install",
                file.file_name
            );
            ModState::DownloadFailed
        }
    };

    let track = file.target.tracks_modlist() || state == ModState::DownloadFailed;
    Ok(track.then(|| {
        let mut entry = file.to_modlist_entry(state);
        // CurseForge publishes no size for some files. The jar is on disk now,
        // so measure it rather than listing the mod as 0 B forever.
        if entry.size == 0 && entry.state == ModState::Enabled {
            match std::fs::metadata(&written) {
                Ok(meta) => entry.size = meta.len(),
                Err(e) => warn!("cannot size {}: {e}", entry.file_name),
            }
        }
        entry
    }))
}

/// Where the user can fetch a failed file by hand.
pub async fn project_page_url(
    source: &DownloadSource,
    api_key: &str,
    client: &Client,
) -> Result<String, Error> {
    match source {
        DownloadSource::CurseForge { project_id, file_id } => {
            curseforge::project_file_page_url(*project_id, *file_id, api_key, client).await
        }
        DownloadSource::Modrinth { project_id, version_id } => {
            Ok(format!("https://modrinth.com/project/{project_id}/version/{version_id}"))
        }
        DownloadSource::Manual => Err(Error::Unsupported(
            "a hand-added file has no project page".to_string(),
        )),
    }
}

/// Which format a modpack file is, decided by the index it carries rather than
/// its extension — a `.mrpack` is a zip, and either format may reach us under
/// either name.
fn detect_format(zip_path: &Path) -> Result<ModpackFormat, Error> {
    let mut archive = open_zip(zip_path)?;
    if archive.by_name("modrinth.index.json").is_ok() {
        return Ok(ModpackFormat::Modrinth);
    }
    if archive.by_name("manifest.json").is_ok() {
        return Ok(ModpackFormat::CurseForge);
    }
    Err(Error::Invalid(format!(
        "{} carries neither manifest.json nor modrinth.index.json, so it is not a modpack",
        zip_path.display()
    )))
}

/// Read a modpack file on disk, in whichever of the two supported formats it
/// turns out to be.
pub fn read_local_modpack(zip_path: &Path) -> Result<LocalModpackInfo, Error> {
    match detect_format(zip_path)? {
        ModpackFormat::CurseForge => CurseForge::read_local(zip_path),
        ModpackFormat::Modrinth => Modrinth::read_local(zip_path),
    }
}

/// Install from a zip the user already has, rather than one fetched by id.
pub async fn install_modpack_from_file(job: Job<'_>, category: String, zip_path: &Path, state: &AppState) -> Result<(), Error> {
    match detect_format(zip_path)? {
        ModpackFormat::CurseForge => CurseForge::install_file(job, category, zip_path, state).await,
        ModpackFormat::Modrinth => Modrinth::install_file(job, category, zip_path, state).await,
    }
}
