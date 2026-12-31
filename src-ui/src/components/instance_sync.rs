use bamboo_css_macro::{css, cx};
use leptos::prelude::*;
use leptos::{component, view, IntoView};
use leptos_router::components::A;
use phosphor_leptos::{CARET_DOWN, CARET_RIGHT, Icon, IconWeight, WARNING};
use serde::Serialize;
use yaminabe_launcher_shared::datamodels::{
    CloudInstance, DEFAULT_FOLDERS, GoogleDriveStatus, OTHER_FILES, SyncChoice, SyncFolder, SyncSettings,
};

use crate::components::activity_dock::{ago, InstallJob};
use crate::components::delete_cloud_copy::DeleteCloudCopy;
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

/// An instance's sync with the user's Google Drive, shared by the page's button and
/// its settings.
#[derive(Clone, Copy)]
pub struct InstanceSync {
    id: StoredValue<String>,
    signed_in: RwSignal<Option<bool>>,
    settings: RwSignal<Option<SyncSettings>>,
    error: RwSignal<Option<String>>,
    /// While a change is saved or a sync runs, nothing else can be changed.
    busy: RwSignal<bool>,
    /// Counts the loads and saves, as an answer from before the last one is outdated.
    latest: StoredValue<u32>,
}

// An answer can arrive after the page was left, hence the `try_set`s.
impl InstanceSync {
    pub fn new(instance_id: String) -> Self {
        let sync = Self {
            id: StoredValue::new(instance_id),
            signed_in: RwSignal::new(None),
            settings: RwSignal::new(None),
            error: RwSignal::new(None),
            busy: RwSignal::new(false),
            latest: StoredValue::new(0),
        };
        leptos::task::spawn_local(async move {
            match ipc::call_noargs::<GoogleDriveStatus>("get_google_drive_status").await {
                Ok(status) => {
                    sync.signed_in.try_set(Some(status == GoogleDriveStatus::SignedIn));
                    sync.load().await;
                }
                Err(e) => { sync.error.try_set(Some(e)); }
            }
        });
        // Such as the sync after a game. One by hand loads them itself.
        let jobs = use_context::<RwSignal<Vec<InstallJob>>>().expect("install jobs context");
        let is_idle = Memo::new(move |_| {
            sync.id.with_value(|id| jobs.with(|jobs| jobs.iter().all(|j| j.id != *id || j.done || j.error.is_some())))
        });
        Effect::new(move |was_idle: Option<bool>| {
            let is_idle = is_idle.get();
            if is_idle && was_idle == Some(false) && !sync.busy.get_untracked() {
                leptos::task::spawn_local(sync.load());
            }
            is_idle
        });
        sync
    }

    async fn load(self) {
        let Some(id) = self.id.try_get_value() else { return };
        let own = self.next();
        let answer = ipc::call::<_, SyncSettings>("get_sync_settings", InstanceArgs { id }).await;
        if self.latest.try_get_value() != Some(own) {
            return;
        }
        match answer {
            Ok(loaded) => { self.settings.try_set(Some(loaded)); }
            Err(e) => { self.error.try_set(Some(e)); }
        }
    }

    fn next(self) -> u32 {
        self.latest.update_value(|latest| *latest += 1);
        self.latest.get_value()
    }

    fn save(self, enabled: Option<bool>, folders: Option<Vec<String>>) {
        self.error.set(None);
        self.busy.set(true);
        self.next();
        let args = SaveArgs { id: self.id.get_value(), enabled, folders };
        leptos::task::spawn_local(async move {
            if let Err(e) = ipc::call::<_, ()>("save_sync_settings", args).await {
                self.error.try_set(Some(e));
            }
            // Also after an error, to show what is really saved.
            self.load().await;
            self.busy.try_set(false);
        });
    }

    fn is_enabled(self) -> bool {
        self.signed_in.get() == Some(true) && self.settings.with(|s| s.as_ref().is_some_and(|s| s.enabled))
    }
}

