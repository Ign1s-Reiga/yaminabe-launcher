use bamboo_css_macro::css;
use leptos::prelude::*;
use leptos::{component, view, web_sys, IntoView};
use phosphor_leptos::{CARET_RIGHT, Icon, IconWeight, WARNING};
use serde::Serialize;
use yaminabe_launcher_shared::datamodels::{SyncProvider, SyncStorages};

use crate::components::cloud_sync::{provider_icon, provider_name};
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

const PROVIDERS: [(SyncProvider, &str); 3] = [
    (SyncProvider::GoogleDrive, "In your own Google account"),
    (SyncProvider::Folder, "On a network share or an external drive"),
    (SyncProvider::WebDav, "On a server such as Nextcloud"),
];

/// Sets up a storage for Cloud Sync: first its kind, then what it needs. `on_done` is
/// called once it works and is saved.
#[component]
pub fn StorageModal(storages: SyncStorages, on_close: Callback<()>, on_done: Callback<()>) -> impl IntoView {
    let chosen: RwSignal<Option<SyncProvider>> = RwSignal::new(None);
    let error: RwSignal<Option<String>> = RwSignal::new(None);
    let busy = RwSignal::new(false);
    let path = RwSignal::new(storages.folder.clone());
    let url = RwSignal::new(storages.webdav.url.clone());
    let user = RwSignal::new(storages.webdav.user.clone());
    let password = RwSignal::new(String::new());
    let has_google = storages.has_google;
    let storages = StoredValue::new(storages);

    // The modal can be gone once an answer arrives, hence the `try_`s.
    let finish = move |answer: Result<bool, String>| {
        busy.try_set(false);
        match answer {
            Ok(true) => { on_done.try_run(()); }
            Ok(false) => {}
            Err(e) => { error.try_set(Some(e)); }
        }
    };
    let is_ready = move || match chosen.get() {
        None => false,
        Some(SyncProvider::GoogleDrive) => has_google,
        Some(SyncProvider::Folder) => !path.with(|path| path.trim().is_empty()),
        Some(SyncProvider::WebDav) => !url.with(|url| url.trim().is_empty()),
    };
    let connect = move || {
        let Some(provider) = chosen.get_untracked() else { return };
        if busy.get_untracked() || !untrack(is_ready) {
            return;
        }
        error.set(None);
        busy.set(true);
        leptos::task::spawn_local(async move {
            finish(match provider {
                SyncProvider::GoogleDrive => ipc::call_noargs("connect_google_drive").await,
                SyncProvider::Folder => {
                    let args = FolderArgs { path: path.get_untracked().trim().to_string() };
                    ipc::call::<_, ()>("set_up_sync_folder", args).await.map(|()| true)
                }
                SyncProvider::WebDav => {
                    let args = WebDavArgs {
                        url: url.get_untracked(),
                        user: user.get_untracked(),
                        password: password.get_untracked(),
                    };
                    ipc::call::<_, ()>("set_up_webdav", args).await.map(|()| true)
                }
            });
        });
    };
    let signs_in = move || busy.get() && chosen.get() == Some(SyncProvider::GoogleDrive);
    let cancel_sign_in = move || {
        if untrack(signs_in) {
            leptos::task::spawn_local(async move {
                if let Err(e) = ipc::call_noargs::<()>("cancel_google_drive_sign_in").await {
                    log::warn!("cancel_google_drive_sign_in failed: {e}");
                }
            });
        }
    };
    on_cleanup(cancel_sign_in);
    // A folder or server that is being tried is saved if it works, so it is waited for.
    let is_held = move || busy.get() && !signs_in();
    let back = move || {
        cancel_sign_in();
        error.set(None);
        chosen.set(None);
    };

    let heading = css! { margin: 0 0 20px 0; };
    let options = css! {
        display: flex;
        flex-direction: column;
        gap: 8px;
    };
    let option = css! {
        display: flex;
        align-items: center;
        gap: 16px;
        padding: 14px 16px;
        border: 1.5px solid var(--secondary-color);
        border-radius: 8px;
        background: none;
        color: inherit;
        font-family: inherit;
        text-align: left;
        cursor: pointer;
        transition: border-color 0.12s ease, background-color 0.12s ease;
        &:hover { border-color: rgba(58, 158, 95, 0.45); background-color: rgba(58, 158, 95, 0.04); }
        &:focus-visible { outline: 2px solid #3a9e5f; outline-offset: 2px; }
        &:disabled { opacity: 0.45; cursor: not-allowed; }
        & > svg { flex-shrink: 0; }
    };
    let names = css! {
        flex: 1;
        display: grid;
        gap: 3px;
    };
    let title = css! {
        font-size: 0.9rem;
        font-weight: 600;
    };
    let about = css! {
        font-size: 0.8rem;
        opacity: 0.7;
    };
    let text = css! {
        font-size: 0.88rem;
        margin: 0 0 14px 0;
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
    let problem = css! {
        font-size: 0.85rem;
        color: color-mix(in srgb, #c0392b 65%, var(--text-color));
        margin: 0;
    };
    let buttons = css! {
        display: flex;
        gap: 8px;
        margin-left: auto;
    };

    let choices = move || PROVIDERS.into_iter().map(|(provider, description)| {
        let is_missing = provider == SyncProvider::GoogleDrive && !has_google;
        let description = if is_missing {
            "This build of the launcher has no Google sign-in"
        } else if storages.with_value(|s| s.set_up.contains(&provider)) {
            "Already set up. Choose it to change it"
        } else {
            description
        };
        view! {
            <button type="button" class=option disabled=is_missing on:click=move |_| chosen.set(Some(provider))>
                <Icon icon=provider_icon(provider) size="26px" />
                <span class=names>
                    <span class=title>{provider_name(provider)}</span>
                    <span class=about>{description}</span>
                </span>
                <Icon icon=CARET_RIGHT size="16px" />
            </button>
        }
    }).collect_view();

    let is_unencrypted = Memo::new(move |_| url.with(|url| url.trim().to_ascii_lowercase().starts_with("http://")));
    let form = move |provider| match provider {
        SyncProvider::GoogleDrive => view! {
            <p class=text>
                "Your browser opens for the sign-in. Allow access to Google Drive when Google asks."
            </p>
            <p class=text>
                "The launcher uses a hidden part of your Drive and sees none of your own files. Your sign-in stays in this computer's credential store."
            </p>
            <Show when=signs_in>
                <p class=text role="status">"Waiting for the sign-in in your browser…"</p>
            </Show>
        }.into_any(),
        SyncProvider::Folder => view! {
            <Field
                label="Folder"
                hint="The launcher makes its own folder in it. Everyone who can open that can read and change your instances."
            >
                <PathInput
                    default_value=path.get_untracked()
                    placeholder=r"\\NAS\games"
                    on_change=Callback::new(move |new| path.set(new))
                />
            </Field>
        }.into_any(),
        SyncProvider::WebDav => view! {
            <Field label="Address" hint="Nextcloud shows it under Files → Files settings → WebDAV.">
                <TextInput
                    default_value=url.get_untracked()
                    placeholder="https://cloud.example.com/remote.php/dav/files/me"
                    on_change=Callback::new(move |new| url.set(new))
                />
            </Field>
            <Show when=move || is_unencrypted.get()>
                <p class=warning role="status">
                    <Icon icon=WARNING weight=IconWeight::Bold size="18px" />
                    "With http://, your password and your files are sent unencrypted. Others on the network can read them. Use https:// if the server offers it."
                </p>
            </Show>
            <Field label="User name" hint="">
                <TextInput default_value=user.get_untracked() on_change=Callback::new(move |new| user.set(new)) />
            </Field>
            <Field
                label="Password"
                hint="Kept in this computer's credential store. Use an app password if the server offers one."
            >
                <TextInput
                    default_value=password.get_untracked()
                    password=true
                    on_change=Callback::new(move |new| password.set(new))
                />
            </Field>
        }.into_any(),
    };

    view! {
        <ModalOverlay>
            <div
                role="dialog"
                aria-modal="true"
                aria-label="Set up a storage"
                on:keydown=move |ev| {
                    let in_field = event_target::<web_sys::Element>(&ev).tag_name() == "INPUT";
                    if ev.key() == "Enter" && in_field {
                        connect();
                    } else if ev.key() == "Escape" && !untrack(is_held) {
                        on_close.run(());
                    }
                }
            >
                <ModalBox>
                    <ModalBody>
                        <h2 class=heading>{move || chosen.get().map_or("Set up a storage", provider_name)}</h2>
                        {move || match chosen.get() {
                            None => view! { <div class=options>{choices()}</div> }.into_any(),
                            Some(provider) => form(provider),
                        }}
                        {move || error.get().map(|e| view! { <p class=problem role="alert">{e}</p> })}
                    </ModalBody>
                    <ModalFooter>
                        <Show when=move || chosen.get().is_some()>
                            <Button
                                variant=ButtonVariant::Secondary
                                disabled=Signal::derive(is_held)
                                on_click=Callback::new(move |_| back())
                            >
                                "Back"
                            </Button>
                        </Show>
                        <div class=buttons>
                            <Button
                                variant=ButtonVariant::Secondary
                                disabled=Signal::derive(is_held)
                                on_click=Callback::new(move |_| on_close.run(()))
                            >
                                "Cancel"
                            </Button>
                            <Show when=move || chosen.get().is_some()>
                                <Button
                                    variant=ButtonVariant::Primary
                                    disabled=Signal::derive(move || busy.get() || !is_ready())
                                    on_click=Callback::new(move |_| connect())
                                >
                                    {move || match chosen.get() {
                                        Some(SyncProvider::GoogleDrive) => "Sign in with Google",
                                        _ if busy.get() => "Connecting…",
                                        _ => "Connect",
                                    }}
                                </Button>
                            </Show>
                        </div>
                    </ModalFooter>
                </ModalBox>
            </div>
        </ModalOverlay>
    }
}

/// An input with its name above and what to know about it below.
#[component]
fn Field(label: &'static str, hint: &'static str, children: Children) -> impl IntoView {
    let field = css! {
        display: block;
        margin-bottom: 18px;
    };
    let name = css! {
        display: block;
        font-size: 0.84rem;
        font-weight: 600;
        margin-bottom: 6px;
    };
    let below = css! {
        display: block;
        font-size: 0.78rem;
        opacity: 0.7;
        margin-top: 6px;
    };
    view! {
        <label class=field>
            <span class=name>{label}</span>
            {children()}
            {(!hint.is_empty()).then(|| view! { <span class=below>{hint}</span> })}
        </label>
    }
}
