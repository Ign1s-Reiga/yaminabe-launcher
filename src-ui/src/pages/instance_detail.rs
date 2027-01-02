use crate::components::instance_icon::InstanceIconPicker;
use crate::components::instance_sync::{InstanceSync, InstanceSyncSection, SyncNowButton};
use crate::components::jvm_args_input::JvmArgsInput;
use crate::components::mod_manager::ModManager;
use crate::components::open_in_file_manager::OpenInFileManager;
use crate::components::pack_backup::PackBackupSection;
use crate::components::pot::PotShares;
use crate::components::sandbox::SandboxSection;
use crate::components::pack_description::PackDescription;
use crate::components::activity_dock::{RunStatus, RunningRegistry};
use crate::components::card::managed_notice_card::ManagedNoticeCard;
use crate::components::modal::upgrade_modal::UpgradeModpackModal;
use crate::signal_ext::VecSignalExt;
use crate::components::settings::{SaveState, SettingsProp, SettingsSection};
use crate::components::ui::{Button, ButtonSize, ButtonVariant, SelectInput, SliderInput, TabBar, Textarea, Toasts, input_class};
use crate::ipc;
use crate::play_time::play_time_text;
use bamboo_css_macro::css;
use leptos::control_flow::Show;
use leptos::ev::SubmitEvent;
use leptos::prelude::*;
use leptos::{component, view, IntoView};
use leptos_router::hooks::{use_navigate, use_params, use_query_map};
use leptos_router::params::Params;
use phosphor_leptos::WARNING;
use serde::Serialize;
use yaminabe_launcher_shared::datamodels::{DownloadSource, InstanceMeta, JavaInstall, LaunchMode, ModLoader};

/// Detail-page tabs, in order; the first is the default. Single source for both
/// the TabBar and the `?tab=` deep-link validation.
const TABS: [&str; 3] = ["Description", "Mods", "Settings"];

#[derive(Params, PartialEq, Clone)]
struct InstanceParams {
    id: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RevealArgs {
    id: String,
    file_name: Option<String>,
}

#[derive(Serialize)]
struct SourceArgs {
    source: DownloadSource,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveInstanceSettingsArgs {
    id: String,
    ram_mb: u32,
    jvm_args: String,
    jre_path: String,
    description: String,
    window_width: u32,
    window_height: u32,
}

impl SaveInstanceSettingsArgs {
    pub fn of(meta: &InstanceMeta) -> Self {
        Self {
            id: meta.id.clone(),
            ram_mb: meta.ram_mb,
            jvm_args: meta.jvm_args.clone(),
            jre_path: meta.jre_path.clone(),
            description: meta.description.clone(),
            window_width: meta.window_width,
            window_height: meta.window_height,
        }
    }

