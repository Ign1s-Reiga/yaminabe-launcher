use crate::ipc;
use leptos::web_sys;
use serde::Serialize;
use yaminabe_launcher_shared::datamodels::{
    DownloadSource, GameVersion, LoaderVersion, LocalModpackInfo, ModListEntry, ModLoader,
    ModProjectSearchResults, ProjectFileInfo, ProjectFileTarget, ProjectId, SearchOptions,
};

// ── IPC ───────────────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct SearchProjectsArgs {
    option: SearchOptions,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GetFilesArgs {
    project_id: ProjectId,
    target: ProjectFileTarget,
    game_version: Option<String>,
    mod_loader: Option<ModLoader>,
    index: u32,
}

pub async fn call_search_projects(option: SearchOptions) -> Result<ModProjectSearchResults, String> {
    ipc::call("search_projects", SearchProjectsArgs { option }).await
}

pub async fn call_list_project_files(
    project_id: ProjectId,
    target: ProjectFileTarget,
    game_version: Option<String>,
    mod_loader: Option<ModLoader>,
    index: u32,
) -> Result<Vec<ProjectFileInfo>, String> {
    ipc::call(
        "list_project_files",
        GetFilesArgs {
            project_id,
            target,
            game_version,
            mod_loader,
            index,
        },
    )
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallModpackArgs {
    instance_name: String,
    category: String,
    source: DownloadSource,
    /// The pack's icon, which the instance keeps a copy of for its card.
    icon_url: Option<String>,
}

impl InstallModpackArgs {
    pub fn from_form_data(
        source: DownloadSource,
        icon_url: Option<String>,
        data: &web_sys::FormData,
    ) -> Option<Self> {
        let get = |k: &str| data.get(k).as_string().unwrap_or_default();
        let instance_name = get("instance_name");
        if instance_name.trim().is_empty() {
            return None;
        }
        Some(Self {
            instance_name,
            category: get("category"),
            source,
            icon_url,
        })
    }
}

pub async fn call_install_modpack(args: InstallModpackArgs) -> Result<(), String> {
    ipc::call("install_modpack", args).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UpgradeModpackArgs {
    instance_id: String,
    source: DownloadSource,
}

pub async fn call_upgrade_modpack(
    instance_id: String,
    source: DownloadSource,
) -> Result<(), String> {
    ipc::call(
        "upgrade_modpack",
        UpgradeModpackArgs {
            instance_id,
            source,
        },
    )
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DownloadModsArgs {
    files: Vec<ProjectFileInfo>,
    instance_id: String,
}

pub async fn call_download_mods(
    files: Vec<ProjectFileInfo>,
    instance_id: String,
) -> Result<(), String> {
    ipc::call("download_mods", DownloadModsArgs { files, instance_id }).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LinkModsArgs {
    instance_id: String,
    file_paths: Vec<String>,
    entry_name: Option<String>,
}

/// Outcome of [`call_link_mods`]: supplied paths linked, those that matched no
/// failed mod, and the error a failed copy stopped on, before the rest.
#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LinkOutcome {
    pub linked: Vec<String>,
    pub unmatched: Vec<String>,
    pub error: Option<String>,
}

/// `entry_name` is the failed entry the user picked the file for, if they did.
pub async fn call_link_mods(
    instance_id: String,
    file_paths: Vec<String>,
    entry_name: Option<String>,
) -> Result<LinkOutcome, String> {
    ipc::call(
        "link_mods",
        LinkModsArgs {
            instance_id,
            file_paths,
            entry_name,
        },
    )
    .await
}

/// The most-downloaded modpacks. Backed by a disk cache, so repeated visits to
/// the Home page cost nothing and the list survives being offline.
pub async fn call_get_popular_modpacks() -> Result<ModProjectSearchResults, String> {
    ipc::call_noargs("get_popular_modpacks").await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FilePathArgs {
    file_path: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InstallFromFileArgs {
    instance_name: String,
    category: String,
    file_path: String,
}

/// The chosen modpack zip, or `None` when the dialog was dismissed.
pub async fn call_pick_modpack_file() -> Result<Option<String>, String> {
    ipc::call_noargs("pick_modpack_file").await
}

/// Describe a modpack zip without installing it. An `Err` here is the reason
/// the file cannot be used, ready to show.
pub async fn call_read_modpack_file(file_path: String) -> Result<LocalModpackInfo, String> {
    ipc::call("read_modpack_file", &FilePathArgs { file_path }).await
}

pub async fn call_install_modpack_from_file(
    instance_name: String,
    category: String,
    file_path: String,
) -> Result<(), String> {
    ipc::call(
        "install_modpack_from_file",
        &InstallFromFileArgs { instance_name, category, file_path },
    )
    .await
}

#[derive(Serialize)]
struct PickModFilesArgs {
    multiple: bool,
}

pub async fn call_pick_mod_files(multiple: bool) -> Result<Vec<String>, String> {
    ipc::call("pick_mod_files", &PickModFilesArgs { multiple }).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OpenProjectPageArgs {
    source: DownloadSource,
}

pub async fn call_open_project_page(source: DownloadSource) -> Result<(), String> {
    ipc::call("open_project_page", &OpenProjectPageArgs { source }).await
}

// ── Manual mod management (issue #29) ───────────────────────────────────────────

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ListInstanceModsArgs {
    instance_id: String,
}

pub async fn call_list_mods(instance_id: String) -> Result<Vec<ModListEntry>, String> {
    ipc::call("list_instance_mods", ListInstanceModsArgs { instance_id }).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ToggleModStateArgs {
    instance_id: String,
    file_name: String,
}

pub async fn call_toggle_mod_state(instance_id: String, file_name: String) -> Result<(), String> {
    ipc::call(
        "toggle_state_instance_mod",
        ToggleModStateArgs {
            instance_id,
            file_name,
        },
    )
    .await
}

pub async fn call_get_minecraft_versions() -> Result<Vec<GameVersion>, String> {
    ipc::call_noargs("get_minecraft_versions").await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LoaderVersionsArgs<'a> {
    kind: &'a str,
    mc_version: &'a str,
}

pub async fn call_get_modloader_versions(
    kind: &str,
    mc_version: &str,
) -> Result<Vec<LoaderVersion>, String> {
    ipc::call(
        "get_modloader_versions",
        LoaderVersionsArgs { kind, mc_version },
    )
    .await
}

/// A pack's own name, reduced to something that can also be a directory.
///
/// The backend refuses an instance name carrying a separator, a drive prefix or
/// `..`, and a pack calling itself "RLCraft: Dregora" is entirely ordinary — so
/// every place that offers a pack's name as the instance name trims it first
/// rather than handing it over to be rejected.
pub fn usable_instance_name(name: &str) -> String {
    // Separators go first. Stripping `..` before them lets what is left close
    // back up into a fresh `..` — `./../.` becomes exactly that.
    let without_separators: String = name
        .chars()
        .filter(|c| !matches!(c, '/' | '\\' | ':' | '?' | '*' | '"' | '<' | '>' | '|'))
        .collect();
    let trimmed = without_separators
        .replace("..", "")
        .trim()
        .trim_matches('.')
        .trim()
        .to_string();
    // A name made entirely of what gets stripped leaves nothing, and an empty
    // instance name is refused just as firmly as the original was.
    //
    // Dots and spaces are the same case one trim later: ". . ." reduces to ".",
    // which the backend accepts and then resolves to the install directory
    // itself, so the user is told the folder already exists rather than being
    // offered the fallback this exists to give them.
    if trimmed.chars().all(|c| c == '.' || c == ' ') {
        return "Modpack".to_string();
    }
    trimmed
}

pub fn fmt_downloads(n: u64) -> String {
    if n >= 1_000_000_000 {
        format!("{:.1}B", n as f64 / 1_000_000_000.0)
    } else if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}
