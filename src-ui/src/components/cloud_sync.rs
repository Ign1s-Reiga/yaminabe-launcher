use bamboo_css_macro::{css, cx};
use leptos::prelude::*;
use leptos::{component, view, IntoView};
use leptos_router::components::A;
use phosphor_leptos::{CLOUD, FOLDER, Icon, IconWeight, WARNING};
use serde::Serialize;
use yaminabe_launcher_shared::datamodels::{AppSettings, DEFAULT_FOLDERS, OTHER_FILES, SyncStorage};

use crate::components::google_drive::GoogleDrivePanel;
use crate::components::instance_sync::sync_folder_label;
use crate::components::settings::SettingsProp;
use crate::components::ui::*;
use crate::ipc;

#[derive(Serialize)]
struct FolderArgs {
    path: String,
}

#[derive(Serialize)]
struct WebDavArgs {
    url: String,
    user: String,
    password: String,
}

#[derive(Serialize)]
struct SyncAllArgs {
    on: bool,
}

#[derive(Serialize)]
struct ExcludedArgs {
    folders: Vec<String>,
}

const GOOGLE_DRIVE: &str = "google-drive";
const SYNC_FOLDER: &str = "folder";
const WEBDAV: &str = "webdav";

fn kind_of(storage: &SyncStorage) -> &'static str {
    match storage {
        SyncStorage::Off | SyncStorage::GoogleDrive => GOOGLE_DRIVE,
        SyncStorage::Folder { .. } => SYNC_FOLDER,
        SyncStorage::WebDav { .. } => WEBDAV,
    }
}

/// Settings' Cloud Sync: where the instances are kept, and once that is set up, what
/// syncs unless an instance chooses itself.
#[component]
pub fn CloudSyncSection() -> impl IntoView {
    // The storage in use and whether it is set up, `None` until the backend has answered.
    let storage: RwSignal<Option<(SyncStorage, bool)>> = RwSignal::new(None);
    let error: RwSignal<Option<String>> = RwSignal::new(None);
    // The kind whose panel is open. It need not be the one in use.
    let shown = RwSignal::new(GOOGLE_DRIVE.to_string());

    // An answer can arrive after the page was left, hence the `try_set`s.
    let load = move |open_it: bool| {
        leptos::task::spawn_local(async move {
            let loaded = async {
                let settings = ipc::call_noargs::<AppSettings>("get_settings").await?;
                Ok::<_, String>((settings.sync_storage, ipc::call_noargs("is_cloud_connected").await?))
            };
            match loaded.await {
                Ok(new) => {
                    if open_it {
                        shown.try_set(kind_of(&new.0).to_string());
                    }
                    storage.try_set(Some(new));
                }
                Err(e) => { error.try_set(Some(e)); }
            }
        });
    };
    load(true);
    let on_change = Callback::new(move |()| load(false));
    let connected = Memo::new(move |_| storage.with(|s| s.as_ref().filter(|(_, connected)| *connected).map(|(s, _)| kind_of(s))));
    let loaded = Memo::new(move |_| storage.with(Option::is_some));
    let in_use = move |kind: &'static str| Signal::derive(move || connected.get() == Some(kind));

    let text = css! {
        font-size: 0.88rem;
        margin: 0 0 14px 0;
    };
    let problem = css! {
        font-size: 0.85rem;
        color: #c0392b;
        margin: 0 0 14px 0;
    };
    let panel = css! { margin-top: 18px; };

    view! {
        {move || error.get().map(|e| view! { <p class=problem role="alert">{e}</p> })}
        <SettingsProp
            label="Storage"
            hint="Where all your computers keep the instances. Choose the same one on each. After a change they are uploaded again, and the copies in the old one stay."
        >
            <SegmentedControl
                items=vec![(GOOGLE_DRIVE, "Google Drive"), (SYNC_FOLDER, "Folder or NAS"), (WEBDAV, "WebDAV")]
                selected=shown
                on_change=Callback::new(move |kind| shown.set(kind))
            />
        </SettingsProp>
        <div class=panel>
            {move || {
                let kind = shown.get();
                connected.get().is_some_and(|used| used != kind).then(|| {
                    let name = match connected.get() {
                        Some(SYNC_FOLDER) => "a folder",
                        Some(WEBDAV) => "a WebDAV server",
                        _ => "Google Drive",
                    };
                    view! { <p class=text>{format!("Your instances are kept in {name} now, until you connect this one.")}</p> }
                })
            }}
            {move || match shown.get().as_str() {
                _ if !loaded.get() => ().into_any(),
                SYNC_FOLDER => view! { <FolderPanel storage in_use=in_use(SYNC_FOLDER) on_change /> }.into_any(),
                WEBDAV => view! { <WebDavPanel storage in_use=in_use(WEBDAV) on_change /> }.into_any(),
                _ => view! { <GoogleDrivePanel in_use=in_use(GOOGLE_DRIVE) on_change /> }.into_any(),
            }}
        </div>
        <Show when=move || connected.get().is_some()>
            <SyncDefaults />
        </Show>
    }
}

