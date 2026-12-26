use bamboo_css_macro::css;
use leptos::prelude::*;
use leptos::{component, view, IntoView};
use phosphor_leptos::INFO;
use serde::Serialize;
use yaminabe_launcher_shared::datamodels::{AppSettings, DriveAccount, GoogleDriveStatus};

use crate::components::ui::*;
use crate::ipc;

const PERSONAL_SETUP_URL: &str = "https://console.cloud.google.com/auth/overview/personal";
const DRIVE_API_URL: &str = "https://console.cloud.google.com/apis/library/drive.googleapis.com";
const GUIDE_URL: &str = "https://github.com/Ign1s-Reiga/yaminabe-launcher/blob/main/docs/google-drive-setup.md";

#[derive(Serialize)]
struct DisconnectArgs {
    credentials: bool,
}

#[derive(Serialize)]
struct SyncAllArgs {
    on: bool,
}

/// Connects the user's Google Drive through an OAuth client they made in their
/// own Google Cloud project: the import of its file, the sign-in, and whose Drive
/// it is once that works. An information button opens the steps to make the file.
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
    let disconnect = move |credentials: bool| {
        error.set(None);
        leptos::task::spawn_local(async move {
            show(ipc::call("disconnect_google_drive", DisconnectArgs { credentials }).await);
        });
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

    let show_steps: RwSignal<bool> = RwSignal::new(false);

    let intro_row = css! {
        display: flex;
        align-items: flex-start;
        gap: 16px;
        margin-bottom: 16px;
    };
    let intro = css! {
        flex: 1;
        font-size: 0.8rem;
        opacity: 0.55;
        margin: 0;
    };
    let hint = css! {
        font-size: 0.8rem;
        opacity: 0.55;
        margin: 8px 0 0 0;
    };
    let steps = css! {
        font-size: 0.88rem;
        line-height: 1.6;
        margin: 0;
        padding-left: 20px;
        & li { margin-bottom: 8px; }
        & a { color: #3a9e5f; }
    };
    let text = css! {
        font-size: 0.88rem;
        margin: 0 0 14px 0;
    };
    let guide_link = css! {
        font-size: 0.88rem;
        color: #3a9e5f;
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

    let remove_button = move || view! {
        <Button variant=ButtonVariant::Secondary on_click=Callback::new(move |_| disconnect(true))>
            "Remove credentials"
        </Button>
    };

    // `None` until it is loaded.
    let sync_all: RwSignal<Option<bool>> = RwSignal::new(None);
    leptos::task::spawn_local(async move {
        if let Ok(settings) = ipc::call_noargs::<AppSettings>("get_settings").await {
            sync_all.try_set(Some(settings.sync_all));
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
    let switch_row = css! {
        display: flex;
        align-items: center;
        gap: 12px;
        font-size: 0.88rem;
        margin-top: 20px;
    };

    view! {
        <div class=intro_row>
            <p class=intro>
                "Connect your Google Drive through your own free Google Cloud project. The launcher sees only the files it makes itself, and your credentials stay in this computer's credential store."
            </p>
            <IconButton
                variant=ButtonVariant::Secondary
                icon=INFO
                label="How to import credentials"
                on_click=Callback::new(move |_| show_steps.set(true))
            />
        </div>
        <Show when=move || show_steps.get() fallback=|| ()>
            <ModalOverlay>
                <ModalBox>
                    <ModalBody>
                        <h2 style="margin: 0 0 16px 0;">"How to import credentials"</h2>
                        <ol class=steps>
                            <li>
                                "Open "
                                <a href=PERSONAL_SETUP_URL target="_blank">"Google's Personal mode setup"</a>
                                " with the Google account whose Drive you want to use. Choose \"Desktop app\", accept Google's terms if you agree, and click Continue."
                            </li>
                            <li>"Click \"Download JSON\" before you close Google's dialog. Google shows the secret only once."</li>
                            <li>
                                "Turn on the "
                                <a href=DRIVE_API_URL target="_blank">"Google Drive API"</a>
                                " for that project."
                            </li>
                            <li>"Close this, click \"Import credentials file\", pick the downloaded file, then sign in with the same account."</li>
                        </ol>
                    </ModalBody>
                    <ModalFooter>
                        <a class=guide_link href=GUIDE_URL target="_blank">"Full guide and help with problems"</a>
                        <Button variant=ButtonVariant::Secondary on_click=Callback::new(move |_| show_steps.set(false))>
                            "Close"
                        </Button>
                    </ModalFooter>
                </ModalBox>
            </ModalOverlay>
        </Show>
        {move || error.get().map(|e| view! { <p class=problem role="alert">{e}</p> })}
        {move || match status.get() {
            None if error.with(Option::is_some) => ().into_any(),
            None => view! { <p class=text>"Loading…"</p> }.into_any(),
            Some(GoogleDriveStatus::NotSetUp) => view! {
                <Button variant=ButtonVariant::Primary on_click=Callback::new(move |_| run("import_google_credentials"))>
                    "Import credentials file"
                </Button>
            }.into_any(),
            Some(GoogleDriveStatus::SignedOut) if signing_in.get() => view! {
                <p class=text>"Finish the sign-in in your browser. If Google shows an error there, cancel and open the full guide from the information button above."</p>
                <div class=buttons>
                    <Button variant=ButtonVariant::Secondary on_click=Callback::new(move |_| cancel())>"Cancel"</Button>
                </div>
            }.into_any(),
            Some(GoogleDriveStatus::SignedOut) => view! {
                <p class=text>
                    "Your credentials are imported. Sign in with the Google account that made the project."
                </p>
                <div class=buttons>
                    <Button variant=ButtonVariant::Primary on_click=sign_in>"Sign in with Google"</Button>
                    {remove_button()}
                </div>
            }.into_any(),
            Some(GoogleDriveStatus::SignedIn) => view! {
                {move || match account.get() {
                    None => view! { <p class=text>"Checking the connection…"</p> }.into_any(),
                    Some(Ok(a)) => view! { <p class=text>{describe(&a)}</p> }.into_any(),
                    Some(Err(e)) => view! { <p class=problem role="alert">{e}</p> }.into_any(),
                }}
                <div class=buttons>
                    <Button variant=ButtonVariant::Secondary on_click=Callback::new(move |_| check())>"Check again"</Button>
                    <Button variant=ButtonVariant::Secondary on_click=Callback::new(move |_| disconnect(false))>"Sign out"</Button>
                    {remove_button()}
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
                    "For now an instance syncs when you press \"Sync now\" in its Settings tab, where you also choose its folders."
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
