use std::collections::HashSet;
use yaminabe_launcher_shared::error::Error;
use yaminabe_launcher_shared::datamodels::ClientManifest;
use crate::install_task::version_manifest_path;

pub(super) fn load_manifest(version_id: &str) -> Result<ClientManifest, Error> {
    let text = std::fs::read_to_string(version_manifest_path(version_id))?;
    Ok(serde_json::from_str(&text)?)
}

/// Load and merge a version manifest, resolving `inheritsFrom` one level deep.
///
/// For non-array (single-value) fields, the child's value takes precedence and
/// the parent's is used only when the child's is absent. Array fields are
/// concatenated: the child's entries are kept, with the parent's entries
/// appended (deduplicated by name for libraries). The `arguments` object is a
/// composite whose inner arrays (`game`, `jvm`, `default_user_jvm`) are merged
/// parent-first so child entries can still override by appearing later.
pub(super) fn merge_manifest(version_id: &str) -> Result<ClientManifest, Error> {
    let mut manifest = load_manifest(version_id)?;
    let Some(parent_id) = manifest.inherits_from.take() else {
        return Ok(manifest);
    };
    Ok(merge(manifest, load_manifest(&parent_id)?))
}

/// The child `manifest` completed from its `parent`, by the rules on
/// [`merge_manifest`].
fn merge(mut manifest: ClientManifest, parent: ClientManifest) -> ClientManifest {
    // Single-value fields: child wins; fall back to parent only when child is absent.
    manifest.asset_index = manifest.asset_index.or(parent.asset_index);
    manifest.minecraft_arguments = manifest.minecraft_arguments.or(parent.minecraft_arguments);
    manifest.java_version = manifest.java_version.or(parent.java_version);
    manifest.logging = manifest.logging.or(parent.logging);
    if manifest.main_class.is_empty() {
        manifest.main_class = parent.main_class;
    }

    // Composite arguments: concatenate each inner array parent-first.
    manifest.arguments = match (manifest.arguments.take(), parent.arguments) {
        (Some(mut child), Some(parent)) => {
            let mut game = parent.game;
            game.extend(child.game.drain(..));
            child.game = game;
            let mut jvm = parent.jvm;
            jvm.extend(child.jvm.drain(..));
            child.jvm = jvm;
            let mut default_user_jvm = parent.default_user_jvm;
            default_user_jvm.extend(child.default_user_jvm.drain(..));
            child.default_user_jvm = default_user_jvm;
            Some(child)
        }
        (child, parent) => child.or(parent),
    };

    // Array field: keep child entries, append parent entries whose names are new.
    let child_names: HashSet<String> = manifest.libraries.iter().map(|l| l.name.clone()).collect();
    for lib in parent.libraries {
        if !child_names.contains(&lib.name) {
            manifest.libraries.push(lib);
        }
    }
    manifest
}

#[cfg(test)]
mod tests {
    use yaminabe_launcher_shared::datamodels::{ArgumentItem, ClientManifest};
    use super::merge;

    fn manifest(json: &str) -> ClientManifest {
        serde_json::from_str(json).expect("manifest")
    }

    /// Forge 1.7.10 over vanilla 1.7.10, trimmed: the shape every legacy Forge
    /// launch goes through.
    #[test]
    fn a_legacy_forge_manifest_completes_from_vanilla() {
        let forge = manifest(r#"{
            "id": "1.7.10-Forge10.13.4.1614-1.7.10",
            "mainClass": "net.minecraft.launchwrapper.Launch",
            "minecraftArguments": "--username ${auth_player_name} --tweakClass cpw.mods.fml.common.launcher.FMLTweaker",
            "libraries": [
                {"name": "net.minecraftforge:forge:1.7.10-10.13.4.1614-1.7.10"},
                {"name": "net.minecraft:launchwrapper:1.12"},
                {"name": "com.google.guava:guava:17.0"}
            ]
        }"#);
        let vanilla = manifest(r#"{
            "id": "1.7.10",
            "mainClass": "net.minecraft.client.main.Main",
            "minecraftArguments": "--username ${auth_player_name}",
            "assetIndex": {"id": "1.7.10"},
            "libraries": [
                {"name": "net.minecraft:launchwrapper:1.12"},
                {"name": "com.google.guava:guava:15.0"},
                {"name": "org.lwjgl.lwjgl:lwjgl:2.9.1"}
            ]
        }"#);

        let merged = merge(forge, vanilla);

        assert_eq!(merged.main_class, "net.minecraft.launchwrapper.Launch");
        assert!(merged.minecraft_arguments.as_deref().is_some_and(|a| a.ends_with("FMLTweaker")));
        assert!(merged.asset_index.is_some(), "the asset index comes from vanilla");
        let names: Vec<&str> = merged.libraries.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, [
            "net.minecraftforge:forge:1.7.10-10.13.4.1614-1.7.10",
            "net.minecraft:launchwrapper:1.12",
            "com.google.guava:guava:17.0",
            "com.google.guava:guava:15.0",
            "org.lwjgl.lwjgl:lwjgl:2.9.1",
        ], "Forge's own come first, so its newer jars win on the classpath");
    }

    /// Modern argument lists are joined parent-first, so a loader's entries
    /// come after vanilla's and win where the game takes the last value.
    #[test]
    fn modern_arguments_are_joined_parent_first() {
        let loader = manifest(r#"{"arguments": {"game": ["--fml.forgeVersion", "47.2.0"], "jvm": ["-DforgeLoader"]}}"#);
        let vanilla = manifest(r#"{"mainClass": "net.minecraft.client.main.Main", "arguments": {
            "game": ["--username", "${auth_player_name}"], "jvm": ["-cp", "${classpath}"]
        }}"#);

        let merged = merge(loader, vanilla);

        let plain = |items: &[ArgumentItem]| -> Vec<String> {
            items.iter().filter_map(|item| match item {
                ArgumentItem::Plain(s) => Some(s.clone()),
                ArgumentItem::Conditional { .. } => None,
            }).collect()
        };
        let arguments = merged.arguments.expect("arguments");
        assert_eq!(plain(&arguments.game), ["--username", "${auth_player_name}", "--fml.forgeVersion", "47.2.0"]);
        assert_eq!(plain(&arguments.jvm), ["-cp", "${classpath}", "-DforgeLoader"]);
        assert_eq!(merged.main_class, "net.minecraft.client.main.Main");
    }
}
