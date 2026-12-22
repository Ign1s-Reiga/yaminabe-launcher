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

    // Both are written whole, the jar first: the manifest must not read while
    // the jar is still cut off.
    write_unless_same(&libraries_dir().join(maven_coord_to_path(universal_coord)), universal_jar_bytes)?;
    write_unless_same(&version_manifest_path(&version_id), version_info_text.as_bytes())?;

    Ok(version_id)
}

/// Write `bytes` to `path` unless it already holds them. Every install runs
/// this, so an installed version is left untouched, and a file an older release
/// left cut off is replaced.
fn write_unless_same(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    if std::fs::read(path).ok().as_deref() != Some(bytes) {
        crate::json::write_file(path, bytes)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::write_unless_same;

    /// A missing file is written, and one an older release left cut off is
    /// replaced by the installer's bytes.
    #[test]
    fn a_missing_or_cut_off_file_gets_the_installers_bytes() {
        let dir = std::env::temp_dir().join(format!("yaminabe-forge-v1-{}", std::process::id()));
        let jar = dir.join("forge.jar");
        write_unless_same(&jar, b"whole jar").unwrap();
        assert_eq!(std::fs::read(&jar).unwrap(), b"whole jar");
        std::fs::write(&jar, b"whole").unwrap();
        write_unless_same(&jar, b"whole jar").unwrap();
        assert_eq!(std::fs::read(&jar).unwrap(), b"whole jar");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
