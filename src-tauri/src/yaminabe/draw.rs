use std::time::Duration;

use log::warn;
use yaminabe_launcher_shared::datamodels::{
    DownloadSource, ModLoader, ModProjectInfo, ModProjectSearchResults, Platform, ProjectFileReleaseType, ProjectId, Recipe,
};
use yaminabe_launcher_shared::error::Error;

use crate::mod_repo::ModBuild;

/// CurseForge refuses to list anything after its first 10,000 results, which come 50
/// at a time.
const CURSEFORGE_REACH: u32 = 9_950;

/// How many draws in a row may find nothing that fits.
const MAX_MISSES: u32 = 40;

/// The most mods that may come along because one mod needs them.
const MAX_NEEDED: usize = 20;

/// Fabric API on Modrinth and CurseForge, and what Quilt has instead of it on Modrinth.
const FABRIC_API: (&str, u32) = ("P7dR8mSH", 306_612);
const QUILTED_FABRIC_API: &str = "qvIfYCYJ";

/// Where mods come from. The tests have one of their own.
pub trait Market: Sync {
    /// The mods for the recipe's game from `index` on, with the most downloads first.
    fn page(&self, site: Platform, index: u32) -> impl Future<Output = Result<ModProjectSearchResults, Error>> + Send;

    /// The builds of a mod for the recipe's game version and `loader`, newest first.
    fn builds(&self, id: &ProjectId, loader: &ModLoader) -> impl Future<Output = Result<Vec<ModBuild>, Error>> + Send;
}

/// Draw `count` random mods from `sites`, and what they need. `report` gets how many
/// are drawn. A site that cannot be read is left out if another one can.
pub async fn draw(
    market: &impl Market,
    recipe: &Recipe,
    sites: &[Platform],
    count: u32,
    report: impl Fn(u32) + Send,
) -> Result<Vec<DownloadSource>, Error> {
    let mut pools = Vec::new();
    let mut failed = None;
    for site in sites {
        match pool(market, *site, recipe.min_downloads).await {
            Ok(size) => pools.push((*site, size)),
            Err(e) => {
                warn!("nothing is drawn from {site:?}: {e}");
                failed = Some((*site, e));
            }
        }
    }
    let outage = match failed {
        Some((_, e)) if pools.is_empty() => return Err(e),
        Some((site, e)) => format!(" {site:?} could not be read, so its mods are missing: {e}"),
        None => String::new(),
    };
    let total: u32 = pools.iter().map(|(_, size)| size).sum();
    let mut pot: Vec<ModBuild> = Vec::new();
    let (mut drawn, mut misses) = (0, 0);
    while drawn < count {
        if total == 0 || misses == MAX_MISSES {
            return Err(Error::Room(format!(
                "only {drawn} of {count} mods could be found that fit together. Loosen the filters, or throw in fewer.{outage}"
            )));
        }
        match draw_one(market, recipe, &pools, random_below(total)?, &pot).await {
            Ok(Some(new)) => {
                pot.extend(new);
                drawn += 1;
                misses = 0;
                report(drawn);
                continue;
            }
            Ok(None) => {}
            Err(e) => {
                warn!("a drawn mod could not be looked up: {e}");
                let pause = if matches!(e, Error::RateLimitExceeded(_)) { 10 } else { 1 };
                tokio::time::sleep(Duration::from_secs(pause)).await;
            }
        }
        misses += 1;
    }
    Ok(pot.into_iter().map(|build| build.file.source).collect())
}

/// The first mod from the `ticket`-th on that may go in, with what it needs.
async fn draw_one(
    market: &impl Market,
    recipe: &Recipe,
    pools: &[(Platform, u32)],
    mut ticket: u32,
    pot: &[ModBuild],
) -> Result<Option<Vec<ModBuild>>, Error> {
    for (site, size) in pools {
        if ticket >= *size {
            ticket -= size;
            continue;
        }
        let page = market.page(*site, ticket).await?;
        return match page.items.into_iter().find(|found| is_allowed(recipe, found)) {
            Some(found) => {
                let has_modrinth = pools.iter().any(|(site, _)| *site == Platform::Modrinth);
                with_needed(market, recipe, pot, &found.id, has_modrinth).await
            }
            None => Ok(None),
        };
    }
    Ok(None)
}