/// A folder on a drive or a network share.
#[component]
fn FolderPanel(
    storage: RwSignal<Option<(SyncStorage, bool)>>,
    in_use: Signal<bool>,
    on_change: Callback<()>,
) -> impl IntoView {
    let path = RwSignal::new(storage.with_untracked(|s| match s {
        Some((SyncStorage::Folder { path }, _)) => path.clone(),
        _ => String::new(),
    }));
    let setup = Setup::new(on_change);
    let connect = move || setup.run("use_sync_folder", FolderArgs { path: path.get_untracked().trim().to_string() });
    view! {
        <Show
            when=move || in_use.get()
            fallback=move || view! {
                <SetupForm setup connect ready=Signal::derive(move || !path.with(|p| p.trim().is_empty())) button="Use this folder">
                    <SettingsProp
                        label="Folder"
                        hint="On a NAS, a shared drive or an external one. The launcher makes its own folder in it, and everyone who can open that can read and change your instances."
                    >
                        <PathInput
                            default_value=path.get_untracked()
                            placeholder=r"\\NAS\games"
                            on_change=Callback::new(move |new| path.set(new))
                        />
                    </SettingsProp>
                </SetupForm>
            }
        >
            <StorageCard
                title="Connected to your folder"
                place=Signal::derive(move || path.get())
                setup
            />
        </Show>
    }
}

