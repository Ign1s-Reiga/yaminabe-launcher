use bamboo_css_macro::css;
use leptos::prelude::*;
use leptos::{component, view, IntoView};
use serde::Serialize;
use yaminabe_launcher_shared::datamodels::{
    AppSettings, InstanceMeta, NetworkLevel, STRICT_DOMAINS, SandboxSettings, clean_domain,
};

use crate::components::settings::SettingsProp;
use crate::components::ui::*;
use crate::ipc;

#[derive(Serialize)]
struct SaveArgs {
    id: String,
    sandbox: SandboxSettings,
}

#[derive(Serialize)]
struct SandboxAllArgs {
    on: bool,
}

const LEVELS: [(NetworkLevel, &str, &str, &str); 3] = [
    (
        NetworkLevel::Standard, "standard", "Standard",
        "The game can connect to the whole internet. On a network that Windows treats as public, it can also reach other devices in your network. No voice chat mod has been tried yet.",
    ),
    (
        NetworkLevel::Strict, "strict", "Strict",
        "The game can connect only to the sites that Minecraft and the mod loaders need. Multiplayer servers and most online features of mods do not work.",
    ),
    (
        NetworkLevel::Custom, "custom", "Custom",
        "The game can connect to the sites of Strict and to your own list, for websites and for servers of Minecraft 1.7 or later. Voice chat and other mods with their own kind of connection do not work.",
    ),
];

/// Whether all instances are sandboxed that have no choice of their own. `saved` is what
/// the settings hold. A change is saved at once, like that of an instance.
#[component]
pub fn SandboxAllSwitch(saved: bool) -> impl IntoView {
    let on = RwSignal::new(saved);
    let error: RwSignal<Option<String>> = RwSignal::new(None);
    let busy = RwSignal::new(false);
    let supported: RwSignal<Option<bool>> = RwSignal::new(None);
    leptos::task::spawn_local(async move {
        match ipc::call_noargs::<bool>("is_sandbox_supported").await {
            Ok(is_supported) => { supported.try_set(Some(is_supported)); }
            Err(e) => { error.try_set(Some(e)); }
        }
    });
    let save = Callback::new(move |chosen: bool| {
        error.set(None);
        busy.set(true);
        leptos::task::spawn_local(async move {
            match ipc::call::<_, ()>("set_sandbox_all", SandboxAllArgs { on: chosen }).await {
                Ok(()) => { on.try_set(chosen); }
                Err(e) => { error.try_set(Some(e)); }
            }
            busy.try_set(false);
        });
    });

    let control = css! {
        display: flex;
        align-items: center;
        gap: 12px;
        min-height: 40px;
        font-size: 0.88rem;
    };
    let problem = css! {
        font-size: 0.85rem;
        color: #c0392b;
        margin: 0 0 14px 0;
    };

    view! {
        <SettingsProp
            label="Sandbox all instances (beta)"
            hint="Also new ones. Keeps games and their mods away from the rest of your computer. Those you switched off in their own settings stay off. Saved at once, and applies from the next launch on."
        >
            <div class=control>
                <Switch
                    checked=on
                    disabled=Signal::derive(move || busy.get() || (supported.get() != Some(true) && !on.get()))
                    on_change=save
                    label="Sandbox all instances"
                />
                <span>{move || if on.get() { "On" } else { "Off" }}</span>
            </div>
            <Show when=move || supported.get() == Some(false)>
                <p class=problem>"This computer cannot run games in the sandbox. Instances with it switched on do not start here."</p>
            </Show>
            {move || error.get().map(|e| view! { <p class=problem role="alert">{e}</p> })}
        </SettingsProp>
    }
}

