use std::path::{Path, PathBuf};

use yaminabe_launcher_shared::datamodels::{DownloadSource, InstanceMeta, LocalModpackInfo, ModLoader};
use yaminabe_launcher_shared::error::Error;

use super::backup::PackBackup;
use super::pack_files::is_kept;
use crate::AppState;
use crate::commands::instance::{create_instance_dir, instance_meta_file};
use crate::install_task::ensure_game_and_loader;
use crate::job::Job;
use crate::json::write_json;

/// One install or upgrade of a modpack into an instance.
#[derive(Clone, Copy)]
pub struct PackTask<'a> {
    pub job: Job<'a>,
    /// The instance's folder.
    pub dir: &'a Path,
    /// The instance's files and folders that the pack neither writes to nor
    /// deletes from, as the sync brings what is in them.
    pub keep: &'a [String],
    pub state: &'a AppState,
}

impl PackTask<'_> {
    /// Whether the pack must leave its file `relative` alone.
    pub fn keeps(&self, relative: &str) -> bool {
        is_kept(relative, self.keep)
    }

    /// Whether the mods are kept. The launcher's records of what the pack installed
    /// came along with them, so these are right already and stay too.
    pub fn keeps_mods(&self) -> bool {
        self.keeps("mods/")
    }

    /// Install the game and mod loader that the pack is for.
    pub async fn ensure_game(
        &self,
        mc_version: String,
        mod_loader: ModLoader,
        loader_version: Option<String>,
    ) -> Result<PackGame, Error> {
        let version_id =
            ensure_game_and_loader(self.job, &mc_version, &mod_loader, &loader_version, self.state).await?;
        Ok(PackGame { mc_version, mod_loader, loader_version, version_id })
    }
}

/// The installed game that a pack is for.
pub struct PackGame {
    pub mc_version: String,
    pub mod_loader: ModLoader,
    loader_version: Option<String>,
    version_id: String,
}

impl PackGame {
    /// Note in the instance's record that it runs this game now.
    pub fn record_in(&self, meta: &mut InstanceMeta) {
        meta.game_version = self.mc_version.clone();
        meta.mod_loader = self.mod_loader.clone();
        meta.mod_loader_version = self.loader_version.clone();
        meta.version_id = self.version_id.clone();
    }
}

/// A pack's zip in the instance's cache, removed when dropped: by then what it
/// holds is in the instance.
pub struct StagedZip(pub PathBuf);

impl Drop for StagedZip {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).ok();
    }
}

/// A site that modpacks come from, with its own pack format. A site says how to
/// download a pack and what its zip holds. The steps around that are the same for
/// all of them, and written once here.
pub trait PackSite {
    /// Describe a pack's zip on disk without installing it.
    fn read_local(zip: &Path) -> Result<LocalModpackInfo, Error>;

    /// Download the zip of the version `source` into the instance's cache.
    fn download_zip(task: &PackTask<'_>, source: &DownloadSource) -> impl Future<Output = Result<PathBuf, Error>> + Send;

    /// Install a zip into a new instance's folder, and return its record, which the
    /// caller writes once all is there. `source` is where the instance says it came from.
    fn install_zip(
        task: &PackTask<'_>,
        zip: &Path,
        source: DownloadSource,
        category: String,
    ) -> impl Future<Output = Result<InstanceMeta, Error>> + Send;

    /// Install a zip over an instance of the same pack.
    fn upgrade_zip(
        task: &PackTask<'_>,
        zip: &Path,
        source: DownloadSource,
    ) -> impl Future<Output = Result<(), Error>> + Send;

    /// Download the files of the installed version `source` that did not arrive before,
    /// and change nothing else.
    fn retry(task: &PackTask<'_>, source: DownloadSource) -> impl Future<Output = Result<(), Error>> + Send;

    /// Install the version `source` as a new instance. If that fails, its folder
    /// goes, so that it does not block another try under the same name.
    fn install(
        job: Job<'_>,
        category: String,
        source: DownloadSource,
        state: &AppState,
    ) -> impl Future<Output = Result<(), Error>> + Send {
        async move {
            let dir = create_instance_dir(&state.install_dir(), job.name)?;
            let task = PackTask { job, dir: dir.path(), keep: &[], state };
            let meta = Self::install_into(task, category, source).await?;
            write_json(instance_meta_file(dir.path()), &meta)?;
            dir.finish();
            Ok(())
        }
    }

    /// Install the version `source` into a new instance's folder that the caller made,
    /// and return the record for it.
    fn install_into(
        task: PackTask<'_>,
        category: String,
        source: DownloadSource,
    ) -> impl Future<Output = Result<InstanceMeta, Error>> + Send {
        async move {
            task.job.step("Downloading modpack");
            let zip = StagedZip(Self::download_zip(&task, &source).await?);
            Self::install_zip(&task, &zip.0, source, category).await
        }
    }

    /// Install a zip the user already has, which stays where it is. It does not
    /// say which project it came from, so the instance cannot be upgraded.
    fn install_file(
        job: Job<'_>,
        category: String,
        zip: &Path,
        state: &AppState,
    ) -> impl Future<Output = Result<(), Error>> + Send {
        async move {
            let dir = create_instance_dir(&state.install_dir(), job.name)?;
            let task = PackTask { job, dir: dir.path(), keep: &[], state };
            let meta = Self::install_zip(&task, zip, DownloadSource::Manual, category).await?;
            write_json(instance_meta_file(dir.path()), &meta)?;
            dir.finish();
            Ok(())
        }
    }

    /// Install the version `source` over the instance. Its worlds stay as they are, as
    /// one that the pack ships has been played since.
    fn upgrade(task: PackTask<'_>, source: DownloadSource) -> impl Future<Output = Result<(), Error>> + Send {
        async move {
            let mut keep = task.keep.to_vec();
            if task.dir.join("saves").exists() {
                keep.push("saves".to_string());
            }
            let task = PackTask { keep: &keep, ..task };
            task.job.step("Downloading modpack");
            let zip = StagedZip(Self::download_zip(&task, &source).await?);
            Self::upgrade_zip(&task, &zip.0, source).await?;
            PackBackup::of(task.dir).finish()
        }
    }
}