fn is_allowed(recipe: &Recipe, found: &ModProjectInfo) -> bool {
    found.download_count >= recipe.min_downloads
        && !recipe.bans(&found.name)
        && !recipe.left_out.iter().any(|kind| found.category.iter().any(|name| kind.covers(name)))
}

/// How many mods of a site have at least `min_downloads`. The list is sorted by them,
/// so that a few looks into it are enough.
async fn pool(market: &impl Market, site: Platform, min_downloads: u64) -> Result<u32, Error> {
    let total = market.page(site, 0).await?.total;
    let mut most = if site == Platform::CurseForge { total.min(CURSEFORGE_REACH) } else { total };
    if min_downloads == 0 {
        return Ok(most);
    }
    let mut least = 0;
    while least < most {
        let middle = least + (most - least) / 2;
        let page = market.page(site, middle).await?.items;
        match page.iter().take_while(|found| found.download_count >= min_downloads).count() as u32 {
            0 => most = middle,
            enough if enough < page.len() as u32 => return Ok((middle + enough).min(most)),
            all => least = middle + all,
        }
    }
    Ok(most)
}

/// The mod `id` and those it needs, without what is in the `pot`. `None` if it does
/// not fit in. `has_modrinth` is false while Modrinth is down.
async fn with_needed(
    market: &impl Market,
    recipe: &Recipe,
    pot: &[ModBuild],
    id: &ProjectId,
    has_modrinth: bool,
) -> Result<Option<Vec<ModBuild>>, Error> {
    let mut new: Vec<ModBuild> = Vec::new();
    let mut wanted = vec![id.clone()];
    while let Some(id) = wanted.pop() {
        let is_drawn = new.is_empty();
        if pot.iter().chain(&new).any(|there| there.is_of(&id) || (is_fabric_api(&id) && is_quilted_or_plain(there))) {
            if is_drawn { return Ok(None) } else { continue }
        }
        // Quilt's own version has more in it than Fabric API, and the game takes only one.
        if id == quilted_fabric_api() && pot.iter().chain(&new).any(is_quilted_or_plain) {
            return Ok(None);
        }
        let Some(build) = find_build(market, &recipe.mod_loader, &id, has_modrinth).await? else { return Ok(None) };
        if recipe.bans(&build.file.project_name) || new.len() > MAX_NEEDED {
            return Ok(None);
        }
        if pot.iter().chain(&new).any(|there| is_same_mod(there, &build)) {
            if is_drawn { return Ok(None) } else { continue }
        }
        wanted.extend(build.needs.iter().cloned());
        new.push(build);
    }
    // shortcut: a conflict is only seen between mods of one site, as each names the
    // others by its own IDs; compare the IDs inside the jars if that turns out to matter.
    let clashes = |a: &ModBuild, b: &ModBuild| a.conflicts.iter().any(|id| b.is_of(id));
    let fits = new.iter().all(|a| pot.iter().chain(&new).all(|b| !clashes(a, b) && !clashes(b, a)));
    Ok(fits.then_some(new))
}

fn is_fabric_api(id: &ProjectId) -> bool {
    match id {
        ProjectId::Modrinth(id) => id == FABRIC_API.0,
        ProjectId::CurseForge(id) => *id == FABRIC_API.1,
    }
}

fn quilted_fabric_api() -> ProjectId {
    ProjectId::Modrinth(QUILTED_FABRIC_API.into())
}

/// Whether a build is Fabric API, or Quilt's own version of it, which also serves the
/// mods that need Fabric API.
fn is_quilted_or_plain(build: &ModBuild) -> bool {
    build.file.source.project_id().is_some_and(|id| is_fabric_api(&id) || id == quilted_fabric_api())
}

