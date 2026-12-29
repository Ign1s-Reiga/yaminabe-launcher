mod modloader;
mod vanilla;
pub mod installer_archive;

pub use modloader::{ensure_fabric, ensure_forge, ensure_neoforge, ensure_quilt, version_manifest_path};

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::Duration;
use log::{info, warn};
use tokio::io::{AsyncRead, AsyncReadExt};
use yaminabe_launcher_shared::datamodels::ModLoader;
use yaminabe_launcher_shared::error::Error;
use yaminabe_launcher_shared::datamodels::ClientManifest;
use crate::commands::java::download_java_runtime;
use crate::commands::launch::kill_process_tree;
use crate::commands::minecraft::minecraft_versions;
use crate::job::Job;
use crate::sandbox::{Process, Sandbox, spawn_unsandboxed};
use crate::{libraries_dir, versions_dir, AppState};
use crate::http_utils::download_resource;
use crate::maven::MavenCoords;

// ── Vanilla ───────────────────────────────────────────────────────────────────

pub async fn ensure_vanilla(
    mc_version: &str,
    state: &AppState,
) -> Result<String, Error> {
    let version_dir = versions_dir().join(mc_version);
    std::fs::create_dir_all(&version_dir)?;

    let client_path = version_dir.join(format!("{mc_version}.jar"));
    let client_manifest_path = version_dir.join(format!("{mc_version}.json"));

    if !client_manifest_path.exists() {
        let version_metadata = minecraft_versions(state).await?
            .versions
            .iter().find(|v| v.id == mc_version)
            .ok_or_else(|| Error::Invalid(format!(
                "Minecraft version '{mc_version}' not present in the Mojang version manifest"
            )))?;

        download_resource(&state.http_client, &version_metadata.manifest_url, &version_metadata.sha1, client_manifest_path.clone()).await?
    }

    let text = std::fs::read_to_string(&client_manifest_path)?;
    let manifest = serde_json::from_str::<ClientManifest>(&text)?;

    if !client_path.exists() {
        let client_metadata = manifest.downloads.get("client")
            .ok_or_else(|| Error::Invalid(format!(
                "version manifest for '{mc_version}' has no client download entry"
            )))?;
        download_resource(&state.http_client, &client_metadata.url, &client_metadata.sha1, client_path).await?
    }

    info!("Downloaded vanilla Minecraft {mc_version}");

    vanilla::pre_download_libraries(mc_version, &state.http_client).await?;
    if let Err(e) = vanilla::pre_download_log_config(mc_version, &state.http_client).await {
        log::warn!("log config pre-download failed for {mc_version}: {e}");
    }
    Ok(mc_version.to_string())
}

/// Whether `versions` holds both the manifest of `version_id` and the client jar
/// of `mc_version`. The jar is downloaded after the game's manifest, so an
/// install cut off between them leaves only the manifest.
pub fn has_game_files(versions: &Path, version_id: &str, mc_version: &str) -> bool {
    versions.join(version_id).join(format!("{version_id}.json")).exists()
        && versions.join(mc_version).join(format!("{mc_version}.jar")).exists()
}

/// Held for a whole game and loader install. Installer jars go to fixed temp
/// paths and Forge's processors write shared files, so two installs at once
/// break each other.
static INSTALL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Longest one installer process may run. Every other install waits for it, so
/// one that hangs has to end. Generous, since Forge rewrites the whole client.
const INSTALLER_TIME_LIMIT: Duration = Duration::from_secs(15 * 60);

/// Run `cmd` to its end, or kill it once `limit` has passed. What it started is
/// killed too, as a Java launcher can start the real one and wait for it.
async fn run_within(cmd: &mut tokio::process::Command, limit: Duration) -> std::io::Result<ExitStatus> {
    let mut child = spawn_unsandboxed(cmd.kill_on_drop(true))?;
    if let Ok(status) = tokio::time::timeout(limit, child.wait()).await {
        return status;
    }
    if let Some(pid) = child.id()
        && let Err(e) = kill_process_tree(pid).await
    {
        warn!("cannot stop installer process {pid}: {e}");
    }
    // Waits for the child the tree kill ended, or on Linux and macOS ends one
    // that ignored SIGTERM. Its error is only logged: the timeout is the news.
    if let Err(e) = child.kill().await {
        warn!("cannot stop installer process: {e}");
    }
    Err(std::io::Error::other(format!("stopped, not finished after {} s", limit.as_secs())))
}

