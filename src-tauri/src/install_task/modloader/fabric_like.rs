use crate::bin_dir;
use std::path::PathBuf;
use yaminabe_launcher_shared::datamodels::ModLoader;
use yaminabe_launcher_shared::error::Error;

pub async fn run_installer(
    loader: &ModLoader,
    installer_path: PathBuf,
    mc_version: &str,
    loader_version: &str,
) -> Result<(), Error> {
    let status = tokio::process::Command::new("java")
        .args([
            "-jar", &installer_path.to_string_lossy(),
            "client",
            "-dir", &bin_dir().to_string_lossy(),
            "-mcversion", mc_version,
            "-loader", loader_version,
            "-noprofile",
        ])
        .status()
        .await
        .map_err(|e| Error::ChildProcess(format!("[{loader}] running installer: {e}")))?;
    std::fs::remove_file(&installer_path).ok();

    if !status.success() {
        return Err(Error::ChildProcess(format!("[{loader}] installer exited with {status}")));
    }

    Ok(())
}