/// The build of a mod to take. Quilt also runs the builds for Fabric, and many mods that
/// others need have no build of their own for it.
async fn find_build(
    market: &impl Market,
    loader: &ModLoader,
    id: &ProjectId,
    has_modrinth: bool,
) -> Result<Option<ModBuild>, Error> {
    let own = best(market.builds(id, loader).await?);
    if own.is_some() || *loader != ModLoader::Quilt {
        return Ok(own);
    }
    if is_fabric_api(id) && has_modrinth {
        let quilted = best(market.builds(&quilted_fabric_api(), loader).await?);
        if quilted.is_some() {
            return Ok(quilted);
        }
    }
    Ok(best(market.builds(id, &ModLoader::Fabric).await?))
}

/// The newest build that every launcher can download, a release if there is one.
fn best(mut builds: Vec<ModBuild>) -> Option<ModBuild> {
    builds.retain(|build| {
        let file = &build.file;
        file.download_url.is_some() && !file.sha1.is_empty() && file.file_name.to_lowercase().ends_with(".jar")
    });
    let of = |kind| builds.iter().position(|build| build.file.release_type == kind);
    let index = of(ProjectFileReleaseType::Release).or_else(|| of(ProjectFileReleaseType::Beta))?;
    Some(builds.swap_remove(index))
}

/// Whether two builds are of one mod, which can be on both sites. The game does not
/// start with a mod that is there twice.
fn is_same_mod(a: &ModBuild, b: &ModBuild) -> bool {
    let (name, other) = (plain_name(&a.file.project_name), plain_name(&b.file.project_name));
    a.file.sha1.eq_ignore_ascii_case(&b.file.sha1)
        || a.file.file_name.eq_ignore_ascii_case(&b.file.file_name)
        || (!name.is_empty() && name == other)
}

/// A mod's name without what differs between the sites, such as "(Forge/Fabric)".
fn plain_name(name: &str) -> String {
    let mut depth = 0u32;
    let mut plain = String::new();
    for c in name.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            c if depth == 0 && c.is_alphanumeric() => plain.extend(c.to_lowercase()),
            _ => {}
        }
    }
    plain
}

