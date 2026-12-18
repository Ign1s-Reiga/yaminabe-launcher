mod fabric_like;
mod forge_v1;
mod forge_v2;

use super::installer_archive;
use crate::http_utils::{fetch_json, rejected_status};
use crate::maven::MavenCoords;
use crate::{temp_dir, versions_dir};
use log::{info, warn};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use yaminabe_launcher_shared::datamodels::{ClientManifest, ModLoader};
use yaminabe_launcher_shared::error::Error;

// ── Path helpers (visible to submodules and other commands) ──────────────────

/// The on-disk path of `versions/<version_id>/<version_id>.json` — the
/// canonical Mojang version manifest for a given installed version. Used by
/// every consumer that reads or writes a per-version JSON, which is many.
pub fn version_manifest_path(version_id: &str) -> PathBuf {
    versions_dir()
        .join(version_id)
        .join(format!("{version_id}.json"))
}

/// Whether a version's manifest is there and reads. One that an older release
/// left cut off or empty is installed again instead of breaking every launch.
fn is_installed(manifest: &Path) -> bool {
    crate::json::read_json::<ClientManifest>(manifest).is_ok()
}

#[derive(Debug, Deserialize)]
struct FabricLikeMetadata {
    maven: String,
}

async fn ensure_fabric_like(
    loader: ModLoader,
    meta_url: &str,
    maven_url: &str,
    mc_version: &str,
    loader_version: &str,
    client: &reqwest::Client,
) -> Result<String, Error> {
    let installer_coords = fetch_json(client, &format!("{meta_url}installer/"))
        .send::<Vec<FabricLikeMetadata>>().await?
        .into_iter()
        .next()
        .ok_or_else(|| Error::Invalid(format!("No {loader} installer metadata available")))?
        .maven;

    let installer_path = MavenCoords::new(maven_url, &installer_coords)
        .download(client, temp_dir()).await?;

    fabric_like::run_installer(&loader, installer_path, mc_version, loader_version).await?;
    let version_id = fetch_json(
        client,
        &format!("{meta_url}loader/{mc_version}/{loader_version}/profile/json/"),
    ).send::<VersionInfo>().await?.id;
    super::ensure_libraries(&version_id, client).await?;

    info!("Installed {loader} - {loader_version} for MC {mc_version}");
    Ok(version_id)
}

pub async fn ensure_fabric(
    mc_version: &str,
    loader_version: &str,
    client: &reqwest::Client,
) -> Result<String, Error> {
    ensure_fabric_like(
        ModLoader::Fabric,
        "https://meta.fabricmc.net/v2/versions/",
        "https://maven.fabricmc.net/",
        mc_version,
        loader_version,
        client,
    ).await
}

pub async fn ensure_quilt(
    mc_version: &str,
    loader_version: &str,
    client: &reqwest::Client,
) -> Result<String, Error> {
    ensure_fabric_like(
        ModLoader::Quilt,
        "https://meta.quiltmc.org/v3/versions/",
        "https://maven.quiltmc.org/repository/release/",
        mc_version,
        loader_version,
        client,
    ).await
}

const FORGE_MAVEN: &str = "https://maven.minecraftforge.net/";

/// Forge maven artifact version (the `<ver>` in `net.minecraftforge:forge:<ver>`)
/// of `build`, found in the repo's `maven-metadata.xml`. Some eras add a suffix
/// (`-1.7.10`, `-1.10.0`, `-new`) or a pre-release MC (`1.7.10_pre4`) that a
/// modpack's plain `10.13.4.1614` does not carry.
fn forge_maven_version(metadata: &str, mc_version: &str, build: &str) -> Option<String> {
    metadata
        .split("<version>")
        .skip(1)
        .filter_map(|s| s.split_once("</version>").map(|(v, _)| v))
        .find(|v| v.split_once('-').is_some_and(|(mc, rest)| {
            (mc == mc_version || mc.starts_with(&format!("{mc_version}_")))
                && (rest == build || rest.starts_with(&format!("{build}-")))
        }))
        .map(str::to_string)
}

