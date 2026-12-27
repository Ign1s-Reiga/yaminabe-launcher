use bamboo_css_macro::css;
use leptos::prelude::*;
use leptos::{component, view, IntoView};
use serde::Serialize;
use yaminabe_launcher_shared::datamodels::{AppSettings, DriveAccount, GoogleDriveStatus};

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

/// Connects the user's Google Drive: the sign-in, and whose Drive it is after that.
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

    let intro = css! {
        font-size: 0.8rem;
        opacity: 0.55;
        margin: 0 0 16px 0;
    };
    let hint = css! {
        font-size: 0.8rem;
        opacity: 0.55;
        margin: 8px 0 0 0;
    };
    let text = css! {
        font-size: 0.88rem;
        margin: 0 0 14px 0;
    };
    let problem = css! {
        font-size: 0.85rem;
        color: #c0392b;
        margin: 0 0 14px 0;
    };
    let buttons = css! {
        display: flex;
        flex-wrap: wrap;
        gap: 8px;
    };

    // `None` until it is loaded.
    let sync_all: RwSignal<Option<bool>> = RwSignal::new(None);
    // As typed, with commas in between.
    let excluded = RwSignal::new(String::new());
    let excluded_saved = RwSignal::new(false);
    leptos::task::spawn_local(async move {
        if let Ok(settings) = ipc::call_noargs::<AppSettings>("get_settings").await {
            sync_all.try_set(Some(settings.sync_all));
            excluded.try_set(settings.sync_excluded.join(", "));
        }
    });
    let save_excluded = move |_| {
        error.set(None);
        excluded_saved.set(false);
        let folders = excluded.with_untracked(|text| {
            text.split(',').map(str::trim).filter(|name| !name.is_empty()).map(str::to_string).collect()
        });
        leptos::task::spawn_local(async move {
            match ipc::call::<_, ()>("set_sync_excluded", ExcludedArgs { folders }).await {
                Ok(()) => { excluded_saved.try_set(true); }
                Err(e) => { error.try_set(Some(e)); }
            }
        });
    };
    let set_sync_all = Callback::new(move |on: bool| {
        error.set(None);
        leptos::task::spawn_local(async move {
            match ipc::call::<_, ()>("set_sync_all", SyncAllArgs { on }).await {
                Ok(()) => { sync_all.try_set(Some(on)); }
                Err(e) => { error.try_set(Some(e)); }
            }
        });
    });
    let switch_row = css! {
        display: flex;
        align-items: center;
        gap: 12px;
        font-size: 0.88rem;
        margin-top: 20px;
    };

    let excluded_label = css! {
        display: flex;
        flex-direction: column;
        gap: 6px;
        max-width: 420px;
        font-size: 0.88rem;
        margin: 20px 0 10px 0;
    };

    view! {
        <p class=intro>
            "Keep instances in sync between your computers through your own Google Drive. The launcher sees only the files it makes itself, and your sign-in stays in this computer's credential store."
        </p>
        {move || error.get().map(|e| view! { <p class=problem role="alert">{e}</p> })}
        {move || match status.get() {
            None if error.with(Option::is_some) => ().into_any(),
            None => view! { <p class=text>"Loading…"</p> }.into_any(),
            Some(GoogleDriveStatus::Unavailable) => view! {
                <p class=text>"This build of the launcher has no Google sign-in, so Cloud Sync is not available."</p>
            }.into_any(),
            Some(GoogleDriveStatus::SignedOut) if signing_in.get() => view! {
                <p class=text>"Finish the sign-in in your browser."</p>
                <div class=buttons>
                    <Button variant=ButtonVariant::Secondary on_click=Callback::new(move |_| cancel())>"Cancel"</Button>
                </div>
            }.into_any(),
            Some(GoogleDriveStatus::SignedOut) => view! {
                <Button variant=ButtonVariant::Primary on_click=sign_in>"Sign in with Google"</Button>
            }.into_any(),
            Some(GoogleDriveStatus::SignedIn) => view! {
                {move || match account.get() {
                    None => view! { <p class=text>"Checking the connection…"</p> }.into_any(),
                    Some(Ok(a)) => view! { <p class=text>{describe(&a)}</p> }.into_any(),
                    Some(Err(e)) => view! { <p class=problem role="alert">{e}</p> }.into_any(),
                }}
                <div class=buttons>
                    <Button variant=ButtonVariant::Secondary on_click=Callback::new(move |_| check())>"Check again"</Button>
                    <Button variant=ButtonVariant::Secondary on_click=Callback::new(move |_| run("disconnect_google_drive"))>"Sign out"</Button>
                </div>
                <div class=switch_row>
                    <Switch
                        checked=Signal::derive(move || sync_all.get().unwrap_or(false))
                        disabled=Signal::derive(move || sync_all.get().is_none())
                        on_change=set_sync_all
                        label="Sync all instances"
                    />
                    <span>"Sync all instances, also new ones, except those switched off in their own settings"</span>
                </div>
                <p class=hint>
                    "An instance syncs before each launch and after the game ends. At first it includes saves, mods, config, resourcepacks, shaderpacks, screenshots, options.txt and the other files beside them. Choose others in its own Settings tab."
                </p>
                <label class=excluded_label>
                    "Folders to leave out at first"
                    <input
                        class=input_class()
                        type="text"
                        placeholder="screenshots, shaderpacks"
                        prop:value=move || excluded.get()
                        on:input=move |ev| {
                            excluded_saved.set(false);
                            excluded.set(event_target_value(&ev));
                        }
                    />
                </label>
                <div class=buttons>
                    <Button
                        variant=ButtonVariant::Secondary
                        disabled=Signal::derive(move || sync_all.get().is_none())
                        on_click=Callback::new(save_excluded)
                    >
                        "Save"
                    </Button>
                </div>
                <p class=hint role="status">
                    {move || if excluded_saved.get() {
                        "Saved."
                    } else {
                        "Separate them with commas. This counts for instances that were never synced and have no choice of their own."
                    }}
                </p>
            }.into_any(),
        }}
    }
}

/// Whose Drive is connected and how full it is.
fn describe(account: &DriveAccount) -> String {
    let gb = |bytes: u64| format!("{:.1} GB", bytes as f64 / 1_073_741_824.0);
    match account.limit {
        Some(limit) => format!("Connected as {}. {} of {} used.", account.email, gb(account.used), gb(limit)),
        None => format!("Connected as {}. {} used.", account.email, gb(account.used)),
    }
}