/// Syncs a synced instance by hand, and asks which version to keep if both sides have
/// changed. The activity dock shows how it goes. Not while the game is `running`.
#[component]
pub fn SyncNowButton(sync: InstanceSync, running: Signal<bool>) -> impl IntoView {
    let toasts = use_context::<Toasts>().expect("toasts");
    let syncing = RwSignal::new(false);
    let conflict: RwSignal<Vec<CloudInstance>> = RwSignal::new(Vec::new());
    let start = move |keep: Option<SyncChoice>| {
        conflict.set(Vec::new());
        sync.busy.set(true);
        syncing.set(true);
        let args = SyncArgs { id: sync.id.get_value(), keep };
        leptos::task::spawn_local(async move {
            match ipc::call::<_, Vec<CloudInstance>>("sync_instance", args).await {
                Ok(cloud) => { conflict.try_set(cloud); }
                Err(e) => toasts.push(WARNING, "Not synced".to_string(), vec![e]),
            }
            sync.load().await;
            syncing.try_set(false);
            sync.busy.try_set(false);
        });
    };

    let title = css! {
        margin: 0 0 8px 0;
        font-size: 1.1rem;
        font-weight: 600;
    };
    let text = css! {
        margin: 0;
        font-size: 0.9rem;
        opacity: 0.7;
        line-height: 1.5;
    };
    let versions = css! {
        display: flex;
        flex-direction: column;
        gap: 8px;
    };
    let cloud_buttons = move || conflict.get().into_iter().map(|cloud| {
        let label = format!("Keep the one from {}, {}", cloud.synced_by, ago(cloud.synced_at));
        view! {
            <Button
                variant=ButtonVariant::Secondary
                on_click=Callback::new(move |_| start(Some(SyncChoice::Cloud(cloud.clone()))))
            >
                {label}
            </Button>
        }
    }).collect_view();

    view! {
        <Show when=move || sync.is_enabled()>
            <Button
                variant=ButtonVariant::Secondary
                size=ButtonSize::Big
                disabled=Signal::derive(move || sync.busy.get() || running.get())
                on_click=Callback::new(move |_| start(None))
            >
                {move || if syncing.get() { "Syncing…" } else { "Sync now" }}
            </Button>
        </Show>
        <Show when=move || !conflict.with(Vec::is_empty)>
            <DialogOverlay>
                <DialogBox>
                    <div role="alert">
                        <p class=title>"Which version do you want to keep?"</p>
                        <p class=text>
                            "This instance has changed both here and on another computer. If you keep the other one, this computer's is saved in .launcher/sync-backup until the next download. If you keep this one, Google Drive holds the other until the next upload."
                        </p>
                    </div>
                    <div class=versions>
                        <Button
                            variant=ButtonVariant::Secondary
                            on_click=Callback::new(move |_| start(Some(SyncChoice::Here(conflict.get_untracked()))))
                        >
                            "Keep this computer's"
                        </Button>
                        {cloud_buttons}
                    </div>
                    <DialogFooter>
                        <Button variant=ButtonVariant::Secondary on_click=Callback::new(move |_| conflict.set(Vec::new()))>
                            "Cancel"
                        </Button>
                    </DialogFooter>
                </DialogBox>
            </DialogOverlay>
        </Show>
    }
}

/// The line of a folder or of a group of them.
fn folder_line() -> &'static str {
    css! {
        display: flex;
        align-items: center;
        gap: 10px;
        padding: 4px 0;
        & input { flex-shrink: 0; margin: 0; accent-color: #3a9e5f; cursor: pointer; }
    }
}

fn folder_detail() -> &'static str {
    css! {
        margin-left: auto;
        opacity: 0.55;
    }
}

/// Reports the names it stands for and whether they were ticked to `choose`.
#[component]
fn FolderRow(folder: SyncFolder, busy: RwSignal<bool>, choose: Callback<(Vec<String>, bool)>) -> impl IntoView {
    let SyncFolder { name, chosen, link, size } = folder;
    let detail = if link {
        "a link, not synced".to_string()
    } else {
        size.map_or("not there yet".to_string(), format_size)
    };
    let clickable = css! { cursor: pointer; };
    view! {
        <label class=cx!(folder_line(), clickable)>
            <input
                type="checkbox"
                prop:checked=chosen
                prop:disabled=move || busy.get() || link
                on:change={
                    let name = name.clone();
                    move |ev| choose.run((vec![name.clone()], event_target_checked(&ev)))
                }
            />
            <span>{sync_folder_label(&name).to_string()}</span>
            <span class=folder_detail()>{detail}</span>
        </label>
    }
}

