use bamboo_css_macro::{css, cx};
use leptos::portal::Portal;
use leptos::prelude::*;
use leptos::{component, view, IntoView};
use phosphor_leptos::{CHECK_CIRCLE, CLOUD, FOLDER, GOOGLE_DRIVE_LOGO, Icon, IconData, IconWeight};
use serde::Serialize;
use yaminabe_launcher_shared::datamodels::{
    AppSettings, DEFAULT_FOLDERS, DriveAccount, OTHER_FILES, SyncProvider, SyncStorages,
};

use crate::components::instance_sync::sync_folder_label;
use crate::components::modal::storage_modal::StorageModal;
use crate::components::settings::SettingsProp;
use crate::components::ui::*;
use crate::ipc;

#[derive(Serialize)]
struct ProviderArgs {
    provider: SyncProvider,
}

#[derive(Serialize)]
struct SyncAllArgs {
    on: bool,
}

#[derive(Serialize)]
struct ExcludedArgs {
    folders: Vec<String>,
}

pub fn provider_name(provider: SyncProvider) -> &'static str {
    match provider {
        SyncProvider::GoogleDrive => "Google Drive",
        SyncProvider::Folder => "Folder or NAS",
        SyncProvider::WebDav => "WebDAV",
    }
}

pub fn provider_icon(provider: SyncProvider) -> IconData {
    match provider {
        SyncProvider::GoogleDrive => GOOGLE_DRIVE_LOGO,
        SyncProvider::Folder => FOLDER,
        SyncProvider::WebDav => CLOUD,
    }
}

/// Settings' Cloud Sync: the storages that are set up, of which one is in use, and what
/// syncs unless an instance chooses itself.
#[component]
pub fn CloudSyncSection() -> impl IntoView {
    // `None` until the backend has answered.
    let storages: RwSignal<Option<SyncStorages>> = RwSignal::new(None);
    let error: RwSignal<Option<String>> = RwSignal::new(None);
    let busy = RwSignal::new(false);
    let setting_up = RwSignal::new(false);

    // An answer can arrive after the page was left, hence the `try_set`s.
    let load = move || async move {
        match ipc::call_noargs::<SyncStorages>("get_sync_storages").await {
            Ok(loaded) => { storages.try_set(Some(loaded)); }
            Err(e) => { error.try_set(Some(e)); }
        }
    };
    leptos::task::spawn_local(load());
    let run = move |command: &'static str, provider: SyncProvider| {
        error.set(None);
        busy.set(true);
        leptos::task::spawn_local(async move {
            if let Err(e) = ipc::call::<_, ()>(command, ProviderArgs { provider }).await {
                error.try_set(Some(e));
            }
            // Also after an error, to show what is really in use.
            load().await;
            busy.try_set(false);
        });
    };
    let in_use = Memo::new(move |_| storages.with(|s| s.as_ref().and_then(|s| s.in_use)));

    let problem = css! {
        font-size: 0.85rem;
        color: #c0392b;
        margin: 0 0 14px 0;
    };
    let list = css! {
        border: 1px solid var(--tertiary-color);
        border-radius: 10px;
        overflow: hidden;
        margin-bottom: 12px;
        & > div + div { border-top: 1px solid var(--tertiary-color); }
    };
    let note = css! {
        font-size: 0.8rem;
        opacity: 0.7;
        margin: 0 0 12px 0;
    };
    let add = css! { margin-bottom: 24px; };

    let rows = move || storages.get().filter(|s| !s.set_up.is_empty()).map(|s| {
        let hint = match (s.in_use, s.set_up.len()) {
            (None, _) => Some("None of these is in use. Select one to sync with it."),
            (Some(_), 1) => None,
            _ => Some("After a change, instances are uploaded to the new storage. The copies in the old one stay."),
        };
        view! {
            <div class=list role="radiogroup" aria-label="Storage">
                {s.set_up.iter().map(|&provider| {
                    let place = match provider {
                        SyncProvider::GoogleDrive => String::new(),
                        SyncProvider::Folder => s.folder.clone(),
                        SyncProvider::WebDav if s.webdav.user.is_empty() => s.webdav.url.clone(),
                        SyncProvider::WebDav => format!("{} as {}", s.webdav.url, s.webdav.user),
                    };
                    view! {
                        <StorageRow
                            provider
                            place
                            in_use=s.in_use == Some(provider)
                            busy
                            on_use=Callback::new(move |()| run("use_storage", provider))
                            on_remove=Callback::new(move |()| run("remove_storage", provider))
                        />
                    }
                }).collect_view()}
            </div>
            {hint.map(|hint| view! { <p class=note>{hint}</p> })}
        }
    });

    view! {
        {move || error.get().map(|e| view! { <p class=problem role="alert">{e}</p> })}
        {rows}
        <Show when=move || storages.with(Option::is_some)>
            <div class=add>
                <Button
                    variant=ButtonVariant::Secondary
                    disabled=busy
                    on_click=Callback::new(move |_| setting_up.set(true))
                >
                    "Set up a storage"
                </Button>
            </div>
        </Show>
        <Show when=move || in_use.get().is_some()>
            <SyncDefaults />
        </Show>
        <Show when=move || setting_up.get()>
            // Outside the page's form, which Enter would save.
            <Portal>
                <StorageModal
                    storages=storages.get_untracked().unwrap_or_default()
                    on_close=Callback::new(move |()| setting_up.set(false))
                    on_done=Callback::new(move |()| {
                        setting_up.set(false);
                        leptos::task::spawn_local(load());
                    })
                />
            </Portal>
        </Show>
    }
}