/// A folder on a WebDAV server.
#[component]
fn WebDavPanel(
    storage: RwSignal<Option<(SyncStorage, bool)>>,
    in_use: Signal<bool>,
    on_change: Callback<()>,
) -> impl IntoView {
    let (saved_url, saved_user) = storage.with_untracked(|s| match s {
        Some((SyncStorage::WebDav { url, user }, _)) => (url.clone(), user.clone()),
        _ => Default::default(),
    });
    let (url, user, password) = (RwSignal::new(saved_url), RwSignal::new(saved_user), RwSignal::new(String::new()));
    let setup = Setup::new(on_change);
    let connect = move || {
        setup.run("use_webdav", WebDavArgs {
            url: url.get_untracked(),
            user: user.get_untracked(),
            password: password.get_untracked(),
        });
    };
    let warning = css! {
        display: flex;
        gap: 10px;
        font-size: 0.85rem;
        line-height: 1.45;
        margin: 0 0 18px 0;
        color: color-mix(in srgb, #c0392b 65%, var(--text-color));
        & > svg { flex-shrink: 0; margin-top: 1px; }
    };
    let is_open = Memo::new(move |_| url.with(|url| url.trim().to_ascii_lowercase().starts_with("http://")));
    let warn_if_open = move || view! {
        <Show when=move || is_open.get()>
            <p class=warning role="status">
                <Icon icon=WARNING weight=IconWeight::Bold size="18px" />
                "This address begins with http://, so your password and your files are sent unencrypted. Others on the network can read them. Use https:// if the server offers it."
            </p>
        </Show>
    };
    view! {
        <Show
            when=move || in_use.get()
            fallback=move || {
                // Not kept longer than the form is open.
                password.set(String::new());
                view! {
                    <SetupForm setup connect ready=Signal::derive(move || !url.with(|u| u.trim().is_empty())) button="Connect">
                        <SettingsProp
                            label="Address"
                            hint="Of a folder on the server. Nextcloud shows it under Files → Files settings → WebDAV."
                        >
                            <TextInput
                                default_value=url.get_untracked()
                                placeholder="https://cloud.example.com/remote.php/dav/files/me"
                                on_change=Callback::new(move |new| url.set(new))
                            />
                        </SettingsProp>
                        {warn_if_open()}
                        <SettingsProp label="User name" hint="As on the server.">
                            <TextInput default_value=user.get_untracked() on_change=Callback::new(move |new| user.set(new)) />
                        </SettingsProp>
                        <SettingsProp
                            label="Password"
                            hint="Kept in this computer's credential store. Use an app password if your server offers one."
                        >
                            <TextInput password=true on_change=Callback::new(move |new| password.set(new)) />
                        </SettingsProp>
                    </SetupForm>
                }
            }
        >
            <StorageCard
                title="Connected to the WebDAV server"
                place=Signal::derive(move || {
                    let (url, user) = (url.get(), user.get());
                    if user.is_empty() { url } else { format!("{url} as {user}") }
                })
                setup
            />
            {warn_if_open()}
        </Show>
    }
}

/// The state of a storage that is set up or given up.
#[derive(Clone, Copy)]
struct Setup {
    busy: RwSignal<bool>,
    error: RwSignal<Option<String>>,
    on_change: Callback<()>,
}

impl Setup {
    fn new(on_change: Callback<()>) -> Self {
        Setup { busy: RwSignal::new(false), error: RwSignal::new(None), on_change }
    }

    fn run(self, command: &'static str, args: impl Serialize + 'static) {
        if self.busy.get_untracked() {
            return;
        }
        self.busy.set(true);
        self.error.set(None);
        leptos::task::spawn_local(async move {
            let answer = ipc::call::<_, ()>(command, args).await;
            self.busy.try_set(false);
            self.error.try_set(answer.err());
            self.on_change.try_run(());
        });
    }
}

#[component]
fn SetupForm(
    setup: Setup,
    connect: impl Fn() + Copy + Send + Sync + 'static,
    ready: Signal<bool>,
    button: &'static str,
    children: Children,
) -> impl IntoView {
    let problem = css! {
        font-size: 0.85rem;
        color: #c0392b;
        margin: 0 0 14px 0;
    };
    let form = css! { margin-bottom: 20px; };
    view! {
        // Enter would save the page's settings instead.
        <div class=form on:keydown=move |ev| {
            let in_field = event_target::<leptos::web_sys::Element>(&ev).tag_name() == "INPUT";
            if ev.key() == "Enter" && in_field {
                ev.prevent_default();
                if ready.get_untracked() {
                    connect();
                }
            }
        }>
            {children()}
            {move || setup.error.get().map(|e| view! { <p class=problem role="alert">{e}</p> })}
            <Button
                variant=ButtonVariant::Primary
                disabled=Signal::derive(move || setup.busy.get() || !ready.get())
                on_click=Callback::new(move |_| connect())
            >
                {move || if setup.busy.get() { "Connecting…" } else { button }}
            </Button>
        </div>
    }
}

/// The folder or server in use, and whether it can be reached.
#[component]
fn StorageCard(title: &'static str, #[prop(into)] place: Signal<String>, setup: Setup) -> impl IntoView {
    // The answer of the last check, `None` while one runs.
    let reached: RwSignal<Option<Result<(), String>>> = RwSignal::new(None);
    let check = move || {
        reached.set(None);
        leptos::task::spawn_local(async move {
            reached.try_set(Some(ipc::call_noargs("check_storage").await));
        });
    };
    check();

    let card = css! {
        display: flex;
        align-items: center;
        gap: 14px;
        padding: 14px;
        border: 1px solid var(--secondary-color);
        border-radius: 10px;
        margin-bottom: 20px;
    };
    let details = css! {
        flex: 1;
        min-width: 0;
        font-size: 0.82rem;
    };
    let state = css! {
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
    let actions = css! {
        display: flex;
        flex-shrink: 0;
        gap: 8px;
    };
    let icon = if title.contains("folder") { FOLDER } else { CLOUD };
    view! {
        <div class=card>
            <Icon icon=icon size="32px" />
            <div class=details>
                <p class=state>
                    {move || match reached.get() {
                        None => "Checking the connection…",
                        Some(Ok(())) => title,
                        Some(Err(_)) => "The connection does not work",
                    }}
                </p>
                <p class=address title=move || place.get()>{move || place.get()}</p>
                {move || reached.get().and_then(Result::err).or_else(|| setup.error.get())
                    .map(|e| view! { <p class=failed role="alert">{e}</p> })}
            </div>
            <div class=actions>
                <Show when=move || matches!(reached.get(), Some(Err(_)))>
                    <Button variant=ButtonVariant::Secondary size=ButtonSize::Small on_click=Callback::new(move |_| check())>"Try again"</Button>
                </Show>
                <Button
                    variant=ButtonVariant::Secondary
                    size=ButtonSize::Small
                    disabled=Signal::derive(move || setup.busy.get())
                    on_click=Callback::new(move |_| setup.run("stop_using_storage", ()))
                >
                    "Disconnect"
                </Button>
            </div>
        </div>
    }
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

    let text = css! {
        font-size: 0.88rem;
        margin: 0 0 14px 0;
        & a { color: #3a9e5f; }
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
        <p class=text>
            {move || match sync_all.get() {
                None => "",
                Some(true) => "Your instances sync before each launch and after the game ends. ",
                Some(false) => "Next, choose what to sync: all instances here, or single ones in their own Settings tab. ",
            }}
            "To get an instance from another computer, open Cloud in the "
            <A href="/library">"Library"</A>
            "."
        </p>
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