/// Most of a failed installer step's error output that goes into the log.
const ERROR_OUTPUT_LIMIT: usize = 64 * 1024;

/// Read `output` to its end, and return only its last `limit` bytes.
async fn read_last(mut output: impl AsyncRead + Unpin, limit: usize) -> std::io::Result<Vec<u8>> {
    let (mut last, mut chunk) = (Vec::new(), [0; 8192]);
    loop {
        let read = output.read(&mut chunk).await?;
        if read == 0 {
            return Ok(last);
        }
        last.extend_from_slice(&chunk[..read]);
        last.drain(..last.len().saturating_sub(limit));
    }
}

/// Run one step of a mod loader's installer to its end, and return its exit code.
async fn run_installer_step(sandbox: Option<&Sandbox>, java: &Path, args: &[String]) -> Result<i32, Error> {
    let Some(sandbox) = sandbox else {
        let mut cmd = tokio::process::Command::new(java);
        cmd.args(args);
        #[cfg(windows)]
        cmd.creation_flags(0x08000000);
        return Ok(run_within(&mut cmd, INSTALLER_TIME_LIMIT).await?.code().unwrap_or(-1));
    };
    let Process { mut stdout, stderr, mut exit, stop, .. } = sandbox.spawn(&java.to_string_lossy(), args, libraries_dir())?;
    let run = async {
        let mut quiet = tokio::io::sink();
        // Both at once, as the step waits while its output is not read.
        let (out, errors, exit) = tokio::join!(
            tokio::io::copy(&mut stdout, &mut quiet),
            read_last(stderr, ERROR_OUTPUT_LIMIT),
            &mut exit,
        );
        out?;
        let errors = errors?;
        let exit_code = exit?;
        if exit_code != 0 {
            warn!("installer step failed in the sandbox: {}", String::from_utf8_lossy(&errors));
        }
        Ok(exit_code)
    };
    let finished = tokio::time::timeout(INSTALLER_TIME_LIMIT, run).await;
    if let Ok(result) = finished {
        return result;
    }
    // Waited for, so that it does not still write when the next install starts.
    if let Some(stop) = stop {
        stop();
        exit.await?;
    }
    Err(Error::ChildProcess(format!("stopped, not finished after {} s", INSTALLER_TIME_LIMIT.as_secs())))
}

/// Ensure the vanilla client, its Java runtime and (if any) the mod loader for
/// `mc_version` are installed, returning the `versions/<id>` the launch path should use. Shared
/// by instance creation, modpack install, and modpack upgrade.
pub async fn ensure_game_and_loader(
    job: Job<'_>,
    mc_version: &str,
    mod_loader: &ModLoader,
    loader_version: &Option<String>,
    state: &AppState,
) -> Result<String, Error> {
    let _install = match INSTALL_LOCK.try_lock() {
        Ok(guard) => guard,
        Err(_) => {
            job.step("Waiting for another install");
            INSTALL_LOCK.lock().await
        }
    };
    let http_client = &state.http_client;
    job.step(&format!("Downloading Minecraft {mc_version}"));
    let vanilla_version_id = ensure_vanilla(mc_version, state).await?;

    // Before the loader, as Forge's installer steps run on it.
    let java_component = load_manifest(&vanilla_version_id)?.java_version
        .map(|v| v.component)
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| "java-runtime-epsilon".to_string());
    job.step(&format!("Downloading Java ({java_component})"));
    let java = download_java_runtime(&java_component, http_client).await
        .map_err(|e| Error::Invalid(format!("failed to download recommended JRE '{java_component}': {e}")))?
        .with_file_name("java.exe");

    let require_loader_version = || loader_version.as_deref()
        .ok_or_else(|| Error::Invalid(format!("Mod loader version required for {mod_loader}")));
    let loader_version_id = match mod_loader {
        ModLoader::Fabric => {
            job.step("Installing Fabric");
            Some(ensure_fabric(mc_version, require_loader_version()?, http_client).await?)
        }
        ModLoader::Quilt => {
            job.step("Installing Quilt");
            Some(ensure_quilt(mc_version, require_loader_version()?, http_client).await?)
        }
        ModLoader::Forge => {
            job.step("Installing Forge");
            Some(ensure_forge(mc_version, require_loader_version()?, &java, http_client).await?)
        }
        ModLoader::NeoForge => {
            job.step("Installing NeoForge");
            Some(ensure_neoforge(mc_version, require_loader_version()?, &java, http_client).await?)
        }
        ModLoader::Vanilla => None,
    };
    // The loader's own version manifest takes precedence; Vanilla instances
    // fall back to the bare MC id.
    Ok(loader_version_id.unwrap_or(vanilla_version_id))
}

