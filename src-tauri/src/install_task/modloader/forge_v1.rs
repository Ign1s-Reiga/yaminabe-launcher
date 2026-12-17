use std::path::Path;
use serde::Deserialize;
use yaminabe_launcher_shared::error::Error;
use yaminabe_launcher_shared::datamodels::ClientManifest;
use crate::libraries_dir;
use crate::install_task::{installer_archive, maven_coord_to_path};
use super::version_manifest_path;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstallProfile {
    install: InstallInfo,
    version_info: ClientManifest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstallInfo {
    file_path: String,
    path: String,
}

pub fn install(installer_path: &Path) -> Result<String, Error> {
    let profile: InstallProfile = {
        let text = installer_archive::read_entry_str(installer_path, "install_profile.json")?;
        serde_json::from_str(&text)?
    };
    let universal_jar_bytes = installer_archive::read_entry_bytes(installer_path, &profile.install.file_path)?;

    // V1 nests the version manifest inside install_profile.json, so re-serialize
    // it back out for on-disk storage.
    let version_info_text = serde_json::to_string(&profile.version_info)?;

    install_from_parsed(
        &profile.version_info,
        &version_info_text,
        &profile.install.path,
        &universal_jar_bytes,
    )
}

/// Install a pre-1.13-style Forge client from an already-parsed version manifest
/// plus the universal jar bytes. That jar is the `net.minecraftforge:forge:<ver>`
/// library at `universal_coord`, not a patched client: FMLTweaker applies the
/// binpatches inside it at runtime.
///
/// `version_info_text` is written verbatim, since re-serializing `version_info`
/// would drop any field its struct does not know. The other libraries are left
/// to `ensure_libraries`, which `ensure_forge` runs once this returns.
pub fn install_from_parsed(
    version_info: &ClientManifest,
    version_info_text: &str,
    universal_coord: &str,
    universal_jar_bytes: &[u8],
) -> Result<String, Error> {
    let version_id = version_info.id.clone()
        .ok_or_else(|| Error::Invalid("Forge V1 version manifest is missing top-level `id`".to_string()))?;

    // Place the universal jar before the manifest: the caller gates re-install
    // on the manifest's existence, so a present manifest must imply the jar is
    // already on disk.
    let universal_path = libraries_dir().join(maven_coord_to_path(universal_coord));
    if !universal_path.exists() {
        if let Some(parent) = universal_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&universal_path, universal_jar_bytes)?;
    }

    let manifest_path = version_manifest_path(&version_id);
    if let Some(version_dir) = manifest_path.parent() {
        std::fs::create_dir_all(version_dir)?;
    }
    std::fs::write(&manifest_path, version_info_text)?;

    Ok(version_id)
}
