use bamboo_css_macro::css;
use leptos::prelude::*;
use leptos::{component, view, IntoView};
use leptos_router::components::A;
use serde::Serialize;
use yaminabe_launcher_shared::datamodels::{
    CloudInstance, GoogleDriveStatus, OTHER_FILES, SyncChoice, SyncOutcome, SyncSettings,
};

use crate::components::activity_dock::ago;
use crate::components::ui::*;
use crate::ipc;

#[derive(Serialize)]
struct InstanceArgs {
    id: String,
}

#[derive(Serialize)]
struct SaveArgs {
    id: String,
    enabled: Option<bool>,
    folders: Option<Vec<String>>,
}

#[derive(Serialize)]
struct SyncArgs {
    id: String,
    keep: Option<SyncChoice>,
}

/// What a file or folder that can be synced is called on the page.
pub fn sync_folder_label(name: &str) -> &str {
    if name == OTHER_FILES { "Other files in the instance's folder" } else { name }
}

/// An instance's sync with the user's Google Drive: whether and which folders,
/// a sync by hand, and which side to keep if both have changed. Every change is
/// saved at once.
#[component]
pub fn InstanceSyncSection(instance_id: String) -> impl IntoView {
    let id = StoredValue::new(instance_id);
    let signed_in: RwSignal<Option<bool>> = RwSignal::new(None);
    let settings: RwSignal<Option<SyncSettings>> = RwSignal::new(None);
    let error: RwSignal<Option<String>> = RwSignal::new(None);
    // While a change is saved or a sync runs, nothing else can be changed.
    let busy = RwSignal::new(false);
    let syncing = RwSignal::new(false);
    let result: RwSignal<Option<&'static str>> = RwSignal::new(None);
    let conflict: RwSignal<Vec<CloudInstance>> = RwSignal::new(Vec::new());

    // An answer can arrive after the page was left, hence the `try_set`s.
    let load = move || async move {
        let Some(id) = id.try_get_value() else { return };
        match ipc::call::<_, SyncSettings>("get_sync_settings", InstanceArgs { id }).await {
            Ok(loaded) => { settings.try_set(Some(loaded)); }
            Err(e) => { error.try_set(Some(e)); }
        }
    };
    leptos::task::spawn_local(async move {
        match ipc::call_noargs::<GoogleDriveStatus>("get_google_drive_status").await {
            Ok(status) => {
                signed_in.try_set(Some(status == GoogleDriveStatus::SignedIn));
                load().await;
            }
            Err(e) => { error.try_set(Some(e)); }
        }
    });

    let save = move |enabled: Option<bool>, folders: Option<Vec<String>>| {
        error.set(None);
        result.set(None);
        busy.set(true);
        let args = SaveArgs { id: id.get_value(), enabled, folders };
        leptos::task::spawn_local(async move {
            if let Err(e) = ipc::call::<_, ()>("save_sync_settings", args).await {
                error.try_set(Some(e));
            }
            // Also after an error, to show what is really saved.
            load().await;
            busy.try_set(false);
        });
    };
    let choose = move |name: String, chosen: bool| {
        let folders = settings.with_untracked(|s| {
            let folders = s.iter().flat_map(|s| &s.folders);
            folders.filter(|f| if f.name == name { chosen } else { f.chosen }).map(|f| f.name.clone()).collect()
        });
        save(None, Some(folders));
    };
    let sync = move |keep: Option<SyncChoice>| {
        error.set(None);
        result.set(None);
        conflict.set(Vec::new());
        busy.set(true);
        syncing.set(true);
        let args = SyncArgs { id: id.get_value(), keep };
        leptos::task::spawn_local(async move {
            match ipc::call::<_, SyncOutcome>("sync_instance", args).await {
                Ok(SyncOutcome::UpToDate) => { result.try_set(Some("Everything is up to date.")); }
                Ok(SyncOutcome::Uploaded) => { result.try_set(Some("Your changes are uploaded.")); }
                Ok(SyncOutcome::Downloaded) => { result.try_set(Some("The newer version is downloaded.")); }
                Ok(SyncOutcome::Conflict(cloud)) => { conflict.try_set(cloud); }
                Err(e) => { error.try_set(Some(e)); }
            }
            load().await;
            syncing.try_set(false);
            busy.try_set(false);
        });
    };

    let text = css! {
        font-size: 0.88rem;
        margin: 0 0 14px 0;
        & a { color: #3a9e5f; }
    };
    let hint = css! {
        font-size: 0.8rem;
        opacity: 0.55;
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
    let folder_list = css! {
        display: flex;
        flex-direction: column;
        gap: 8px;
        border: none;
        margin: 0 0 16px 0;
        padding: 0;
        font-size: 0.88rem;
    };
    let legend = css! {
        font-weight: 600;
        opacity: 0.7;
        margin-bottom: 8px;
        padding: 0;
    };
    let folder_row = css! {
        display: flex;
        align-items: center;
        gap: 10px;
        max-width: 420px;
        cursor: pointer;
        & input { accent-color: #3a9e5f; }
    };
    let folder_size = css! {
        margin-left: auto;
        opacity: 0.55;
    };
    let question = css! {
        border: 1px solid var(--secondary-color);
        border-radius: 8px;
        padding: 14px;
        margin-bottom: 16px;
    };
    let buttons = css! {
        display: flex;
        flex-wrap: wrap;
        gap: 8px;
    };

    let folders = move || settings.get().map(|s| s.folders).unwrap_or_default().into_iter().map(|folder| {
        let name = folder.name.clone();
        let label = sync_folder_label(&name).to_string();
        let detail = if folder.link {
            "a link, not synced".to_string()
        } else {
            folder.size.map_or("not there yet".to_string(), format_size)
        };
        view! {
            <label class=folder_row>
                <input
                    type="checkbox"
                    prop:checked=folder.chosen
                    prop:disabled=move || busy.get() || folder.link
                    on:change=move |ev| choose(name.clone(), event_target_checked(&ev))
                />
                <span>{label}</span>
                <span class=folder_size>{detail}</span>
            </label>
        }
    }).collect_view();

    let cloud_buttons = move || conflict.get().into_iter().map(|cloud| {
        let label = format!("Keep the one from {}, {}", cloud.synced_by, ago(cloud.synced_at));
        view! {
            <Button
                variant=ButtonVariant::Secondary
                on_click=Callback::new(move |_| sync(Some(SyncChoice::Cloud(cloud.clone()))))
            >
                {label}
            </Button>
        }
    }).collect_view();

    let enabled = Signal::derive(move || settings.with(|s| s.as_ref().is_some_and(|s| s.enabled)));
    let last = move || settings.with(|s| s.as_ref().and_then(|s| s.last.as_ref()).map_or(
        "Not synced yet.".to_string(),
        |last| format!("Last synced version: from {}, {}.", last.synced_by, ago(last.synced_at)),
    ));

    view! {
        {move || error.get().map(|e| view! { <p class=problem role="alert">{e}</p> })}
        <Show when=move || signed_in.get() == Some(false)>
            <p class=text>
                "To sync this instance between computers, first connect your Google Drive in "
                <A href="/settings">"Settings"</A>
                "."
            </p>
        </Show>
        <Show when=move || signed_in.get() == Some(true) && settings.with(Option::is_some)>
            <div class=switch_row>
                <Switch
                    checked=enabled
                    disabled=busy
                    on_change=Callback::new(move |on| save(Some(on), None))
                    label="Sync this instance"
                />
                <span>"Sync this instance with your Google Drive"</span>
            </div>
            <Show
                when=move || enabled.get()
                fallback=move || view! { <p class=hint>"Switching it off leaves the copy in Google Drive as it is."</p> }
            >
                <p class=hint>
                    "The launcher downloads a newer version before each launch, and uploads what changed after the game ends. Its settings are always included. \"Other files\" are those beside the folders, such as the server list, but no logs. What is not ticked is left out, and stays as it is on each computer. Do not use this for an instance in a folder that a sync app already syncs."
                </p>
                <fieldset class=folder_list>
                    <legend class=legend>"What to sync"</legend>
                    {folders}
                </fieldset>
                <Show when=move || !conflict.with(Vec::is_empty)>
                    <div class=question role="alert">
                        <p class=text>
                            "This instance has changed both here and on another computer. Which version do you want to keep? If you keep the other one, this computer's is saved in .launcher/sync-backup until the next download. If you keep this one, Google Drive holds the other until the next upload."
                        </p>
                        <div class=buttons>
                            <Button
                                variant=ButtonVariant::Secondary
                                on_click=Callback::new(move |_| sync(Some(SyncChoice::Here(conflict.get_untracked()))))
                            >
                                "Keep this computer's"
                            </Button>
                            {cloud_buttons}
                        </div>
                    </div>
                </Show>
                <p class=text role="status">{move || result.get().map(str::to_string).unwrap_or_else(last)}</p>
                <Button
                    variant=ButtonVariant::Primary
                    disabled=busy
                    on_click=Callback::new(move |_| sync(None))
                >
                    {move || if syncing.get() { "Syncing…" } else { "Sync now" }}
                </Button>
            </Show>
        </Show>
    }
}