/// Folders that one box ticks all at once. A click on its name shows or hides them.
#[component]
fn FolderGroup(
    label: &'static str,
    folders: Vec<SyncFolder>,
    open: RwSignal<bool>,
    busy: RwSignal<bool>,
    choose: Callback<(Vec<String>, bool)>,
    children: Children,
) -> impl IntoView {
    let size = folders.iter().filter_map(|f| f.size).sum();
    // A link is never synced, so it does not count.
    let folders: Vec<SyncFolder> = folders.into_iter().filter(|f| !f.link).collect();
    let chosen = folders.iter().filter(|f| f.chosen).count();
    let is_empty = folders.is_empty();
    let is_all = !is_empty && chosen == folders.len();
    let is_some = chosen > 0 && !is_all;
    let names: Vec<String> = folders.into_iter().map(|f| f.name).collect();
    let toggle = css! {
        display: flex;
        align-items: center;
        gap: 6px;
        padding: 0;
        background: none;
        border: none;
        color: var(--text-color);
        font: inherit;
        font-weight: 600;
        cursor: pointer;
    };
    let inside = css! { padding-left: 24px; };
    view! {
        <div class=folder_line()>
            <input
                type="checkbox"
                aria-label=label
                prop:checked=is_all
                prop:indeterminate=is_some
                prop:disabled=move || busy.get() || is_empty
                on:change=move |ev| choose.run((names.clone(), event_target_checked(&ev)))
            />
            <button
                type="button"
                class=toggle
                aria-expanded=move || if open.get() { "true" } else { "false" }
                on:click=move |_| open.update(|open| *open = !*open)
            >
                {label}
                {move || view! {
                    <Icon icon=if open.get() { CARET_DOWN } else { CARET_RIGHT } size="14px" weight=IconWeight::Bold />
                }}
            </button>
            <span class=folder_detail()>{format_size(size)}</span>
        </div>
        <div class=inside style:display=move || if open.get() { "block" } else { "none" }>
            {children()}
        </div>
    }
}

/// Whether an instance is synced, and which of its folders. Every change is saved at
/// once.
#[component]
pub fn InstanceSyncSection(sync: InstanceSync) -> impl IntoView {
    let InstanceSync { signed_in, settings, error, busy, .. } = sync;
    // The folders can have changed since the page was opened.
    if !busy.get_untracked() {
        leptos::task::spawn_local(sync.load());
    }
    // Kept here, as the list is built anew after each change.
    let (root_open, others_open) = (RwSignal::new(true), RwSignal::new(false));
    let choose = Callback::new(move |(names, chosen): (Vec<String>, bool)| {
        let folders = settings.with_untracked(|s| {
            let folders = s.iter().flat_map(|s| &s.folders);
            folders
                .filter(|f| if names.contains(&f.name) { chosen } else { f.chosen })
                .map(|f| f.name.clone())
                .collect()
        });
        sync.save(None, Some(folders));
    });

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
        max-width: 460px;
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
    let folders = move || {
        let all = settings.get().map(|s| s.folders).unwrap_or_default();
        let is_named = |f: &SyncFolder| f.name != OTHER_FILES && DEFAULT_FOLDERS.contains(&f.name.as_str());
        let (named, others): (Vec<_>, Vec<_>) = all.iter().cloned().partition(is_named);
        let rows = move |folders: Vec<SyncFolder>| {
            folders.into_iter().map(|folder| view! { <FolderRow folder=folder busy=busy choose=choose /> }).collect_view()
        };
        view! {
            <FolderGroup label="Instance folder" folders=all open=root_open busy=busy choose=choose>
                {rows(named)}
                <FolderGroup label="Other folders and files" folders=others.clone() open=others_open busy=busy choose=choose>
                    {rows(others)}
                </FolderGroup>
            </FolderGroup>
        }
    };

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
                    on_change=Callback::new(move |on| sync.save(Some(on), None))
                    label="Sync this instance"
                />
                <span>"Sync this instance with your Google Drive"</span>
            </div>
            <Show
                when=move || enabled.get()
                fallback=move || view! { <p class=hint>"Switching it off leaves the copy in Google Drive as it is."</p> }
            >
                <p class=hint>
                    "The launcher downloads a newer version before each launch, and uploads what changed after the game ends. Its settings are always included. \"Other files\" are those beside the folders, such as the server list, but no logs. The box of a group ticks all that is in it. What is not ticked is left out, and stays as it is on each computer. Do not use this for an instance in a folder that a sync app already syncs."
                </p>
                <fieldset class=folder_list>
                    <legend class=legend>"What to sync"</legend>
                    {folders}
                </fieldset>
                <p class=text>{last}</p>
            </Show>
            // Also while the sync is off, as the copy stays there then.
            <Show when=move || settings.with(|s| s.as_ref().is_some_and(|s| s.last.is_some()))>
                <DeleteCloudCopy
                    id=sync.id.get_value()
                    label="Delete from Google Drive"
                    question="Delete this instance's copy from Google Drive? This cannot be undone. What is on this \
                              computer stays, but anything newer that only Google Drive has is lost. This and your \
                              other computers stop syncing the instance.".to_string()
                    disabled=busy
                    on_deleted=Callback::new(move |()| leptos::task::spawn_local(sync.load()))
                />
            </Show>
        </Show>
    }
}