/// A storage that is set up, and whether it can be reached.
#[component]
fn StorageRow(
    provider: SyncProvider,
    /// Empty for Google Drive, whose account the check tells.
    place: String,
    in_use: bool,
    busy: RwSignal<bool>,
    on_use: Callback<()>,
    on_remove: Callback<()>,
) -> impl IntoView {
    // The answer of the last check, `None` while one runs.
    let reached: RwSignal<Option<Result<Option<DriveAccount>, String>>> = RwSignal::new(None);
    let check = move || {
        reached.set(None);
        leptos::task::spawn_local(async move {
            reached.try_set(Some(ipc::call("check_storage", ProviderArgs { provider }).await));
        });
    };
    check();

    let row = css! {
        display: flex;
        align-items: center;
        gap: 12px;
        padding: 14px 16px;
    };
    let choice = css! {
        flex: 1;
        min-width: 0;
        display: flex;
        align-items: center;
        gap: 14px;
        cursor: pointer;
        & > input { flex-shrink: 0; margin: 0; width: 16px; height: 16px; accent-color: #3a9e5f; cursor: pointer; }
        & > svg { flex-shrink: 0; }
    };
    let details = css! {
        flex: 1;
        min-width: 0;
        display: grid;
        gap: 3px;
        font-size: 0.8rem;
    };
    let title = css! {
        font-size: 0.95rem;
        font-weight: 600;
    };
    let address = css! {
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
        opacity: 0.7;
    };
    let failed = css! { color: color-mix(in srgb, #c0392b 65%, var(--text-color)); };
    let used = css! {
        display: flex;
        align-items: center;
        gap: 6px;
        flex-shrink: 0;
        font-size: 0.82rem;
        font-weight: 600;
        color: color-mix(in srgb, #3a9e5f 65%, var(--text-color));
    };

    let full_place = place.clone();
    let state = move || match reached.get() {
        None if place.is_empty() => view! { <span class=address>"Checking the connection…"</span> }.into_any(),
        Some(Ok(Some(a))) => {
            let used = match a.limit {
                Some(limit) => format!("{} · {} of {} used", a.email, gb(a.used), gb(limit)),
                None => format!("{} · {} used", a.email, gb(a.used)),
            };
            view! { <span class=address title=used.clone()>{used.clone()}</span> }.into_any()
        }
        answer => view! {
            <span class=address title=full_place.clone()>{place.clone()}</span>
            {answer.and_then(Result::err).map(|e| view! { <span class=failed role="alert">{e}</span> })}
        }.into_any(),
    };
    view! {
        <div class=row>
            <label class=choice>
                <input
                    type="radio"
                    name="sync_provider"
                    prop:checked=in_use
                    prop:disabled=move || busy.get()
                    on:click=move |ev| {
                        // The mark moves once the backend has changed it.
                        ev.prevent_default();
                        if !in_use {
                            on_use.run(());
                        }
                    }
                />
                <Icon icon=provider_icon(provider) size="26px" />
                <span class=details>
                    <span class=title>{provider_name(provider)}</span>
                    {state}
                </span>
            </label>
            {in_use.then(|| view! {
                <span class=used>
                    <Icon icon=CHECK_CIRCLE weight=IconWeight::Fill size="18px" />
                    "In use"
                </span>
            })}
            <Show when=move || matches!(reached.get(), Some(Err(_)))>
                <Button variant=ButtonVariant::Secondary size=ButtonSize::Small on_click=Callback::new(move |_| check())>"Try again"</Button>
            </Show>
            <Button
                variant=ButtonVariant::Secondary
                size=ButtonSize::Small
                disabled=busy
                on_click=Callback::new(move |_| on_remove.run(()))
            >
                {if provider == SyncProvider::GoogleDrive { "Sign out" } else { "Disconnect" }}
            </Button>
        </div>
    }
}

fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1_073_741_824.0)
}

/// What syncs unless an instance chooses itself.
#[component]
fn SyncDefaults() -> impl IntoView {
    let error: RwSignal<Option<String>> = RwSignal::new(None);
    // `None` until they are loaded.
    let sync_all: RwSignal<Option<bool>> = RwSignal::new(None);
    let excluded: RwSignal<Option<Vec<String>>> = RwSignal::new(None);
    leptos::task::spawn_local(async move {
        match ipc::call_noargs::<AppSettings>("get_settings").await {
            Ok(settings) => {
                sync_all.try_set(Some(settings.sync_all));
                excluded.try_set(Some(settings.sync_excluded));
            }
            Err(e) => { error.try_set(Some(e)); }
        }
    });
    let set_sync_all = Callback::new(move |on: bool| {
        error.set(None);
        leptos::task::spawn_local(async move {
            match ipc::call::<_, ()>("set_sync_all", SyncAllArgs { on }).await {
                Ok(()) => { sync_all.try_set(Some(on)); }
                Err(e) => { error.try_set(Some(e)); }
            }
        });
    });
    let is_included = move |name: &str| {
        excluded.with(|list| list.iter().flatten().all(|e| !e.eq_ignore_ascii_case(name)))
    };
    // While one change is saved, no other can be made.
    let saving = RwSignal::new(false);
    let include = move |name: &'static str, on: bool| {
        error.set(None);
        saving.set(true);
        let before = excluded.get_untracked();
        let folders: Vec<String> = DEFAULT_FOLDERS
            .into_iter()
            .filter(|f| if *f == name { !on } else { !untrack(|| is_included(f)) })
            .map(str::to_string)
            .collect();
        excluded.set(Some(folders.clone()));
        leptos::task::spawn_local(async move {
            if let Err(e) = ipc::call::<_, ()>("set_sync_excluded", ExcludedArgs { folders }).await {
                error.try_set(Some(e));
                excluded.try_set(before);
            }
            saving.try_set(false);
        });
    };

    let problem = css! {
        font-size: 0.85rem;
        color: #c0392b;
        margin: 0 0 14px 0;
    };
    let control = css! {
        display: flex;
        align-items: center;
        gap: 12px;
        min-height: 40px;
        font-size: 0.88rem;
    };
    let folder_list = css! {
        display: grid;
        grid-template-columns: repeat(auto-fill, minmax(150px, 1fr));
        gap: 10px 16px;
        padding: 11px 0 4px 0;
        font-size: 0.88rem;
    };
    let folder = css! {
        display: flex;
        align-items: center;
        gap: 10px;
        cursor: pointer;
        & input { flex-shrink: 0; accent-color: #3a9e5f; }
    };
    let wide = css! { grid-column: 1 / -1; };

    let folders = move || DEFAULT_FOLDERS.into_iter().map(|name| view! {
        <label class=cx!(folder, if name == OTHER_FILES { wide } else { "" })>
            <input
                type="checkbox"
                prop:checked=move || is_included(name)
                prop:disabled=move || saving.get() || excluded.with(Option::is_none)
                on:change=move |ev| include(name, event_target_checked(&ev))
            />
            <span>{sync_folder_label(name)}</span>
        </label>
    }).collect_view();

    view! {
        {move || error.get().map(|e| view! { <p class=problem role="alert">{e}</p> })}
        <SettingsProp label="Sync all instances" hint="Also new ones. Those you switched off in their own settings stay off.">
            <div class=control>
                <Switch
                    checked=Signal::derive(move || sync_all.get().unwrap_or(false))
                    disabled=Signal::derive(move || sync_all.get().is_none())
                    on_change=set_sync_all
                    label="Sync all instances"
                />
                <span>{move || sync_all.get().map(|on| if on { "On" } else { "Off" })}</span>
            </div>
        </SettingsProp>
        <SettingsProp
            label="What to sync"
            hint="For instances that have not synced yet. You can change it for each one in its own Settings tab. A modpack's mods and resource packs come from its site instead."
        >
            <div class=folder_list role="group" aria-label="What to sync">{folders}</div>
        </SettingsProp>
    }
}
