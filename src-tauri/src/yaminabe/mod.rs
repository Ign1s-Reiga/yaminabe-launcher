mod draw;
mod room;

use std::path::Path;

use yaminabe_launcher_shared::datamodels::{
    InstanceMeta, ModProjectSearchResults, ModState, Platform, ProjectFileTarget, ProjectId, ProjectSortField, Recipe,
    SearchOptions,
};
use yaminabe_launcher_shared::error::Error;

use crate::AppState;
use crate::commands::cloud::free_name;
use crate::commands::instance::{create_instance_dir, instance_meta_file, upsert_modlist_entries};
use crate::install_task::ensure_game_and_loader;
use crate::job::Job;
use crate::json::write_json;
use crate::mod_repo::{self, ModBuild};
pub use draw::draw;
use draw::Market;
pub use room::{Guest, Room, Table};

/// The mods of CurseForge and Modrinth for a recipe's game.
pub struct Sites<'a> {
    pub recipe: &'a Recipe,
    pub client: &'a reqwest::Client,
    pub api_key: &'a str,
}

impl Market for Sites<'_> {
    async fn page(&self, site: Platform, index: u32) -> Result<ModProjectSearchResults, Error> {
        let option = SearchOptions {
            index,
            target: ProjectFileTarget::Mod,
            game_version: Some(self.recipe.game_version.clone()),
            mod_loader: Some(self.recipe.mod_loader.clone()),
            sort: ProjectSortField::TotalDownloads,
            platform: site,
            ..Default::default()
        };
        mod_repo::search_projects(&option, self.client, self.api_key).await
    }

    async fn builds(&self, id: &ProjectId) -> Result<Vec<ModBuild>, Error> {
        let Recipe { game_version, mod_loader, .. } = self.recipe;
        mod_repo::list_mod_builds(id, game_version, mod_loader, self.client, self.api_key).await
    }
}

const MISSING: &str = "Some mods could not be downloaded. The Mods tab shows which, and lets you add their files.";

/// Install what a room has served as a new instance.
pub async fn install(job: Job<'_>, table: Table, state: &AppState) -> Result<(), Error> {
    let Table { recipe, players, pot, .. } = table;
    let root = state.install_dir();
    let name = free_name(Path::new(&root), &recipe.name);
    let dir = create_instance_dir(&root, &name)?;
    let mod_loader_version = Some(recipe.mod_loader_version);
    let version_id =
        ensure_game_and_loader(job, &recipe.game_version, &recipe.mod_loader, &mod_loader_version, state).await?;
    job.step("Downloading the secret mods");
    let report = |done, total| job.step(&format!("Downloading the secret mods: {done} of {total}"));
    let api_key = state.curseforge_api_key();
    let entries = mod_repo::download_mods_of(&pot, dir.path(), &state.http_client, &api_key, report).await?;
    // One that is missing has to be seen to be added by hand.
    let (missing, whole): (Vec<_>, Vec<_>) = entries.iter().partition(|entry| entry.state == ModState::DownloadFailed);
    let description = if missing.is_empty() { String::new() } else { MISSING.into() };
    let hidden_mods = whole.into_iter().map(|entry| entry.file_name.clone()).collect();
    upsert_modlist_entries(dir.path(), entries)?;
    let meta = InstanceMeta {
        id: job.id.to_string(),
        name,
        game_version: recipe.game_version,
        mod_loader: recipe.mod_loader,
        mod_loader_version,
        version_id,
        category: "Yaminabe".into(),
        ram_mb: state.settings.read().unwrap().memory_mb,
        description,
        players,
        hidden_mods,
        ..Default::default()
    };
    write_json(instance_meta_file(dir.path()), &meta)?;
    dir.finish();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asks the real Modrinth: `cargo test -- --ignored a_real_pot --nocapture`.
    #[tokio::test]
    #[ignore = "needs the internet"]
    async fn a_real_pot_is_drawn_and_downloaded() {
        let client = reqwest::Client::builder().read_timeout(std::time::Duration::from_secs(20)).build().unwrap();
        let recipe = Recipe {
            min_downloads: 100_000,
            left_out: vec![yaminabe_launcher_shared::datamodels::ModCategory::Library],
            ..draw::tests::recipe()
        };
        let sites = Sites { recipe: &recipe, client: &client, api_key: "" };
        let started = std::time::Instant::now();
        let pot = draw(&sites, &recipe, &[Platform::Modrinth], 3, |_| {}).await.unwrap();
        println!("{} mods in {:?}", pot.len(), started.elapsed());
        let dir = std::env::temp_dir().join(format!("yaminabe-pot-{}", std::process::id()));
        let entries = mod_repo::download_mods_of(&pot, &dir, &client, "", |_, _| {}).await.unwrap();
        for entry in &entries {
            println!("{:?} {} ({})", entry.state, entry.project_name, entry.file_name);
        }
        assert_eq!(entries.len(), pot.len());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
