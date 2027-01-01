use super::app::RunningMarker;
use super::minecraft::ModLoader;
use serde::{Deserialize, Serialize};

/// A kind of storage where Cloud Sync can keep the instances of all computers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncProvider {
    #[default]
    GoogleDrive,
    /// A folder on a drive or a network share.
    Folder,
    WebDav,
}

/// A folder on a WebDAV server. Its password is only in the system's credential store.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WebDavServer {
    pub url: String,
    pub user: String,
}

/// The storages that are set up on this computer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncStorages {
    pub set_up: Vec<SyncProvider>,
    /// The one that the instances sync with.
    pub in_use: Option<SyncProvider>,
    pub folder: String,
    pub webdav: WebDavServer,
    /// Whether this build has the OAuth client that a Google sign-in needs.
    pub has_google: bool,
}

/// The Google account behind a working sign-in, with its Drive's size in bytes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DriveAccount {
    pub email: String,
    pub used: u64,
    /// Absent for an account without a limit.
    pub limit: Option<u64>,
}

/// Stands in a list of synced folders for all files directly in the instance's
/// folder that have no entry of their own to choose. No file can have this name.
pub const OTHER_FILES: &str = "*";

/// What an instance syncs until the user chooses otherwise: the folders that
/// Minecraft and its mod loaders know by name, and the files beside them.
pub const DEFAULT_FOLDERS: [&str; 8] =
    ["saves", "mods", "config", "resourcepacks", "shaderpacks", "screenshots", "options.txt", OTHER_FILES];

/// An instance in the launcher's cloud folder, as the registry lists it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudInstance {
    pub id: String,
    pub name: String,
    pub game_version: String,
    pub mod_loader: ModLoader,
    /// The files and folders of the instance that are synced. With
    /// [`OTHER_FILES`] those files are also named one by one.
    pub folders: Vec<String>,
    /// Raised by one with each upload.
    pub revision: u64,
    /// Epoch milliseconds.
    pub synced_at: i64,
    /// The computer that made this revision.
    pub synced_by: String,
}

/// What an instance syncs, for its settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncSettings {
    pub enabled: bool,
    pub folders: Vec<SyncFolder>,
    /// The revision this computer last had in common with the cloud.
    pub last: Option<CloudInstance>,
}

/// A file or folder of an instance that can be synced, or [`OTHER_FILES`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncFolder {
    pub name: String,
    pub chosen: bool,
    /// Whether it leads to files outside the instance, so it is never synced.
    pub link: bool,
    /// In bytes, or `None` while the instance has none.
    pub size: Option<u64>,
}

/// What the Library shows of the cloud.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CloudLibrary {
    /// Instances this computer does not have.
    pub available: Vec<CloudInstance>,
    /// This computer's instances that are synced and in the cloud.
    pub synced: Vec<SyncedInstance>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncedInstance {
    pub id: String,
    /// Whether another computer has uploaded since the last sync here.
    pub newer: bool,
}

/// Which side to keep after both have changed.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SyncChoice {
    /// What this computer has, over these cloud revisions that the user was shown.
    Here(Vec<CloudInstance>),
    /// This one of the cloud's revisions.
    Cloud(CloudInstance),
}

/// How a sync ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SyncOutcome {
    UpToDate,
    Uploaded,
    Downloaded,
    /// The cloud's copy was deleted from another computer, so it is no longer synced here.
    Removed,
    /// Both sides have changed, so the user has to choose. Holds the cloud's
    /// revisions: more than one after other computers uploaded at once.
    Conflict(Vec<CloudInstance>),
}

/// What the user has decided about a launch so far.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LaunchAnswers {
    pub keep: Option<SyncChoice>,
    /// To play although another computer seems to run or upload the instance.
    pub despite_others: bool,
    /// That the game of [`LaunchQuestion::MaybeRunning`] is closed.
    pub game_ended: bool,
    /// To play without the mods of [`LaunchQuestion::ModsMissing`].
    pub without_mods: bool,
    /// To play without what [`LaunchQuestion::PackMissing`] is about.
    pub without_pack: bool,
}

/// What the user has to decide before a launch goes on.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LaunchQuestion {
    /// It cannot be told whether the instance's last game on this computer is over,
    /// and a sync would read or replace its world.
    MaybeRunning,
    /// Another computer seems to be running the instance.
    RunningElsewhere(RunningMarker),
    /// Another computer has begun to upload what it changed, and is not done.
    UploadingElsewhere(RunningMarker),
    /// These mods of the synced instance's modpack could not be downloaded.
    ModsMissing(Vec<String>),
    /// The mods are synced and here, but the rest of the modpack's version, such as
    /// its scripts, could not be downloaded.
    PackMissing,
    /// As [`SyncOutcome::Conflict`].
    Conflict(Vec<CloudInstance>),
}