async fn fetch_forge_metadata(client: &reqwest::Client) -> Result<String, Error> {
    let metadata_url = format!("{FORGE_MAVEN}net/minecraftforge/forge/maven-metadata.xml");
    let resp = client.get(&metadata_url).send().await?;
    if !resp.status().is_success() {
        return Err(rejected_status(resp.status(), &metadata_url));
    }
    resp.text().await.map_err(Error::InvalidResponse)
}

pub async fn ensure_forge(
    mc_version: &str,
    loader_version: &str,
    client: &reqwest::Client,
) -> Result<String, Error> {
    let forge_build = loader_version
        .strip_prefix("forge-")
        .unwrap_or(loader_version);
    let (forge_version, list_error) = match fetch_forge_metadata(client).await {
        Ok(metadata) => (
            forge_maven_version(&metadata, mc_version, forge_build)
                .ok_or_else(|| Error::Invalid(format!("Forge {forge_build} is not published for Minecraft {mc_version}")))?,
            None,
        ),
        // Most builds carry no suffix, so the plain name still finds their installer.
        Err(e) => {
            warn!("cannot read Forge's version list, trying {mc_version}-{forge_build}: {e}");
            (format!("{mc_version}-{forge_build}"), Some(e))
        }
    };

    // Pre-1.6 (jar-mod era) is unsupported; the installer download 404s for
    // those MC versions, surfacing as a clean network error.
    let installer_path = MavenCoords::new(
        FORGE_MAVEN,
        &format!("net.minecraftforge:forge:{forge_version}"),
    ).resource_suffix("installer")
        .download(client, temp_dir()).await
        .map_err(|e| match list_error {
            Some(list_error) => Error::Invalid(format!(
                "Forge {forge_build} for Minecraft {mc_version} could not be downloaded ({e}). Forge's version list, which gives the full name of some builds, could not be read: {list_error}"
            )),
            None => e,
        })?;
    let install_type = detect_install_type(&installer_path)?;

    let version_id = match install_type {
        ForgeInstallType::V1 => {
            let version_id = read_v1_version(&installer_path)?;
            // `install_from_parsed` writes the universal jar before the
            // manifest, so a manifest that reads implies the jar is on disk too.
            if !is_installed(&version_manifest_path(&version_id)) {
                forge_v1::install(&installer_path)?;
            } else {
                info!("Forge {forge_build} already installed, skipping");
            }
            version_id
        }
        ForgeInstallType::V2 => {
            let version_id = read_v2_version(&installer_path)?;
            if is_installed(&version_manifest_path(&version_id)) {
                info!("Forge {forge_build} already installed, skipping installer");
            } else {
                forge_v2::install(&ModLoader::Forge, &installer_path, client).await?;
            }
            version_id
        }
    };
    // Also backfills what an earlier, interrupted install left out.
    super::ensure_libraries(&version_id, client).await?;

    info!("Installed Forge {forge_build} for MC {mc_version}");
    Ok(version_id)
}

pub async fn ensure_neoforge(
    mc_version: &str,
    loader_version: &str,
    client: &reqwest::Client,
) -> Result<String, Error> {
    let nf_version = loader_version
        .strip_prefix("neoforge-")
        .unwrap_or(loader_version);

    // Download the installer once up front so we can read the authoritative
    // version_id out of its `version.json` before deciding to skip.
    let installer_path = MavenCoords::new(
        "https://maven.neoforged.net/releases/",
        &format!("net.neoforged:neoforge:{nf_version}"),
    ).resource_suffix("installer")
        .download(client, temp_dir()).await?;

    let version_id = read_v2_version(&installer_path)?;

    // The installer writes the manifest last, after its processors ran;
    // ensure_libraries still backfills any library it left out.
    if is_installed(&version_manifest_path(&version_id)) {
        info!("NeoForge {nf_version} already installed, skipping installer");
    } else {
        forge_v2::install(&ModLoader::NeoForge, &installer_path, client).await?;
    }
    super::ensure_libraries(&version_id, client).await?;

    info!("Installed NeoForge {nf_version} for MC {mc_version}");
    Ok(version_id)
}