// ── Shared library pre-download (install + launch) ────────────────────────────

/// Read `versions/<id>/<id>.json` as written, without its `inheritsFrom` parent.
pub fn load_manifest(version_id: &str) -> Result<ClientManifest, Error> {
    let text = std::fs::read_to_string(version_manifest_path(version_id))?;
    Ok(serde_json::from_str(&text)?)
}

/// Download every classpath library referenced by `versions/<id>/<id>.json`
/// (and, one level up, its `inheritsFrom` parent) that is not already on disk.
///
/// Handles both manifest schemas: modern entries carry `downloads.artifact`
/// with an explicit path + URL; legacy (pre-1.13 Forge) entries are bare maven
/// coordinates whose jar lives at `<url base>/<maven path>`, defaulting to the
/// Mojang library repo when no `url` is given.
///
/// Native (`natives`-bearing) entries are skipped — their classifier jars are
/// unpacked separately and never go on the classpath. Entries already present
/// on disk are skipped, so this is safe to call repeatedly (it runs again
/// before launch to backfill anything an install left behind).
pub async fn ensure_libraries(version_id: &str, client: &reqwest::Client) -> Result<(), Error> {
    const DEFAULT_MAVEN: &str = "https://libraries.minecraft.net/";

    let mut manifests = vec![load_manifest(version_id)?];
    if let Some(parent) = manifests[0].inherits_from.clone() {
        manifests.push(load_manifest(&parent)?);
    }

    let mut seen: HashSet<String> = HashSet::new();
    for manifest in &manifests {
        for lib in &manifest.libraries {
            if !seen.insert(lib.name.clone()) { continue; }

            // Pre-1.13 natives: the DLLs/SOs live in a classifier jar that
            // `extract_natives` later unpacks; missing here = empty
            // java.library.path = LWJGL/JNI failure at runtime.
            if let Some(key) = lib.natives.get("windows").map(|s| s.replace("${arch}", "64")) {
                let Some(classifiers) = lib.downloads.as_ref().and_then(|d| d.classifiers.as_ref()) else {
                    continue;
                };
                let Some(artifact) = classifiers.get(&key) else { continue; };
                if artifact.url.is_empty() { continue; }
                let Some(path) = artifact.path.as_deref() else { continue; };
                let dest = libraries_dir().join(path);
                if dest.exists() { continue; }
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                download_resource(client, &artifact.url, &artifact.sha1, dest).await?;
                continue;
            }

            if let Some(artifact) = lib.downloads.as_ref().and_then(|d| d.artifact.as_ref()) {
                if artifact.url.is_empty() { continue; }
                let Some(path) = artifact.path.as_deref() else { continue; };
                let dest = libraries_dir().join(path);
                if dest.exists() { continue; }
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                download_resource(client, &artifact.url, &artifact.sha1, dest).await?;
            } else {
                let dest = libraries_dir().join(maven_coord_to_path(&lib.name));
                if dest.exists() { continue; }
                let base = lib.url.as_deref().filter(|u| !u.is_empty()).unwrap_or(DEFAULT_MAVEN);
                MavenCoords::new(base, &lib.name)
                    .checksums(&lib.checksums)
                    .download(client, libraries_dir())
                    .await?;
            }
        }
    }

    info!("Ensured libraries for {version_id}");
    Ok(())
}

