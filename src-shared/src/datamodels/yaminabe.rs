use super::minecraft::ModLoader;
use serde::{Deserialize, Serialize};

/// How many players a yaminabe needs, and how many fit at the table.
pub const MIN_PLAYERS: usize = 2;
pub const MAX_PLAYERS: usize = 16;

/// The most mods one player may throw in, whatever the host allows.
pub const MAX_MODS_EACH: u32 = 50;

/// The longest name of a player, in characters.
pub const MAX_PLAYER_NAME: usize = 32;

/// What kind of mods both sites have, under the names of each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ModCategory {
    Library,
    Performance,
    Utility,
    Adventure,
    Decoration,
    Equipment,
    Food,
    Magic,
    Mobs,
    Storage,
    Technology,
    Transport,
    WorldGen,
}

impl ModCategory {
    pub const ALL: [ModCategory; 13] = [
        ModCategory::Library,
        ModCategory::Performance,
        ModCategory::Utility,
        ModCategory::Adventure,
        ModCategory::Decoration,
        ModCategory::Equipment,
        ModCategory::Food,
        ModCategory::Magic,
        ModCategory::Mobs,
        ModCategory::Storage,
        ModCategory::Technology,
        ModCategory::Transport,
        ModCategory::WorldGen,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ModCategory::Library => "Library & API",
            ModCategory::Performance => "Performance",
            ModCategory::Utility => "Utility",
            ModCategory::Adventure => "Adventure",
            ModCategory::Decoration => "Decoration",
            ModCategory::Equipment => "Equipment",
            ModCategory::Food => "Food",
            ModCategory::Magic => "Magic",
            ModCategory::Mobs => "Mobs",
            ModCategory::Storage => "Storage",
            ModCategory::Technology => "Technology",
            ModCategory::Transport => "Transport",
            ModCategory::WorldGen => "World generation",
        }
    }

    /// Whether a site's category `name` is of this kind.
    pub fn covers(self, name: &str) -> bool {
        let words: &[&str] = match self {
            ModCategory::Library => &["library"],
            ModCategory::Performance => &["performance", "optimization"],
            ModCategory::Utility => &["utility", "map and information"],
            ModCategory::Adventure => &["adventure"],
            ModCategory::Decoration => &["decoration", "cosmetic"],
            ModCategory::Equipment => &["equipment", "armor"],
            ModCategory::Food => &["food"],
            ModCategory::Magic => &["magic"],
            ModCategory::Mobs => &["mobs"],
            ModCategory::Storage => &["storage"],
            ModCategory::Technology => &["technology"],
            ModCategory::Transport => &["transport"],
            ModCategory::WorldGen => &["worldgen", "world gen", "biomes", "structures", "dimensions", "ores"],
        };
        let name = name.to_lowercase();
        words.iter().any(|word| name.contains(word))
    }
}

/// What the host sets for a yaminabe. It is the same for all players.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Recipe {
    /// What the instance is called on each computer.
    pub name: String,
    pub game_version: String,
    pub mod_loader: ModLoader,
    pub mod_loader_version: String,
    /// Mods with fewer downloads are left out.
    pub min_downloads: u64,
    /// Mods of these kinds are left out, unless another mod needs them.
    pub left_out: Vec<ModCategory>,
    /// Mods with one of these in their name are left out, and those that need them.
    pub banned: Vec<String>,
    /// The most mods that one player may throw in.
    pub max_each: u32,
}

impl Recipe {
    pub fn bans(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        self.banned.iter().any(|word| name.contains(&word.to_lowercase()))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Player {
    pub id: u32,
    pub name: String,
    /// How many random mods this player throws in.
    pub mods: u32,
    /// Whether this launcher can download from CurseForge, as it could on entering.
    pub curseforge: bool,
}

/// How far a room is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RoomStage {
    Gathering,
    /// The host's launcher has drawn `done` of `of` mods.
    Drawing { done: u32, of: u32 },
    /// The modpack is decided, and each launcher installs it.
    Served,
    /// The connection to the host is gone, and why.
    Closed(String),
}

/// A room as its players see it. The mods stay secret.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomView {
    pub recipe: Recipe,
    pub players: Vec<Player>,
    pub stage: RoomStage,
    /// Which of the players is on this computer.
    pub you: u32,
    /// The code for the others to join with, if this computer is the host.
    pub invite: Option<String>,
    /// The instance that this computer makes of it, once served.
    pub instance_id: String,
}

#[cfg(test)]
mod tests {
    use super::ModCategory;

    #[test]
    fn both_sites_categories_are_known() {
        let of = |name| ModCategory::ALL.into_iter().filter(|c| c.covers(name)).collect::<Vec<_>>();
        assert_eq!(of("API and Library"), [ModCategory::Library]);
        assert_eq!(of("library"), [ModCategory::Library]);
        assert_eq!(of("Armor, Tools, and Weapons"), [ModCategory::Equipment]);
        assert_eq!(of("optimization"), [ModCategory::Performance]);
        assert_eq!(of("Energy, Fluid, and Item Transport"), [ModCategory::Transport]);
        assert!(of("fabric").is_empty());
    }
}