fn random_below(limit: u32) -> Result<u32, Error> {
    let mut bytes = [0; 8];
    getrandom::fill(&mut bytes).map_err(std::io::Error::other)?;
    Ok((u64::from_le_bytes(bytes) % u64::from(limit)) as u32)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use yaminabe_launcher_shared::datamodels::{ModCategory, ProjectFileInfo, ProjectFileTarget};

    pub fn recipe() -> Recipe {
        Recipe {
            name: "Pot".into(),
            game_version: "1.20.1".into(),
            mod_loader: ModLoader::Fabric,
            mod_loader_version: "0.16.0".into(),
            min_downloads: 0,
            left_out: Vec::new(),
            banned: Vec::new(),
            max_each: 10,
        }
    }

    fn modrinth(id: &str) -> ProjectId {
        ProjectId::Modrinth(id.into())
    }

    fn build(id: &str, name: &str) -> ModBuild {
        ModBuild {
            file: ProjectFileInfo {
                source: DownloadSource::Modrinth { project_id: id.into(), version_id: format!("{id}-v") },
                target: ProjectFileTarget::Mod,
                release_type: ProjectFileReleaseType::Release,
                file_name: format!("{id}.jar"),
                download_url: Some("https://example.invalid".into()),
                display_name: String::new(),
                project_name: name.into(),
                icon_url: None,
                sha1: id.into(),
                size: 1,
            },
            needs: Vec::new(),
            conflicts: Vec::new(),
        }
    }

    /// Mods with their downloads and category, the most downloaded first. CurseForge is down.
    struct Stall(Vec<(ModBuild, u64, &'static str)>);

    impl Market for Stall {
        async fn page(&self, site: Platform, index: u32) -> Result<ModProjectSearchResults, Error> {
            if site == Platform::CurseForge {
                return Err(Error::HttpRequestRejected(503, String::new()));
            }
            let items = self.0.iter().skip(index as usize).take(50).map(|(build, downloads, category)| ModProjectInfo {
                id: build.file.source.project_id().unwrap(),
                name: build.file.project_name.clone(),
                summary: String::new(),
                logo_url: None,
                download_count: *downloads,
                game_versions: Vec::new(),
                category: vec![category.to_string()],
                primary_category_id: 0,
            });
            Ok(ModProjectSearchResults { items: items.collect(), total: self.0.len() as u32 })
        }

        async fn builds(&self, id: &ProjectId, _: &ModLoader) -> Result<Vec<ModBuild>, Error> {
            Ok(self.0.iter().filter(|(build, ..)| build.is_of(id)).map(|(build, ..)| build.clone()).collect())
        }
    }

    fn ids(sources: &[DownloadSource]) -> Vec<String> {
        let mut ids: Vec<String> =
            sources.iter().map(|s| s.project_id().unwrap().modrinth().unwrap().to_string()).collect();
        ids.sort();
        ids
    }

    #[tokio::test]
    async fn the_filters_leave_mods_out() {
        let mut needy = build("needy", "Needy");
        needy.needs = vec![modrinth("lib")];
        let mut cursed = build("cursed", "Cursed");
        cursed.needs = vec![modrinth("banned")];
        let stall = Stall(vec![
            (build("lib", "Some Lib"), 900, "library"),
            (needy, 800, "magic"),
            (build("banned", "Awful Mod"), 700, "food"),
            (cursed, 600, "food"),
            (build("rare", "Rare"), 5, "food"),
        ]);
        let recipe =
            Recipe { min_downloads: 100, left_out: vec![ModCategory::Library], banned: vec!["awful".into()], ..recipe() };
        let sites = [Platform::Modrinth];
        assert_eq!(pool(&stall, Platform::Modrinth, 100).await.unwrap(), 4);
        // The library only comes along with the mod that needs it.
        assert_eq!(ids(&draw(&stall, &recipe, &sites, 1, |_| {}).await.unwrap()), ["lib", "needy"]);
        assert!(draw(&stall, &recipe, &sites, 2, |_| {}).await.unwrap_err().to_string().contains("1 of 2"));
    }

    #[tokio::test]
    async fn a_site_that_is_down_is_left_out() {
        let stall = Stall(vec![(build("a", "A"), 1, "")]);
        let both = [Platform::Modrinth, Platform::CurseForge];
        assert_eq!(ids(&draw(&stall, &recipe(), &both, 1, |_| {}).await.unwrap()), ["a"]);
        let error = draw(&Stall(Vec::new()), &recipe(), &both, 1, |_| {}).await.unwrap_err().to_string();
        assert!(error.contains("CurseForge could not be read"), "{error}");
        let error = draw(&stall, &recipe(), &both[1..], 1, |_| {}).await.unwrap_err();
        assert!(matches!(error, Error::HttpRequestRejected(503, _)));
    }

    #[tokio::test]
    async fn no_mod_is_in_twice_or_with_one_it_conflicts_with() {
        let mut enemy = build("enemy", "Enemy");
        enemy.conflicts = vec![modrinth("a")];
        let twin = build("twin", "Fabric API (Fabric)");
        let pot = [build("a", "A"), build("api", "Fabric API")];
        let mut needy = build("needy", "Needy");
        needy.needs = vec![modrinth("twin"), modrinth("a")];
        let mut lost = build("lost", "Lost");
        lost.needs = vec![modrinth("gone")];
        let stall = Stall([enemy, twin, needy, lost, pot[0].clone()].map(|b| (b, 1, "")).to_vec());
        let fits = async |id: &str| with_needed(&stall, &recipe(), &pot, &modrinth(id), true).await.unwrap().map(|new| new.len());
        assert_eq!(fits("a").await, None);
        assert_eq!(fits("twin").await, None);
        assert_eq!(fits("enemy").await, None);
        assert_eq!(fits("lost").await, None);
        assert_eq!(fits("needy").await, Some(1), "what it needs is there");
    }

    /// Mods with the loader that each is for, and whether Modrinth is down.
    struct Loaders(Vec<(ModBuild, ModLoader)>, bool);

    impl Market for Loaders {
        async fn page(&self, _: Platform, _: u32) -> Result<ModProjectSearchResults, Error> {
            unreachable!("nothing is drawn")
        }

        async fn builds(&self, id: &ProjectId, loader: &ModLoader) -> Result<Vec<ModBuild>, Error> {
            if self.1 && *id == modrinth(QUILTED_FABRIC_API) {
                return Err(Error::HttpRequestRejected(503, String::new()));
            }
            Ok(self.0.iter().filter(|(build, of)| build.is_of(id) && of == loader).map(|(build, _)| build.clone()).collect())
        }
    }

    #[tokio::test]
    async fn quilt_takes_what_a_mod_needs_from_fabric() {
        let needing = |id: &str, needs: &[&str]| {
            let mut build = build(id, id);
            build.needs = needs.iter().map(|id| modrinth(id)).collect();
            (build, ModLoader::Quilt)
        };
        let mut market = Loaders(vec![
            needing("a", &[FABRIC_API.0, "lib"]),
            (build(FABRIC_API.0, "Fabric API"), ModLoader::Fabric),
            (build("lib", "Lib"), ModLoader::Fabric),
        ], false);
        let quilt = Recipe { mod_loader: ModLoader::Quilt, ..recipe() };
        let with = async |market: &Loaders, recipe: &Recipe, pot: &[ModBuild]| {
            let new = with_needed(market, recipe, pot, &modrinth("a"), !market.1).await.unwrap()?;
            Some(ids(&new.into_iter().map(|build| build.file.source).collect::<Vec<_>>()))
        };
        assert_eq!(with(&market, &quilt, &[]).await.unwrap(), [FABRIC_API.0, "a", "lib"]);
        assert_eq!(with(&market, &Recipe { mod_loader: ModLoader::Forge, ..recipe() }, &[]).await, None);

        let quilted = build(QUILTED_FABRIC_API, "QFAPI");
        market.0.push((quilted.clone(), ModLoader::Quilt));
        assert_eq!(with(&market, &quilt, &[]).await.unwrap(), ["a", "lib", QUILTED_FABRIC_API]);
        assert_eq!(with(&market, &quilt, &[quilted]).await.unwrap(), ["a", "lib"], "it is there already");
        let fabric = [build(FABRIC_API.0, "Fabric API")];
        assert_eq!(with(&market, &quilt, &fabric).await.unwrap(), ["a", "lib"], "one of the two is enough");
        market.1 = true;
        assert_eq!(with(&market, &quilt, &[]).await.unwrap(), [FABRIC_API.0, "a", "lib"]);
        // A short error is for the draw to wait out, and does not change what is taken.
        assert!(with_needed(&market, &quilt, &[], &modrinth("a"), true).await.is_err());

        market.1 = false;
        market.0.push(needing("b", &[QUILTED_FABRIC_API]));
        let b = async |pot: &[ModBuild]| with_needed(&market, &quilt, pot, &modrinth("b"), true).await.unwrap();
        assert!(b(&fabric).await.is_none(), "Fabric API lacks what Quilt's own version has");
        assert_eq!(b(&[]).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn the_end_of_a_long_list_is_found() {
        let stall = Stall((0..1234u64).map(|i| (build(&i.to_string(), ""), 5000 - i, "")).collect());
        for (min, size) in [(0, 1234), (1, 1234), (4999, 2), (4500, 501), (6000, 0)] {
            assert_eq!(pool(&stall, Platform::Modrinth, min).await.unwrap(), size, "{min}");
        }
    }

    #[test]
    fn a_release_that_can_be_downloaded_is_taken() {
        let of = |id: &str, kind| {
            let mut build = build(id, "");
            build.file.release_type = kind;
            build
        };
        let mut locked = of("locked", ProjectFileReleaseType::Release);
        locked.file.download_url = None;
        let beta = of("beta", ProjectFileReleaseType::Beta);
        let builds = vec![of("alpha", ProjectFileReleaseType::Alpha), locked, beta, of("old", ProjectFileReleaseType::Release)];
        assert_eq!(best(builds.clone()).unwrap().file.sha1, "old");
        assert_eq!(best(builds[..3].to_vec()).unwrap().file.sha1, "beta");
        assert!(best(builds[..2].to_vec()).is_none());
    }
}