    /// Copy the saved fields onto the instance they were saved for.
    fn apply(&self, meta: &mut InstanceMeta) {
        meta.ram_mb = self.ram_mb;
        meta.jvm_args = self.jvm_args.clone();
        meta.jre_path = self.jre_path.clone();
        meta.description = self.description.clone();
        meta.window_width = self.window_width;
        meta.window_height = self.window_height;
    }
}

#[component]
pub fn InstanceDetailPage() -> impl IntoView {
    let params = use_params::<InstanceParams>();

    let id = Memo::new(move |_| {
        params.with(|p| p.as_ref().ok().and_then(|p| p.id.clone()).unwrap_or_default())
    });

    let instances_ctx = use_context::<RwSignal<Vec<InstanceMeta>>>().expect("instances context");
    let instance = Memo::new(move |_| instances_ctx.map_by_id(&id.get(), |i| i.clone()));

    view! {
        <Show when=move || instance.get().is_some()>
            {move || instance.get().map(|inst| view! { <InstanceDetailView instance=inst /> })}
        </Show>
    }
}

#[component]
fn InstanceDetailView(instance: InstanceMeta) -> impl IntoView {
    let navigate = StoredValue::new(use_navigate());
    // Allow deep-linking to a tab via `?tab=` (used by the library card's
    // context-menu "Settings" entry); fall back to Description otherwise.
    let active_tab = RwSignal::new(use_query_map()
        .with_untracked(|q| q.get("tab"))
        .filter(|t| TABS.contains(&t.as_str()))
        .unwrap_or_else(|| TABS[0].to_string()));
    let save_state: RwSignal<SaveState> = RwSignal::new(SaveState::Idle);

    // The project and installed version when this instance came from a modpack,
    // enabling the Upgrade action in the read-only Mods tab. Held as StoredValue
    // because two separate view closures read it.
    let pack_origin =
        StoredValue::new(instance.origin.project_id().zip(instance.origin.version_key()));
    let show_upgrade: RwSignal<bool> = RwSignal::new(false);
    // Mod-loader pieces the Mods-tab `<Show>` children closure needs across
    // re-renders, held as StoredValue so the closure can copy them.
    let mods_game_version = StoredValue::new(instance.game_version.clone());
    let mods_loader = StoredValue::new(instance.mod_loader.clone());
    let header_bg = format!("background-color: {}", &instance.mod_loader.mod_loader_color());
    let instance_name = instance.name.clone();
    let category_label = if instance.category.is_empty() { "Default" } else { instance.category.as_str() };
    let mut meta_text = format!("MC {}  ·  {}  ·  {}", instance.game_version, instance.mod_loader, category_label);
    if instance.play_ms() > 0 {
        meta_text.push_str(&format!("  ·  Played {}", play_time_text(instance.play_ms())));
    }

    let instance_id = StoredValue::new(instance.id.clone());
    let instances_ctx = use_context::<RwSignal<Vec<InstanceMeta>>>().expect("instances context");
    let dropdown_open: RwSignal<bool> = RwSignal::new(false);
    let launch_mode: RwSignal<LaunchMode> = RwSignal::new(LaunchMode::Online);

    // Whether this instance is currently running, so the Play button can show
    // "Running" and refuse to launch a second copy.
    let registry = use_context::<RunningRegistry>().expect("running registry");
    let toasts = use_context::<Toasts>().expect("toasts context");
    let is_running = Signal::derive(move || {
        instance_id.with_value(|id| registry.map_by_id(id, |r| r.status.is_active())).unwrap_or(false)
    });

    // A yaminabe's secret mods. After a failed launch all show, to see what failed.
    let secret = RwSignal::new(instance.hidden_mods.clone());
    let hidden_mods = Memo::new(move |_| {
        let failed = instance_id.with_value(|id| {
            registry.map_by_id(id, |r| r.crashed || matches!(r.status, RunStatus::Errored(_)))
        });
        if failed == Some(true) { Vec::new() } else { secret.get() }
    });
    let on_reveal = Callback::new(move |file_name: Option<String>| {
        leptos::task::spawn_local(async move {
            let args = RevealArgs { id: instance_id.get_value(), file_name: file_name.clone() };
            if let Err(e) = ipc::call::<_, ()>("reveal_mods", args).await {
                toasts.push(WARNING, "The mod stays hidden".to_string(), vec![e]);
                return;
            }
            let is_hidden = |hidden: &String| file_name.as_ref().is_some_and(|shown| shown != hidden);
            secret.try_update(|list| list.retain(is_hidden));
            // Untracked for the same reason as after a save of the settings.
            instances_ctx.update_untracked(|list| {
                let ours = list.iter_mut().find(|meta| instance_id.try_with_value(|id| *id == meta.id) == Some(true));
                if let Some(meta) = ours { meta.hidden_mods.retain(is_hidden); }
            });
        });
    });

    let sync = InstanceSync::new(instance.id.clone());
    let sandbox = RwSignal::new(instance.sandbox.clone());

    let java_installs = LocalResource::new(|| async move {
        ipc::call_noargs::<Vec<JavaInstall>>("get_java_installs").await.unwrap_or_default()
    });

    // Here and not in its tab, so that switching tabs does not load it again.
    let pack_page = instance.origin.is_managed().then(|| {
        let source = instance.origin.clone();
        LocalResource::new(move || {
            ipc::call::<_, String>("get_modpack_description", SourceArgs { source: source.clone() })
        })
    });

    let players = StoredValue::new(instance.players.clone());
    let description_sig = RwSignal::new(instance.description.clone());
    // What the Settings form starts from. Switching tabs rebuilds the form, so a
    // save updates it, or the next save would write the old values back.
    let saved = StoredValue::new(instance.clone());

    let on_settings_submit = move |ev: SubmitEvent| {
        let Some(data) = ipc::form_data_from_submit(&ev) else { return };
        let get = |k: &str| data.get(k).as_string().unwrap_or_default();
        let get_u32 = |k: &str| data.get(k).as_string().unwrap_or_default().parse::<u32>().unwrap_or(0);
        let args = SaveInstanceSettingsArgs {
            id: instance_id.get_value(),
            ram_mb: get("ram_mb").parse().unwrap_or(4096),
            jvm_args: get("jvm_args"),
            jre_path: get("jre_path"),
            description: get("description"),
            window_width: get_u32("window_width"),
            window_height: get_u32("window_height"),
        };
        save_state.set(SaveState::Saving);
        leptos::task::spawn_local(async move {
            match ipc::call::<_, ()>("save_instance_settings", &args).await {
                Ok(()) => {
                    save_state.set(SaveState::Ok);
                    description_sig.set(args.description.clone());
                    saved.update_value(|meta| args.apply(meta));
                    // Untracked: notifying would rebuild this page and close the
                    // open tab. The next visit to the page reads the new values.
                    instances_ctx.update_untracked(|list| {
                        if let Some(meta) = list.iter_mut().find(|meta| meta.id == args.id) {
                            args.apply(meta);
                        }
                    });
                }
                Err(e) => save_state.set(SaveState::Err(e)),
            }
        });
    };

    let header_strip = css! {
        width: 100%;
        height: 6px;
        border-radius: 3px;
        margin-bottom: 16px;
    };
    let desc_text = css! {
        line-height: 1.75;
        white-space: pre-wrap;
        max-width: 640px;
    };
    let desc_empty = css! {
        opacity: 0.45;
        font-size: 0.9rem;
    };

    view! {
        <Button
            variant=ButtonVariant::Text
            style="margin-bottom: 24px;"
            on_click=Callback::new(move |_| navigate.with_value(|nav| nav("/library", Default::default())))
        >
            "← Back to Library"
        </Button>

        <div class=header_strip style=header_bg></div>
        <InstanceDetailHeader instance_name=instance_name meta_text=meta_text>
            <OpenInFileManager instance_id=instance_id.get_value() />
            <SyncNowButton sync=sync running=is_running />
            <SplitPlayButton
                dropdown_open=dropdown_open
                launch_mode=launch_mode
                running=is_running
                on_play=Callback::new(move |_| {
                    dropdown_open.set(false);
                    let mode = launch_mode.get_untracked();
                    navigate.with_value(|nav| nav(
                        &format!("/library/{}/play?mode={}", instance_id.get_value(), mode.as_str()),
                        Default::default(),
                    ));
                })
            />
        </InstanceDetailHeader>

        <TabBar
            tabs=Signal::derive(|| TABS.iter().map(|s| s.to_string()).collect::<Vec<_>>())
            active=active_tab
            attr:class=css! { margin-bottom: 28px; }
        />

        // ── Description tab ───────────────────────────────────────────────────
        <Show when=move || active_tab.get() == "Description">
            {(!players.with_value(Vec::is_empty)).then(|| view! { <PotShares players=players.get_value() /> })}
            {move || {
                let desc = description_sig.get();
                if !desc.is_empty() {
                    view! { <p class=desc_text>{desc}</p> }.into_any()
                } else if pack_page.is_none() {
                    view! { <p class=desc_empty>"No description provided."</p> }.into_any()
                } else {
                    ().into_any()
                }
            }}
            {pack_page.map(|page| view! { <div style="margin-top: 20px;"><PackDescription page=page /></div> })}
        </Show>

        // ── Mods tab ──────────────────────────────────────────────────────────
        <Show when=move || active_tab.get() == "Mods">
            {if instance.origin.is_managed() {
                view! {
                    <ManagedNoticeCard
                        can_upgrade=pack_origin.get_value().is_some()
                        on_upgrade=Callback::new(move |_| show_upgrade.set(true))
                    />
                    {(instance.mod_loader != ModLoader::Vanilla).then(move || view! {
                        <div style="margin-top: 20px;">
                            <ModManager
                                instance_id=instance_id.get_value()
                                game_version=mods_game_version.get_value()
                                mod_loader=mods_loader.get_value()
                                read_only=true
                            />
                        </div>
                    })}
                }.into_any()
            } else if instance.mod_loader == ModLoader::Vanilla {
                view! { <p style="opacity: 0.45; font-size: 0.9rem;">"No mods installed."</p> }.into_any()
            } else {
                view! {
                    <ModManager
                        instance_id=instance_id.get_value()
                        game_version=mods_game_version.get_value()
                        mod_loader=mods_loader.get_value()
                        hidden=hidden_mods
                        on_reveal=on_reveal
                    />
                }.into_any()
            }}
        </Show>

        // ── Settings tab ──────────────────────────────────────────────────────
        <Show when=move || active_tab.get() == "Settings">
            <form on:submit=on_settings_submit>
                <SettingsSection id="instance-defaults" heading="Instance Defaults" save_state=save_state>
                    <SettingsProp
                        label="Java"
                        hint="Overrides the global Java setting for this instance."
                    >
                        {move || {
                            let installs = java_installs.get().unwrap_or_default();
                            let current = saved.with_value(|meta| meta.jre_path.clone());
                            view! {
                                <SelectInput name="jre_path">
                                    <option value="" selected={current.is_empty()}>"Recommended"</option>
                                    {installs.iter().map(|j| {
                                        let label = format!("{}-{}-{}", j.vendor, j.version, j.path);
                                        let val = j.path.clone();
                                        let sel = val == current;
                                        view! { <option value=val selected=sel>{label}</option> }
                                    }).collect_view()}
                                </SelectInput>
                            }
                        }}
                    </SettingsProp>
                    <SettingsProp
                        label="Memory"
                        hint="Overrides the global memory allocation for this instance."
                    >
                        <SliderInput
                            name="ram_mb"
                            default_value=saved.with_value(|meta| meta.ram_mb)
                            min="1024"
                            max="16384"
                            step="1024"
                        />
                    </SettingsProp>
                    <SettingsProp
                        label="JVM Arguments"
                        hint="Overrides global JVM flags for this instance."
                    >
                        <JvmArgsInput
                            default_value=saved.with_value(|meta| meta.jvm_args.clone())
                            placeholder="Empty: as in the launcher's settings"
                        />
                    </SettingsProp>
                    <SettingsProp
                        label="Window Size"
                        hint="Game window dimensions (0 = use global/Minecraft default)."
                    >
                        <div class=css! { display: flex; gap: 8px; align-items: center; }>
                            <input
                                type="number"
                                name="window_width"
                                class=input_class()
                                style="width: 90px;"
                                min="0"
                                placeholder="Width"
                                value=saved.with_value(|meta| meta.window_width.to_string())
                            />
                            <span style="opacity: 0.5; flex-shrink: 0;">"×"</span>
                            <input
                                type="number"
                                name="window_height"
                                class=input_class()
                                style="width: 90px;"
                                min="0"
                                placeholder="Height"
                                value=saved.with_value(|meta| meta.window_height.to_string())
                            />
                        </div>
                    </SettingsProp>
                </SettingsSection>

                <SettingsSection id="about" heading="About" save_state=save_state>
                    // A modpack brings its own.
                    {(!saved.with_value(|meta| meta.origin.is_managed())).then(|| view! {
                        <SettingsProp label="Icon" hint="The picture on this instance's card. It is saved at once.">
                            <InstanceIconPicker instance=saved.get_value() />
                        </SettingsProp>
                    })}
                    <SettingsProp
                        label="Description"
                        hint="Optional notes or description for this instance."
                    >
                        <Textarea
                            name="description"
                            default_value=description_sig.get_untracked()
                            placeholder="Describe this instance…"
                        />
                    </SettingsProp>
                </SettingsSection>
            </form>
            // Outside the form, as each change is saved at once.
            <PackBackupSection instance_id=instance_id.get_value() />
            <SettingsSection id="sandbox" heading="Sandbox">
                <SandboxSection instance_id=instance_id.get_value() settings=sandbox />
            </SettingsSection>
            <SettingsSection id="cloud-sync" heading="Cloud Sync">
                <InstanceSyncSection sync=sync />
            </SettingsSection>
        </Show>

        // ── Modpack upgrade modal (instances installed from a pack) ───────────
        <Show when=move || show_upgrade.get() fallback=|| ()>
            {pack_origin.get_value().map(|(project_id, current_version)| view! {
                <UpgradeModpackModal
                    instance_id=instance_id.get_value()
                    project_id=project_id
                    current_version=current_version
                    on_close=Callback::new(move |_: ()| show_upgrade.set(false))
                />
            })}
        </Show>
    }
}

/// Split Play button: the main half launches with the currently-selected mode
/// (default Online); the caret half opens a dropdown that lets the user pick
/// Online or Offline. A full-viewport transparent backdrop captures clicks
/// outside the dropdown to close it.
#[component]
fn SplitPlayButton(
    dropdown_open: RwSignal<bool>,
    launch_mode: RwSignal<LaunchMode>,
    running: Signal<bool>,
    on_play: Callback<leptos::web_sys::MouseEvent>,
) -> impl IntoView {
    let wrapper = css! {
        position: relative;
        display: inline-flex;
        z-index: 50;
    };
    // Backdrop sits below the dropdown but above everything else inside the
    // button's stacking context; any mousedown anywhere closes the menu.
    let backdrop = css! {
        position: fixed;
        inset: 0;
        background-color: transparent;
        z-index: 1;
    };
    let dropdown = css! {
        position: absolute;
        top: 100%;
        margin-top: 6px;
        right: 0;
        min-width: 220px;
        background-color: var(--background-color);
        border: 1px solid var(--secondary-color);
        border-radius: 8px;
        padding: 4px;
        z-index: 2;
        box-shadow: 0 8px 24px rgb(0 0 0 / 0.25);
    };
    let dropdown_item = css! {
        display: flex;
        align-items: flex-start;
        gap: 10px;
        width: 100%;
        text-align: left;
        padding: 8px 10px;
        background: transparent;
        border: none;
        color: var(--text-color);
        font-size: 0.88rem;
        font-family: inherit;
        cursor: pointer;
        border-radius: 6px;
        box-sizing: border-box;
        &:hover { background-color: var(--secondary-color); }
    };
    let item_check = css! {
        width: 14px;
        flex-shrink: 0;
        color: #3a9e5f;
        font-weight: 700;
        text-align: center;
        padding-top: 1px;
    };
    let item_body = css! {
        display: flex;
        flex-direction: column;
        gap: 2px;
    };
    let item_label = css! {
        font-weight: 600;
    };
    let item_hint = css! {
        font-size: 0.72rem;
        opacity: 0.55;
    };

    let on_pick_online = Callback::new(move |_| {
        launch_mode.set(LaunchMode::Online);
        dropdown_open.set(false);
    });
    let on_pick_offline = Callback::new(move |_| {
        launch_mode.set(LaunchMode::Offline);
        dropdown_open.set(false);
    });

    view! {
        <div class=wrapper>
            <Button
                variant=ButtonVariant::Primary
                size=ButtonSize::Big
                disabled=running
                style="border-top-right-radius: 0; border-bottom-right-radius: 0;"
                on_click=on_play
            >
                {move || if running.get() {
                    "●  Running".to_string()
                } else {
                    match launch_mode.get() {
                        LaunchMode::Online => "▶  Play Online".to_string(),
                        LaunchMode::Offline => "▶  Play Offline".to_string(),
                    }
                }}
            </Button>
            <Button
                variant=ButtonVariant::Primary
                size=ButtonSize::Big
                disabled=running
                style="border-top-left-radius: 0; border-bottom-left-radius: 0; \
                       padding-left: 10px; padding-right: 10px; \
                       border-left: 1px solid rgb(255 255 255 / 0.22);"
                on_click=Callback::new(move |_| dropdown_open.update(|o| *o = !*o))
            >
                "▾"
            </Button>
            <Show when=move || dropdown_open.get() fallback=|| ()>
                <div
                    class=backdrop
                    on:mousedown=move |_| dropdown_open.set(false)
                />
                <div class=dropdown>
                    <button
                        type="button"
                        class=dropdown_item
                        on:click=move |ev| on_pick_online.run(ev)
                    >
                        <span class=item_check>
                            {move || if launch_mode.get() == LaunchMode::Online { "✓" } else { "" }}
                        </span>
                        <span class=item_body>
                            <span class=item_label>"Online"</span>
                            <span class=item_hint>"Use the selected Microsoft account."</span>
                        </span>
                    </button>
                    <button
                        type="button"
                        class=dropdown_item
                        on:click=move |ev| on_pick_offline.run(ev)
                    >
                        <span class=item_check>
                            {move || if launch_mode.get() == LaunchMode::Offline { "✓" } else { "" }}
                        </span>
                        <span class=item_body>
                            <span class=item_label>"Offline"</span>
                            <span class=item_hint>"Skip Microsoft sign-in for this launch."</span>
                        </span>
                    </button>
                </div>
            </Show>
        </div>
    }
}

#[component]
fn InstanceDetailHeader(
    instance_name: String,
    meta_text: String,
    children: Children,
) -> impl IntoView {
    let header = css! {
        display: flex;
        justify-content: space-between;
        align-items: flex-start;
        margin-bottom: 28px;
    };
    let actions = css! {
        display: flex;
        align-items: center;
        gap: 8px;
    };

    view! {
        <div class=header>
            <div>
                <h2 class=css! { margin: 0 0 6px 0; }>{instance_name}</h2>
                <p class=css! { font-size: 0.875rem; opacity: 0.6; margin: 0; }>
                    {meta_text}
                </p>
            </div>
            <div class=actions>
                {children()}
            </div>
        </div>
    }
}
