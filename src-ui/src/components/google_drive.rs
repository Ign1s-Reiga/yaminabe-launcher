use bamboo_css_macro::{css, cx};
use leptos::prelude::*;
use leptos::{component, view, IntoView};
use leptos_router::components::A;
use phosphor_leptos::{Icon, GOOGLE_DRIVE_LOGO};
use serde::Serialize;
use yaminabe_launcher_shared::datamodels::{AppSettings, DEFAULT_FOLDERS, DriveAccount, GoogleDriveStatus, OTHER_FILES};

use crate::components::instance_sync::sync_folder_label;
use crate::components::settings::SettingsProp;
use crate::components::ui::*;
use crate::ipc;

#[derive(Serialize)]
struct SyncAllArgs {
    on: bool,
}

#[derive(Serialize)]
struct ExcludedArgs {
    folders: Vec<String>,
}

/// Connects the user's Google Drive: the sign-in, and after that whose Drive it
/// is, how full it is, and what syncs with it.
#[component]
pub fn GoogleDriveSection() -> impl IntoView {
    // `None` until the backend has answered.
    let status: RwSignal<Option<GoogleDriveStatus>> = RwSignal::new(None);
    let error: RwSignal<Option<String>> = RwSignal::new(None);
    let signing_in: RwSignal<bool> = RwSignal::new(false);
    // The answer of the last check, `None` while one runs.
    let account: RwSignal<Option<Result<DriveAccount, String>>> = RwSignal::new(None);

    // An answer can arrive after the page was left, hence the `try_set`s.
    let check = move || {
        account.set(None);
        leptos::task::spawn_local(async move {
            let answer = ipc::call_noargs::<DriveAccount>("check_google_drive").await;
            account.try_set(Some(answer));
        });
    };
    let show = move |answer: Result<GoogleDriveStatus, String>| {
        if status.is_disposed() {
            return;
        }
        match answer {
            Ok(new) => {
                status.set(Some(new));
                if new == GoogleDriveStatus::SignedIn {
                    check();
                }
            }
            Err(e) => error.set(Some(e)),
        }
    };
    let run = move |command: &'static str| {
        error.set(None);
        leptos::task::spawn_local(async move { show(ipc::call_noargs(command).await) });
    };
    let cancel = move || {
        leptos::task::spawn_local(async move {
            if let Err(e) = ipc::call_noargs::<()>("cancel_google_drive_sign_in").await {
                log::warn!("cancel_google_drive_sign_in failed: {e}");
            }
        });
    };
    let sign_in = Callback::new(move |_| {
        error.set(None);
        signing_in.set(true);
        leptos::task::spawn_local(async move {
            let answer = ipc::call_noargs("connect_google_drive").await;
            signing_in.try_set(false);
            show(answer);
        });
    });

    run("get_google_drive_status");
    on_cleanup(move || {
        if signing_in.get_untracked() {
            cancel();
        }
    });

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
    let hint = css! {
        font-size: 0.8rem;
        opacity: 0.7;
        margin: 12px 0 0 0;
    };
    let problem = css! {
        font-size: 0.85rem;
        color: #c0392b;
        margin: 0 0 14px 0;
    };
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
    let email = css! {
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
        opacity: 0.7;
    };
    let storage = css! {
        display: block;
        width: 100%;
        max-width: 320px;
        height: 8px;
        margin: 10px 0 4px 0;
        accent-color: #3a9e5f;
    };
    let failed = css! { color: color-mix(in srgb, #c0392b 65%, var(--text-color)); };
    let actions = css! {
        display: flex;
        flex-shrink: 0;
        gap: 8px;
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

    let account_details = move || match account.get() {
        None => view! { <p class=state>"Checking the connection…"</p> }.into_any(),
        Some(Ok(a)) => {
            let used = match a.limit {
                Some(limit) => format!("{} of {} used in this Google account", gb(a.used), gb(limit)),
                None => format!("{} used in this Google account", gb(a.used)),
            };
            view! {
                <p class=state>"Connected to Google Drive"</p>
                <p class=email title=a.email.clone()>{a.email.clone()}</p>
                {a.limit.map(|limit| view! {
                    <progress class=storage max=limit.to_string() value=a.used.to_string() aria-hidden="true"></progress>
                })}
                <p>{used}</p>
            }.into_any()
        }
        Some(Err(e)) => view! {
            <p class=state>"The connection does not work"</p>
            <p class=failed role="alert">{e}</p>
        }.into_any(),
    };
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
        {move || match status.get() {
            None if error.with(Option::is_some) => ().into_any(),
            None => view! { <p class=text>"Loading…"</p> }.into_any(),
            Some(GoogleDriveStatus::Unavailable) => view! {
                <p class=text>"This build of the launcher has no Google sign-in, so Cloud Sync is not available."</p>
            }.into_any(),
            Some(GoogleDriveStatus::SignedOut) if signing_in.get() => view! {
                <p class=text role="status">
                    "Finish the sign-in in your browser, and allow access to Google Drive when Google asks. This page then goes on by itself."
                </p>
                <Button variant=ButtonVariant::Secondary on_click=Callback::new(move |_| cancel())>"Cancel"</Button>
            }.into_any(),
            Some(GoogleDriveStatus::SignedOut) => view! {
                <p class=text>"Play the same worlds on all your computers. Your instances are kept in your own Google Drive."</p>
                <Button variant=ButtonVariant::Primary on_click=sign_in>"Sign in with Google"</Button>
                <p class=hint>
                    "The launcher uses a hidden part of your Google Drive, so its files do not show up between yours, and it sees none of yours. Your sign-in stays in this computer's credential store."
                </p>
            }.into_any(),
            Some(GoogleDriveStatus::SignedIn) => view! {
                <div class=card>
                    <Icon icon=GOOGLE_DRIVE_LOGO size="32px" />
                    <div class=details>{account_details}</div>
                    <div class=actions>
                        <Show when=move || matches!(account.get(), Some(Err(_)))>
                            <Button variant=ButtonVariant::Secondary size=ButtonSize::Small on_click=Callback::new(move |_| check())>"Try again"</Button>
                        </Show>
                        <Button
                            variant=ButtonVariant::Secondary
                            size=ButtonSize::Small
                            on_click=Callback::new(move |_| run("disconnect_google_drive"))
                        >
                            "Sign out"
                        </Button>
                    </div>
                </div>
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
            }.into_any(),
        }}
    }
}

fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1_073_741_824.0)
}