/// Whether an instance's game is sandboxed, and what it may connect to. Every
/// change is saved at once. `settings` belongs to the page, which outlives its tabs.
#[component]
pub fn SandboxSection(instance_id: String, settings: RwSignal<SandboxSettings>) -> impl IntoView {
    let id = StoredValue::new(instance_id);
    let instances = use_context::<RwSignal<Vec<InstanceMeta>>>().expect("instances context");
    let error: RwSignal<Option<String>> = RwSignal::new(None);
    let busy = RwSignal::new(false);
    let supported: RwSignal<Option<bool>> = RwSignal::new(None);
    // `None` until it is loaded.
    let sandbox_all: RwSignal<Option<bool>> = RwSignal::new(None);
    // An answer can arrive after the page was left, hence the `try_set`s.
    leptos::task::spawn_local(async move {
        match ipc::call_noargs::<AppSettings>("get_settings").await {
            Ok(settings) => { sandbox_all.try_set(Some(settings.sandbox_all)); }
            Err(e) => { error.try_set(Some(e)); }
        }
        match ipc::call_noargs::<bool>("is_sandbox_supported").await {
            Ok(is_supported) => { supported.try_set(Some(is_supported)); }
            Err(e) => { error.try_set(Some(e)); }
        }
    });

    let save = move |sandbox: SandboxSettings| {
        error.set(None);
        busy.set(true);
        let args = SaveArgs { id: id.get_value(), sandbox };
        leptos::task::spawn_local(async move {
            match ipc::call::<_, ()>("save_sandbox_settings", &args).await {
                Ok(()) => {
                    // Untracked: notifying would rebuild the page and close the open tab.
                    instances.update_untracked(|list| {
                        if let Some(meta) = list.iter_mut().find(|meta| meta.id == args.id) {
                            meta.sandbox = args.sandbox.clone();
                        }
                    });
                    settings.try_set(args.sandbox);
                }
                Err(e) => { error.try_set(Some(e)); }
            }
            busy.try_set(false);
        });
    };
    let save_domains = move |text: String| {
        let (mut domains, mut wrong) = (Vec::new(), Vec::new());
        for entry in text.split([' ', ',', '\n', '\t', '\r']).filter(|entry| !entry.is_empty()) {
            match clean_domain(entry) {
                Some(domain) if !domains.contains(&domain) => domains.push(domain),
                Some(_) => {}
                None => wrong.push(entry.to_string()),
            }
        }
        if wrong.is_empty() {
            save(SandboxSettings { domains, ..settings.get_untracked() });
        } else {
            error.set(Some(format!("Not saved, as these are not domains: {}", wrong.join(", "))));
        }
    };

    let level = move || LEVELS.into_iter().find(|(level, ..)| settings.with(|s| s.network == *level)).unwrap_or(LEVELS[0]);
    let enabled = Signal::derive(move || settings.with(|s| s.is_enabled(sandbox_all.get().unwrap_or(false))));
    let is_custom = Memo::new(move |_| settings.with(|s| s.network == NetworkLevel::Custom));

    let hint = css! {
        font-size: 0.8rem;
        opacity: 0.65;
        margin: 0 0 16px 0;
    };
    let problem = css! {
        font-size: 0.85rem;
        color: #c0392b;
        margin: 0 0 14px 0;
    };
    let switch_row = css! {
        display: flex;
        align-items: center;
        gap: 12px;
        font-size: 0.88rem;
        margin-bottom: 14px;
    };
    let details = css! {
        font-size: 0.8rem;
        margin: 0 0 16px 0;
        & summary { cursor: pointer; }
        & ul { margin: 8px 0 12px 0; }
    };
    let level_picker = css! { max-width: 360px; };

    view! {
        {move || error.get().map(|e| view! { <p class=problem role="alert">{e}</p> })}
        <Show when=move || supported.get() == Some(false)>
            <p class=hint>"This computer cannot run games in the sandbox. An instance with it switched on does not start here."</p>
        </Show>
        <div class=switch_row>
            <Switch
                checked=enabled
                disabled=Signal::derive(move || busy.get() || sandbox_all.get().is_none() || (supported.get() != Some(true) && !enabled.get()))
                on_change=Callback::new(move |enabled| save(SandboxSettings { enabled, switched_off: !enabled, ..settings.get_untracked() }))
                label="Run this instance in the sandbox"
            />
            <span>"Run this instance in the sandbox (beta)"</span>
        </div>
        <Show when=move || settings.with(|s| !s.is_chosen()) && sandbox_all.get().is_some()>
            <p class=hint>"Set by \"Sandbox all instances\" on the Settings page until you switch it here."</p>
        </Show>
        <p class=hint>
            "Keeps the game and its mods away from the rest of your computer, so a malicious mod can do less harm. Some mods may not work. Changes apply from the next launch on. If the sandbox cannot be set up, the game does not start."
        </p>
        <details class=details>
            <summary>"What it protects"</summary>
            <ul>
                <li>"Your files, passwords saved in Windows, browsers and other programs"</li>
                <li>"Your Microsoft, Google and WebDAV sign-ins in the launcher"</li>
                <li>"Other instances, and the game files that all instances share"</li>
                <li>"What you copied, unless you allow copy and paste"</li>
            </ul>
            "What it does not protect"
            <ul>
                <li>"This instance's own worlds and settings"</li>
                <li>"Your microphone, which mods can record with every network level"</li>
                <li>"The Minecraft session of this launch, which mods can read and use until it expires"</li>
                <li>"Against flaws in Windows or your graphics driver"</li>
            </ul>
        </details>
        <Show when=move || enabled.get()>
            <SettingsProp
                label="Copy and paste"
                hint="Off, you cannot copy or paste in the game, such as a server's address. On, mods can also read and change what you copied elsewhere, such as passwords."
            >
                <div class=switch_row style="margin: 0; min-height: 40px;">
                    <Switch
                        checked=Signal::derive(move || settings.with(|s| s.clipboard))
                        disabled=busy
                        on_change=Callback::new(move |clipboard| save(SandboxSettings { clipboard, ..settings.get_untracked() }))
                        label="Allow copy and paste"
                    />
                    <span>"Allow copy and paste"</span>
                </div>
            </SettingsProp>
            <SettingsProp label="Network" hint="What the game and its mods can connect to.">
                <div class=level_picker>
                    <SegmentedControl
                        items=LEVELS.iter().map(|(_, value, label, _)| (*value, *label)).collect()
                        selected=Signal::derive(move || level().1.to_string())
                        on_change=Callback::new(move |chosen: String| {
                            let network = LEVELS.iter().find(|(_, value, ..)| *value == chosen).map(|(level, ..)| *level);
                            if let Some(network) = network.filter(|_| !busy.get_untracked()) {
                                save(SandboxSettings { network, ..settings.get_untracked() });
                            }
                        })
                    />
                </div>
                <p class=hint style="margin: 10px 0 0 0;">{move || level().3}</p>
                <Show when=move || settings.with(|s| s.network != NetworkLevel::Standard)>
                    <details class=details style="margin: 8px 0 0 0;">
                        <summary>"Sites of Strict"</summary>
                        <ul>{STRICT_DOMAINS.iter().map(|domain| view! { <li>{*domain}</li> }).collect_view()}</ul>
                    </details>
                </Show>
            </SettingsProp>
            <Show when=move || is_custom.get()>
                <SettingsProp
                    label="Your domains"
                    hint="One per line. All below a domain is included. Add the port, such as play.example.org:25570, of a Minecraft server that does not use 25565 or a website that does not use 80 or 443. Enter a server in your own network by its IP address."
                >
                    <textarea
                        class=input_class()
                        style="width: 100%; min-height: 90px; box-sizing: border-box; resize: vertical;"
                        aria-label="Your domains"
                        placeholder="play.example.org"
                        prop:value=move || settings.with(|s| s.domains.join("\n"))
                        on:change=move |ev| save_domains(event_target_value(&ev))
                    />
                </SettingsProp>
            </Show>
        </Show>
    }
}
