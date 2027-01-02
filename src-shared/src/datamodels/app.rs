use super::cloud::{SyncProvider, WebDavServer};
use super::minecraft::ModLoader;
use super::project::DownloadSource;
use super::sandbox::SandboxSettings;
use super::yaminabe::Player;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceMeta {
    pub id: String,
    pub name: String,
    pub game_version: String,
    pub mod_loader: ModLoader,
    pub mod_loader_version: Option<String>,
    #[serde(default)]
    pub version_id: String,
    pub category: String,
    pub ram_mb: u32,
    pub jvm_args: String,
    #[serde(default)]
    pub jre_path: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub window_width: u32,
    #[serde(default)]
    pub window_height: u32,
    #[serde(default)]
    pub origin: DownloadSource,
    /// When the instance was last launched, as epoch milliseconds. `None` for an
    /// instance that has never been played, which sorts it below every one that
    /// has. Written at launch, so it also covers instances created before it.
    #[serde(default)]
    pub last_played: Option<i64>,
    /// How many milliseconds its game ran on each computer, by its name and the ID
    /// that the launcher there gave itself. Left out while it is empty, as `sandbox` is.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub played: BTreeMap<String, u64>,
    /// Left out unless it was changed: the sync compares this record, so a new field
    /// would read as a change of every instance.
    #[serde(default, skip_serializing_if = "SandboxSettings::is_default")]
    pub sandbox: SandboxSettings,
    /// Who threw how many random mods into it, if it is a yaminabe.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub players: Vec<Player>,
    /// The files of the mods that stay secret until the user asks for each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_mods: Vec<String>,
}

impl InstanceMeta {
    /// How many milliseconds its game ran on all computers.
    pub fn play_ms(&self) -> u64 {
        self.played.values().fold(0, |sum, ms| sum.saturating_add(*ms))
    }

    /// Add what `played` knows of each computer. A computer's time only grows, so the
    /// longer one is the newer one.
    pub fn add_played(&mut self, played: &BTreeMap<String, u64>) {
        for (computer, ms) in played {
            let known = self.played.entry(computer.clone()).or_default();
            *known = (*known).max(*ms);
        }
    }
}

impl Default for InstanceMeta {
    fn default() -> Self {
        #[cfg(not(target_family = "wasm"))]
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .to_string();
        #[cfg(target_family = "wasm")]
        let id = String::new();

        Self {
            id,
            name: String::new(),
            game_version: String::new(),
            mod_loader: ModLoader::Vanilla,
            mod_loader_version: None,
            version_id: String::new(),
            category: String::new(),
            ram_mb: 4096,
            jvm_args: String::new(),
            jre_path: String::new(),
            description: String::new(),
            window_width: 0,
            window_height: 0,
            origin: DownloadSource::Manual,
            last_played: None,
            played: BTreeMap::new(),
            sandbox: SandboxSettings::default(),
            players: Vec::new(),
            hidden_mods: Vec::new(),
        }
    }
}

/// Which computer runs an instance, kept in its folder from launch to exit so
/// that others sharing it through a synced folder can tell. `seen` is when that
/// computer last said so, in milliseconds since the Unix epoch, and `pid` and
/// `program` the game's process there and its name, once it has started.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunningMarker {
    pub computer: String,
    pub seen: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
}

/// The instances found in the install directory, and the ones that could not
/// be loaded.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InstanceList {
    pub instances: Vec<InstanceMeta>,
    pub skipped: Vec<SkippedInstance>,
}

/// A folder holding an instance's launcher data whose `instance.json` could not
/// be loaded, so it is left out of the library.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkippedInstance {
    /// The instance's folder name under the install directory.
    pub folder: String,
    /// Its full path, which tells it apart from a folder of the same name
    /// under an earlier Instance Root.
    pub path: String,
    /// Why it was skipped: missing, unreadable, or malformed.
    pub reason: String,
}

/// What Mojang's launcher starts Minecraft with: short pauses for the garbage collector.
/// Every Java from 8 on takes them.
pub const DEFAULT_JVM_ARGS: &str = "-XX:+UnlockExperimentalVMOptions -XX:+UseG1GC -XX:G1NewSizePercent=20 \
    -XX:G1ReservePercent=20 -XX:MaxGCPauseMillis=50 -XX:G1HeapRegionSize=32M";

fn jvm_args_or_default<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let args = String::deserialize(deserializer)?;
    Ok(if args.trim().is_empty() { DEFAULT_JVM_ARGS.to_string() } else { args })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    pub curseforge_api_key: String,
    /// Empty ones, as up to 2.2.4, are replaced by the default.
    #[serde(deserialize_with = "jvm_args_or_default")]
    pub jvm_args: String,
    pub memory_mb: u32,
    #[serde(default)]
    pub instance_install_dir: String,
    #[serde(default)]
    pub window_width: u32,
    #[serde(default)]
    pub window_height: u32,
    #[serde(default)]
    pub last_played_instance_id: String,
    /// The storage that instances sync with, if it is set up.
    #[serde(default)]
    pub sync_provider: SyncProvider,
    /// Whether the user signed in to Google Drive, for when the sign-in cannot be read.
    /// `None` if that is not known, as in settings from before it was noted.
    #[serde(default)]
    pub has_google_sign_in: Option<bool>,
    /// Empty unless a folder is set up as a storage.
    #[serde(default)]
    pub sync_folder: String,
    #[serde(default)]
    pub sync_webdav: Option<WebDavServer>,
    /// Whether an instance is synced that has no choice of its own.
    #[serde(default)]
    pub sync_all: bool,
    /// Folders that an instance leaves out of its sync until the user chooses.
    #[serde(default)]
    pub sync_excluded: Vec<String>,
    /// Whether an instance's game is sandboxed that has no choice of its own.
    #[serde(default)]
    pub sandbox_all: bool,
    /// Whether each game is recorded for the Statistics page.
    #[serde(default)]
    pub record_statistics: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            curseforge_api_key: String::new(),
            jvm_args: DEFAULT_JVM_ARGS.to_string(),
            memory_mb: 4096,
            instance_install_dir: String::new(),
            window_width: 0,
            window_height: 0,
            last_played_instance_id: String::new(),
            sync_provider: SyncProvider::default(),
            has_google_sign_in: Some(false),
            sync_folder: String::new(),
            sync_webdav: None,
            sync_all: false,
            sync_excluded: Vec::new(),
            sandbox_all: false,
            record_statistics: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JavaInstall {
    pub path: String,
    pub version: String,
    pub vendor: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountSummary {
    pub uuid: String,
    pub username: String,
}

/// Whether a saved account can still sign in to Minecraft without the user.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AccountSession {
    /// Accepted as saved, or renewed on the way.
    Valid,
    /// Accepted, under a player name that changed on minecraft.net and has been
    /// saved, so the account list needs refetching.
    Renamed,
    /// The saved sign-in can no longer be renewed, for the reason given, so the
    /// user has to sign in again.
    NeedsSignIn(String),
    /// The account signs in but does not own Minecraft: Java Edition, as the
    /// reason given says.
    NotOwned(String),
    /// Minecraft services or Microsoft could not be reached to tell.
    Unchecked,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LaunchMode {
    Online,
    Offline,
}

impl LaunchMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            LaunchMode::Online => "online",
            LaunchMode::Offline => "offline",
        }
    }

    pub fn from_query(value: Option<&str>) -> Self {
        match value {
            Some("offline") => LaunchMode::Offline,
            _ => LaunchMode::Online,
        }
    }
}
