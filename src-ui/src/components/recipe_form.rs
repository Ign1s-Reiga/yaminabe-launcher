use crate::components::ui::*;
use crate::curseforge::{call_get_minecraft_versions, call_get_modloader_versions};
use bamboo_css_macro::css;
use leptos::prelude::*;
use leptos::{IntoView, component, view};
use std::str::FromStr;
use yaminabe_launcher_shared::datamodels::{LoaderVersion, MAX_MODS_EACH, ModCategory, ModLoader, Recipe, ReleaseType};

const MIN_DOWNLOADS: [(u64, &str); 6] = [
    (0, "Any"),
    (1_000, "1,000"),
    (10_000, "10,000"),
    (100_000, "100,000"),
    (1_000_000, "1,000,000"),
    (10_000_000, "10,000,000"),
];

pub fn new_recipe() -> Recipe {
    Recipe {
        name: "Yaminabe".to_string(),
        game_version: String::new(),
        mod_loader: ModLoader::Fabric,
        mod_loader_version: String::new(),
        min_downloads: 10_000,
        // They do nothing by themselves, and come along with the mods that need them.
        left_out: vec![ModCategory::Library],
        banned: Vec::new(),
        max_each: 10,
    }
}

/// Forge before Minecraft 1.6 cannot be installed.
fn is_supported(game_version: &str) -> bool {
    let parts: Vec<u32> = game_version.split('.').filter_map(|part| part.parse().ok()).collect();
    !matches!(parts.as_slice(), [1, minor, ..] if *minor <= 5)
}

