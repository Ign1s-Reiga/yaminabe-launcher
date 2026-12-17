use crate::bin_dir;
use std::path::PathBuf;
use crate::install_task::{run_within, INSTALLER_TIME_LIMIT};
use yaminabe_launcher_shared::datamodels::ModLoader;
use yaminabe_launcher_shared::error::Error;

pub async fn run_installer(
    loader: &ModLoader,
    installer_path: PathBuf,
    mc_version: &str,
    loader_version: &str,
) -> Result<(), Error> {
    let mut cmd = tokio::process::Command::new("java");
    cmd.args([
        "-jar", &installer_path.to_string_lossy(),
        "client",
        "-dir", &bin_dir().to_string_lossy(),
        "-mcversion", mc_version,
        "-loader", loader_version,
        "-noprofile",
    ]);
    let status = run_within(&mut cmd, INSTALLER_TIME_LIMIT).await
        .map_err(|e| Error::ChildProcess(format!("[{loader}] running installer: {e}")))?;
    std::fs::remove_file(&installer_path).ok();

    if !status.success() {
        return Err(Error::ChildProcess(format!("[{loader}] installer exited with {status}")));
    }

    Ok(())
}