/// Convert a Maven coordinate (`group:artifact:version[:classifier][@ext]`)
/// into the relative path used under `libraries/`. Lenient: missing parts
/// become empty path segments rather than an error, since most callers want
/// "build a best-effort path, then check if it exists on disk".
pub fn maven_coord_to_path(coord: &str) -> PathBuf {
    let (coord, ext) = coord.rsplit_once('@').unwrap_or((coord, "jar"));
    let mut parts = coord.splitn(4, ':');
    let group = parts.next().unwrap_or_default();
    let artifact = parts.next().unwrap_or_default();
    let version = parts.next().unwrap_or_default();
    let filename = match parts.next() {
        Some(cls) => format!("{artifact}-{version}-{cls}.{ext}"),
        None => format!("{artifact}-{version}.{ext}"),
    };
    group.split('.').collect::<PathBuf>().join(artifact).join(version).join(filename)
}

#[cfg(test)]
mod tests {
    use super::{has_game_files, read_last, run_within};
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    use tokio::process::Command;

    /// An install cut off after the game's manifest has no client jar yet, so the
    /// next launch has to install again, with or without a mod loader.
    #[test]
    fn a_game_without_its_client_jar_is_not_installed() {
        let versions = std::env::temp_dir().join("yaminabe-has-game-files");
        std::fs::remove_dir_all(&versions).ok();
        for id in ["1.21", "fabric-1.21"] {
            std::fs::create_dir_all(versions.join(id)).expect("create dir");
            std::fs::write(versions.join(id).join(format!("{id}.json")), "{}").expect("write");
        }
        assert!(!has_game_files(&versions, "1.21", "1.21"));
        assert!(!has_game_files(&versions, "fabric-1.21", "1.21"));

        std::fs::write(versions.join("1.21/1.21.jar"), "").expect("write");
        assert!(has_game_files(&versions, "1.21", "1.21"));
        assert!(has_game_files(&versions, "fabric-1.21", "1.21"));
        assert!(!has_game_files(&versions, "quilt-1.21", "1.21"));
        std::fs::remove_dir_all(&versions).ok();
    }

    #[tokio::test]
    async fn only_the_end_of_a_long_output_is_kept() {
        let output = [vec![b'a'; 20_000], b"the end".to_vec()].concat();
        assert_eq!(read_last(&output[..], 7).await.expect("read"), b"the end");
        assert_eq!(read_last(&b"short"[..], 7).await.expect("read"), b"short");
    }

    /// Every other install waits for the running one, so a process that hangs
    /// has to be given up on, also one that ignores SIGTERM.
    #[tokio::test]
    async fn a_process_that_hangs_is_given_up_on() {
        let (program, args) = if cfg!(windows) {
            ("ping", ["-n", "60", "127.0.0.1"].as_slice())
        } else {
            ("sh", ["-c", "trap '' TERM; sleep 60"].as_slice())
        };
        let mut cmd = Command::new(program);
        cmd.args(args).stdout(Stdio::null());
        let started = Instant::now();

        assert!(run_within(&mut cmd, Duration::from_millis(200)).await.is_err());

        assert!(started.elapsed() < Duration::from_secs(30));
    }

    /// The process that hangs may be one the command started, as with Oracle's
    /// `java`. Left running, it would write the files the next install writes.
    #[cfg(windows)]
    #[tokio::test]
    async fn what_a_process_started_is_stopped_with_it() {
        let dir = std::env::temp_dir().join("yaminabe-run-within-tree");
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).expect("create dir");
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", "cmd", "/C", "for /L %i in (1,1,60) do @(echo 1 >>beat & ping -n 2 127.0.0.1 >nul)"])
            .current_dir(&dir);
        let beats = || std::fs::metadata(dir.join("beat")).map_or(0, |beat| beat.len());

        assert!(run_within(&mut cmd, Duration::from_secs(1)).await.is_err());

        let stopped_at = beats();
        assert!(stopped_at > 0, "the inner process ran");
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(beats(), stopped_at, "and was stopped with the outer one");
        std::fs::remove_dir_all(&dir).ok();
    }
}