// ── Shared helpers (visible to submodules) ───────────────────────────────────

enum ForgeInstallType {
    V1,
    V2,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstallProfileV1 {
    version_info: VersionInfo,
}

#[derive(Deserialize)]
struct VersionInfo {
    id: String,
}

fn detect_install_type(installer_path: &std::path::Path) -> Result<ForgeInstallType, Error> {
    let mut zip = installer_archive::open(installer_path)?;
    if zip.by_name("install_profile.json").is_err() {
        return Err(Error::Unsupported(format!(
            "Forge installer at {} has no install_profile.json — pre-1.6 jar-mod-era Forge is not currently supported",
            installer_path.display()
        )));
    }
    Ok(if zip.by_name("version.json").is_ok() {
        ForgeInstallType::V2
    } else {
        ForgeInstallType::V1
    })
}

fn read_v1_version(installer_path: &std::path::Path) -> Result<String, Error> {
    let text = installer_archive::read_entry_str(installer_path, "install_profile.json")?;
    Ok(serde_json::from_str::<InstallProfileV1>(&text)?.version_info.id)
}

fn read_v2_version(installer_path: &std::path::Path) -> Result<String, Error> {
    let text = installer_archive::read_entry_str(installer_path, "version.json")?;
    Ok(serde_json::from_str::<VersionInfo>(&text)?.id)
}

#[cfg(test)]
mod tests {
    use super::{forge_maven_version, is_installed};

    /// A manifest cut off by a crash, or left empty, doesn't count as installed.
    #[test]
    fn only_a_manifest_that_reads_counts_as_installed() {
        let dir = std::env::temp_dir().join(format!("yaminabe-installed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = dir.join("1.20.1-forge-47.4.0.json");
        assert!(!is_installed(&manifest));
        let whole = r#"{"id":"1.20.1-forge-47.4.0","inheritsFrom":"1.20.1","mainClass":"cpw.mods.bootstraplauncher.BootstrapLauncher","libraries":[]}"#;
        for cut in ["", &whole[..whole.len() / 2]] {
            std::fs::write(&manifest, cut).unwrap();
            assert!(!is_installed(&manifest), "{cut:?}");
        }
        std::fs::write(&manifest, whole).unwrap();
        assert!(is_installed(&manifest));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    const METADATA: &str = "<metadata><versioning><versions>        <version>1.12.2-14.23.5.2859</version>        <version>1.10-12.18.0.2000-1.10.0</version>        <version>1.7.10-10.13.4.1614-1.7.10</version>        <version>1.7.10_pre4-10.12.2.1149-prerelease</version>        </versions></versioning></metadata>";

    #[test]
    fn a_forge_build_resolves_to_its_maven_version() {
        let cases = [
            ("1.12.2", "14.23.5.2859", Some("1.12.2-14.23.5.2859")),
            ("1.7.10", "10.13.4.1614", Some("1.7.10-10.13.4.1614-1.7.10")),
            ("1.7.10", "10.13.4.1614-1.7.10", Some("1.7.10-10.13.4.1614-1.7.10")),
            ("1.10", "12.18.0.2000", Some("1.10-12.18.0.2000-1.10.0")),
            ("1.7.10", "10.12.2.1149-prerelease", Some("1.7.10_pre4-10.12.2.1149-prerelease")),
            ("1.7.10", "10.13.4.161", None),
            ("1.12", "14.23.5.2859", None),
        ];
        for (mc, build, expected) in cases {
            assert_eq!(forge_maven_version(METADATA, mc, build).as_deref(), expected, "{mc} {build}");
        }
    }
}
