mod links;
mod relay;
#[cfg(windows)]
mod windows;
#[cfg(not(windows))]
#[path = "unsupported.rs"]
mod windows;

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Mutex;

use yaminabe_launcher_shared::datamodels::{NetworkLevel, SandboxSettings};
use yaminabe_launcher_shared::error::Error;

use crate::caches_dir;
use crate::commands::instance::instance_meta_file;

pub use self::links::{
    forget as forget_links, remember as remember_links, remove_new as remove_new_links,
};
pub use self::windows::{delete_game_container, is_supported};
use self::windows::{Access, Container};

/// A program that was started, sandboxed or not.
pub struct Process {
    pub pid: Option<u32>,
    pub stdout: tokio::process::ChildStdout,
    pub stderr: tokio::process::ChildStderr,
    /// Its exit code, once it and all that it started has ended.
    pub exit: Pin<Box<dyn Future<Output = std::io::Result<i32>> + Send>>,
    /// Ends a sandboxed program with all it started. `exit` tells when that is done.
    pub stop: Option<Box<dyn Fn() + Send + Sync>>,
}

/// Held while a program that runs for long is started. Windows gives a new program all
/// handles that can be inherited at that moment, and one that holds the end of another's
/// output would keep that output from ending.
static STARTING: Mutex<()> = Mutex::new(());

/// Start `command`, but not while a sandboxed program is being started.
pub fn spawn_unsandboxed(command: &mut tokio::process::Command) -> std::io::Result<tokio::process::Child> {
    let _starting = STARTING.lock().unwrap();
    command.spawn()
}

/// A place that a program cannot get out of, enforced by the system.
pub struct Sandbox {
    container: Container,
    /// What the program must not be able to read, by which it is checked that the
    /// sandbox holds.
    check: PathBuf,
    allowed_domains: Option<Vec<String>>,
    clipboard: bool,
}

impl Sandbox {
    /// For the game of the instance `id` in `dir`, which can write there, except to
    /// the launcher's own folder. It can read what all instances share.
    pub fn for_game(id: &str, dir: &Path, java: &str, settings: &SandboxSettings) -> Result<Self, Error> {
        let allowed_domains = settings.allowed_domains();
        let container = Container::for_game(id, allowed_domains.is_none())?;
        container.allow(dir, Access::Instance)?;
        container.allow_java(java)?;
        Ok(Self { container, check: instance_meta_file(dir), allowed_domains, clipboard: settings.clipboard })
    }

    /// For the steps of a mod loader's installer: other people's programs, which may
    /// write to `folders` and read `file`. They download Minecraft's own name lists.
    pub fn for_installer(java: &str, folders: &[&Path], file: &Path) -> Result<Self, Error> {
        let strict = SandboxSettings { network: NetworkLevel::Strict, ..SandboxSettings::default() };
        let check = caches_dir().join("sandbox-check");
        std::fs::write(&check, "A sandboxed program must not read this.")?;
        let container = Container::for_installer()?;
        for folder in folders {
            container.allow(folder, Access::Write)?;
        }
        container.allow(file, Access::Read)?;
        container.allow_java(java)?;
        Ok(Self { container, check, allowed_domains: strict.allowed_domains(), clipboard: false })
    }

    /// A folder for what the program unpacks, as it cannot write next to the libraries.
    pub fn temp_dir(&self) -> PathBuf {
        self.container.temp_dir()
    }

    /// Start `java` in `dir`. No error is a reason to start it without the sandbox.
    pub fn spawn(&self, java: &str, args: &[String], dir: &Path) -> Result<Process, Error> {
        self.container.spawn(java, args, dir, &self.check, self.allowed_domains.clone(), self.clipboard)
            .map_err(|e| Error::ChildProcess(format!("starting Java in the sandbox: {e}")))
    }
}
