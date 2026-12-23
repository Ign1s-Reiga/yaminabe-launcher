use serde::{Deserialize, Serialize};
use tauri::State;
use yaminabe_launcher_shared::datamodels::{GameVersion, LoaderVersion, ReleaseType};
use yaminabe_launcher_shared::error::Error;
use crate::{versions_dir, AppState};
use crate::http_utils::{fetch_json, rejected_status};
use log::warn;
use std::collections::HashMap;
use std::time::Duration;

const VERSION_MANIFEST_URL: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";

#[derive(Debug, Deserialize)]
pub struct LatestVersion {
    pub release: String,
    pub snapshot: String,
}

#[derive(Debug, Deserialize)]
pub struct VersionManifest {
    pub latest: LatestVersion,
    pub versions: Vec<VersionMetadata>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionMetadata {
    pub id: String,
    #[serde(rename = "type")]
    pub rel_type: ReleaseType,
    #[serde(rename = "url")]
    pub manifest_url: String,
    pub sha1: String,
}

async fn fetch_minecraft_versions(
    client: &reqwest::Client,
) -> Result<VersionManifest, Error> {
    let cache_path = versions_dir().join("version_manifest.json");
    let lm_path = versions_dir().join("version_manifest.json.lastmodified");

    let mut req = client.get(VERSION_MANIFEST_URL);

    if cache_path.exists() {
        if let Ok(lm) = std::fs::read_to_string(&lm_path) {
            let lm = lm.trim().to_string();
            if !lm.is_empty() {
                req = req.header("If-Modified-Since", lm);
            }
        }
    }

    let resp = req.send().await?;

    let text = if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
        std::fs::read_to_string(&cache_path)?
    } else {
        if !resp.status().is_success() {
            return Err(rejected_status(resp.status(), VERSION_MANIFEST_URL));
        }

        let last_modified = resp.headers()
            .get("last-modified")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());

        let text = resp.text().await?;

        std::fs::write(&cache_path, &text)?;
        if let Some(lm) = last_modified {
            std::fs::write(&lm_path, lm)?;
        }
        text
    };
    Ok(serde_json::from_str::<VersionManifest>(&text)?)
}

pub async fn fetch_loader_versions(
    kind: &str,
    mc_version: &str,
    client: &reqwest::Client,
) -> Result<Vec<LoaderVersion>, Error> {
    #[derive(Deserialize)]
    struct Response {
        loaders: Vec<LoaderVersion>,
    }
    let url = format!("https://api.feed-the-beast.com/v1/modpacks/loaders/{mc_version}/{kind}");
    let recommended = async {
        Ok::<_, Error>(if kind == "forge" { forge_recommended(client, mc_version).await } else { None })
    };
    // A failed FTB list is reported at once, without waiting for Forge's.
    let (response, recommended) = tokio::try_join!(fetch_json(client, &url).send::<Response>(), recommended)?;
    let mut loaders = response.loaders;
    // FTB lists some versions oldest-first, and the wizard picks the first one.
    loaders.sort_by_cached_key(|l| std::cmp::Reverse(version_key(&l.version)));
    if let Some(recommended) = recommended {
        put_first(&mut loaders, &recommended);
    }
    Ok(loaders)
}

/// The build Forge recommends for `mc_version`, from its promotions list. Its
/// newest build is often ahead of that one and not yet recommended.
async fn forge_recommended(client: &reqwest::Client, mc_version: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Promotions {
        promos: HashMap<String, String>,
    }
    let url = "https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json";
    // It only sets the order, so the wizard doesn't wait long for it.
    match fetch_json(client, url).timeout(Duration::from_secs(5)).send::<Promotions>().await {
        Ok(mut promotions) => promotions.promos.remove(&format!("{mc_version}-recommended")),
        Err(e) => {
            warn!("cannot read Forge's recommended builds: {e}");
            None
        }
    }
}

/// Move `build` to the front. FTB lists some builds with a suffix, such as
/// `10.13.4.1614-1.7.10` for Forge's `10.13.4.1614`.
fn put_first(loaders: &mut [LoaderVersion], build: &str) {
    let is_build = |l: &LoaderVersion| {
        l.version.strip_prefix(build).is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
    };
    if let Some(i) = loaders.iter().position(is_build) {
        loaders[..=i].rotate_right(1);
    }
}

/// Numeric parts of a loader version before any `-` suffix, for sorting:
/// `10.13.4.1614-1.7.10` → `[10, 13, 4, 1614]`.
fn version_key(version: &str) -> Vec<u64> {
    let release = version.split('-').next().unwrap_or_default();
    release.split('.').map(|n| n.parse().unwrap_or(0)).collect()
}

/// Mojang's version list, fetched once and kept. The fetch at startup fails when
/// the network is not up yet, so whatever needs the list then tries again.
pub async fn minecraft_versions(state: &AppState) -> Result<&VersionManifest, Error> {
    if let Some(manifest) = state.mc_versions.get() {
        return Ok(manifest);
    }
    let manifest = fetch_minecraft_versions(&state.http_client).await?;
    Ok(state.mc_versions.get_or_init(|| manifest))
}

#[tauri::command]
pub async fn get_minecraft_versions(state: State<'_, AppState>) -> Result<Vec<GameVersion>, Error> {
    Ok(minecraft_versions(&state).await?.versions.iter().map(|v| GameVersion {
        id: 0,
        version_string: v.id.clone(),
        release_type: v.rel_type.clone(),
    }).collect())
}

#[tauri::command]
pub async fn get_modloader_versions(
    kind: String,
    mc_version: String,
    state: State<'_, AppState>,
) -> Result<Vec<LoaderVersion>, Error> {
    fetch_loader_versions(&kind, &mc_version, &state.http_client).await
}

#[cfg(test)]
mod tests {
    use yaminabe_launcher_shared::datamodels::LoaderVersion;
    use super::{put_first, version_key};

    #[test]
    fn loader_versions_sort_newest_first() {
        let newest_first = |mut versions: Vec<&'static str>| {
            versions.sort_by_cached_key(|v| std::cmp::Reverse(version_key(v)));
            versions
        };
        assert_eq!(newest_first(vec!["47.0.0", "47.4.29", "47.10.1", "47.4.3"]), ["47.10.1", "47.4.29", "47.4.3", "47.0.0"]);
        assert_eq!(
            newest_first(vec!["10.12.2.1149-prerelease", "10.13.4.1448-1.7.10", "10.13.4.1614-1.7.10"]),
            ["10.13.4.1614-1.7.10", "10.13.4.1448-1.7.10", "10.12.2.1149-prerelease"],
        );
    }

    #[test]
    fn the_recommended_forge_build_comes_first() {
        let loader = |version: &str| LoaderVersion {
            id: 0,
            version: version.into(),
            game_version: "1.7.10".into(),
            loader_type: "forge".into(),
        };
        let mut loaders = vec![loader("10.13.4.1614-1.7.10"), loader("10.13.4.1558-1.7.10"), loader("10.13.4.155-1.7.10")];
        put_first(&mut loaders, "10.13.4.155");
        let versions: Vec<&str> = loaders.iter().map(|l| l.version.as_str()).collect();
        assert_eq!(versions, ["10.13.4.155-1.7.10", "10.13.4.1614-1.7.10", "10.13.4.1558-1.7.10"]);
        put_first(&mut loaders, "47.4.28");
        assert_eq!(loaders[0].version, "10.13.4.155-1.7.10");
    }
}