/// What the host sets for all players. Each change goes to `recipe` at once.
#[component]
pub fn RecipeForm(recipe: RwSignal<Recipe>) -> impl IntoView {
    let start = recipe.get_untracked();
    let game_version = Memo::new(move |_| recipe.with(|r| r.game_version.clone()));
    let loader = Memo::new(move |_| recipe.with(|r| r.mod_loader.to_string().to_lowercase()));
    // `None` while they load.
    let loader_versions: RwSignal<Option<Vec<LoaderVersion>>> = RwSignal::new(None);

    let game_versions = LocalResource::new(|| async move {
        let mut versions = call_get_minecraft_versions().await?;
        versions.retain(|v| v.release_type == ReleaseType::Release && is_supported(&v.version_string));
        Ok::<_, String>(versions)
    });
    Effect::new(move |_| {
        if let Some(Ok(versions)) = game_versions.get()
            && let Some(newest) = versions.first()
            && game_version.get_untracked().is_empty()
        {
            recipe.update(|r| r.game_version = newest.version_string.clone());
        }
    });
    Effect::new(move |_| {
        let (kind, version) = (loader.get(), game_version.get());
        loader_versions.set(None);
        if version.is_empty() {
            return;
        }
        leptos::task::spawn_local(async move {
            let found = call_get_modloader_versions(&kind, &version).await.unwrap_or_default();
            // A late answer for a choice since changed, or for a form that is gone.
            let is_current = |now: Option<String>, asked: &str| now.as_deref() == Some(asked);
            if !is_current(loader.try_get_untracked(), &kind) || !is_current(game_version.try_get_untracked(), &version) {
                return;
            }
            let chosen = recipe.with_untracked(|r| r.mod_loader_version.clone());
            if !found.iter().any(|v| v.version == chosen) {
                let first = found.first().map(|v| v.version.clone()).unwrap_or_default();
                recipe.update(|r| r.mod_loader_version = first);
            }
            loader_versions.set(Some(found));
        });
    });

    let kinds = css! {
        display: flex;
        flex-wrap: wrap;
        gap: 8px 16px;
        font-size: 0.85rem;
    };
    let kind_label = css! {
        display: inline-flex;
        align-items: center;
        gap: 6px;
        cursor: pointer;
        user-select: none;
    };
    let problem = css! {
        margin: 0;
        font-size: 0.82rem;
        color: #c0392b;
    };

    view! {
        <FormFields>
            <FormField label="Instance Name">
                <TextInput
                    default_value=start.name.clone()
                    on_change=Callback::new(move |name| recipe.update(|r| r.name = name))
                />
            </FormField>
            <FormField label="Minecraft Version">
                {move || match game_versions.get() {
                    None => view! { <SelectInput disabled=true><option>"Loading…"</option></SelectInput> }.into_any(),
                    Some(Err(e)) => view! { <p class=problem>{e}</p> }.into_any(),
                    Some(Ok(versions)) => view! {
                        <SelectInput on_change=Callback::new(move |version| recipe.update(|r| {
                            r.game_version = version;
                            r.mod_loader_version.clear();
                        }))>
                            {versions.into_iter().map(|v| {
                                let version = v.version_string;
                                let of_option = version.clone();
                                view! {
                                    <option value=version.clone() selected=move || game_version.get() == of_option>
                                        {version.clone()}
                                    </option>
                                }
                            }).collect_view()}
                        </SelectInput>
                    }.into_any(),
                }}
            </FormField>
            <FormField label="Mod Loader">
                <SegmentedControl
                    items=vec![("forge", "Forge"), ("fabric", "Fabric"), ("neoforge", "NeoForge"), ("quilt", "Quilt")]
                    selected=loader
                    on_change=Callback::new(move |kind: String| recipe.update(|r| {
                        r.mod_loader = ModLoader::from_str(&kind).unwrap_or(ModLoader::Fabric);
                        r.mod_loader_version.clear();
                    }))
                />
            </FormField>
            <FormField label="Mod Loader Version">
                {move || match loader_versions.get() {
                    None => view! { <SelectInput disabled=true><option>"Loading…"</option></SelectInput> }.into_any(),
                    Some(found) if found.is_empty() => view! {
                        <p class=problem>"This mod loader has no version for this Minecraft version."</p>
                    }.into_any(),
                    Some(found) => {
                        let chosen = recipe.with_untracked(|r| r.mod_loader_version.clone());
                        view! {
                            <SelectInput on_change=Callback::new(move |version| recipe.update(|r| r.mod_loader_version = version))>
                                {found.into_iter().map(|v| {
                                    let selected = v.version == chosen;
                                    view! { <option value=v.version.clone() selected=selected>{v.version.clone()}</option> }
                                }).collect_view()}
                            </SelectInput>
                        }.into_any()
                    }
                }}
            </FormField>
            <FormField label="Minimum Downloads">
                <SelectInput on_change=Callback::new(move |min: String| {
                    recipe.update(|r| r.min_downloads = min.parse().unwrap_or_default());
                })>
                    {MIN_DOWNLOADS.map(|(min, label)| view! {
                        <option value=min.to_string() selected=min == start.min_downloads>{label}</option>
                    }).collect_view()}
                </SelectInput>
            </FormField>
            <FormField label="Kinds of Mods to Leave Out">
                <div class=kinds>
                    {ModCategory::ALL.map(|kind| view! {
                        <label class=kind_label>
                            <input
                                type="checkbox"
                                prop:checked=move || recipe.with(|r| r.left_out.contains(&kind))
                                on:change=move |ev| {
                                    let left_out = event_target_checked(&ev);
                                    recipe.update(|r| {
                                        r.left_out.retain(|k| *k != kind);
                                        if left_out {
                                            r.left_out.push(kind);
                                        }
                                    });
                                }
                            />
                            {kind.label()}
                        </label>
                    }).collect_view()}
                </div>
            </FormField>
            <FormField label="Mods to Leave Out by Name">
                <TextInput
                    placeholder="Words in their names, with commas between them"
                    default_value=start.banned.join(", ")
                    on_change=Callback::new(move |words: String| recipe.update(|r| {
                        r.banned = words.split(',').map(|w| w.trim().to_string()).filter(|w| !w.is_empty()).collect();
                    }))
                />
            </FormField>
            <FormField label="Most Mods per Player">
                <input
                    class=input_class()
                    type="number"
                    min="1"
                    max=MAX_MODS_EACH.to_string()
                    value=start.max_each.to_string()
                    on:change=move |ev| {
                        let most = event_target_value(&ev).parse().unwrap_or(1).clamp(1, MAX_MODS_EACH);
                        recipe.update(|r| r.max_each = most);
                    }
                />
            </FormField>
        </FormFields>
    }
}

/// The recipe in words, for the players who cannot change it.
#[component]
pub fn RecipeSummary(recipe: Recipe) -> impl IntoView {
    let list = css! {
        display: grid;
        grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
        gap: 18px 24px;
        margin: 0;
        & dt { margin-bottom: 2px; font-size: 0.8rem; opacity: 0.7; }
        & dd { margin: 0; font-weight: 600; overflow-wrap: anywhere; }
    };
    let min = MIN_DOWNLOADS.iter().find(|(min, _)| *min == recipe.min_downloads).map(|(_, label)| label.to_string());
    let kinds: Vec<&str> = recipe.left_out.iter().map(|kind| kind.label()).collect();
    let or_nothing = |list: String| if list.is_empty() { "Nothing".to_string() } else { list };
    let facts = [
        ("Instance name", recipe.name),
        ("Minecraft", recipe.game_version),
        ("Mod loader", format!("{} {}", recipe.mod_loader, recipe.mod_loader_version)),
        ("Minimum downloads", min.unwrap_or_else(|| recipe.min_downloads.to_string())),
        ("Most mods per player", recipe.max_each.to_string()),
        ("Kinds left out", or_nothing(kinds.join(", "))),
        ("Left out by name", or_nothing(recipe.banned.join(", "))),
    ];
    view! {
        <dl class=list>
            {facts.map(|(name, value)| view! { <div><dt>{name}</dt><dd>{value}</dd></div> }).collect_view()}
        </dl>
    }
}
