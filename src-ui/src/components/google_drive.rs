use bamboo_css_macro::css;
use leptos::prelude::*;
use leptos::{component, view, IntoView};
use phosphor_leptos::{Icon, GOOGLE_DRIVE_LOGO};
use yaminabe_launcher_shared::datamodels::{DriveAccount, GoogleDriveStatus};

use crate::components::ui::*;
use crate::ipc;

/// Connects the user's Google Drive: the sign-in, and after that whose Drive it is and
/// how full it is. `in_use` says whether the instances are kept there, and `on_change`
/// is called when that may have changed.
#[component]
pub fn GoogleDrivePanel(#[prop(into)] in_use: Signal<bool>, on_change: Callback<()>) -> impl IntoView {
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
        leptos::task::spawn_local(async move {
            show(ipc::call_noargs(command).await);
            on_change.try_run(());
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
            on_change.try_run(());
        });
    });

    let use_it = Callback::new(move |_| {
        error.set(None);
        leptos::task::spawn_local(async move {
            if let Err(e) = ipc::call_noargs::<()>("use_google_drive").await {
                error.try_set(Some(e));
            }
            on_change.try_run(());
        });
    });

    leptos::task::spawn_local(async move { show(ipc::call_noargs("get_google_drive_status").await) });
    on_cleanup(move || {
        if signing_in.get_untracked() {
            cancel();
        }
    });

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
    view! {
        {move || error.get().map(|e| view! { <p class=problem role="alert">{e}</p> })}
        {move || match status.get() {
            None if error.with(Option::is_some) => ().into_any(),
            None => view! { <p class=text>"Loading…"</p> }.into_any(),
            Some(GoogleDriveStatus::Unavailable) => view! {
                <p class=text>"This build of the launcher has no Google sign-in, so choose another storage."</p>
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
                        <Show when=move || !in_use.get()>
                            <Button variant=ButtonVariant::Primary size=ButtonSize::Small on_click=use_it>"Use Google Drive"</Button>
                        </Show>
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
            }.into_any(),
        }}
    }
}

fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1_073_741_824.0)
}
