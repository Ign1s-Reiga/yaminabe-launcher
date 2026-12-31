use bamboo_css_macro::css;
use leptos::prelude::*;
use leptos::{component, view, IntoView};
use phosphor_leptos::{Icon, CLOUD, CLOUD_ARROW_DOWN};
use serde::Serialize;
use yaminabe_launcher_shared::datamodels::{CloudInstance, CloudLibrary};

use crate::components::activity_dock::{ago, InstallJob};
use crate::components::delete_cloud_copy::DeleteCloudCopy;
use crate::components::ui::*;
use crate::ipc;

#[derive(Serialize)]
struct DownloadArgs {
    instance: CloudInstance,
}

/// What the user's Google Drive holds, as the Library last heard.
#[derive(Clone, Copy)]
pub struct CloudShelf {
    library: RwSignal<CloudLibrary>,
    error: RwSignal<Option<String>>,
    /// Whether an answer has come at all.
    checked: RwSignal<bool>,
    /// Raised to ask Google again.
    attempt: RwSignal<u32>,
}

impl CloudShelf {
    /// Ask now, and again whenever the local instances are reloaded.
    pub fn load(refresh: RwSignal<u32>) -> Self {
        let shelf = CloudShelf {
            library: RwSignal::new(CloudLibrary::default()),
            error: RwSignal::new(None),
            checked: RwSignal::new(false),
            attempt: RwSignal::new(0),
        };
        Effect::new(move |_| {
            let asked = (refresh.get(), shelf.attempt.get());
            leptos::task::spawn_local(async move {
                let answer = ipc::call_noargs::<CloudLibrary>("get_cloud_library").await;
                // The page was left, or a later request has begun and only its
                // answer counts.
                let now = shelf.attempt.try_get_untracked().map(|attempt| (refresh.get_untracked(), attempt));
                if now != Some(asked) {
                    return;
                }
                shelf.checked.set(true);
                match answer {
                    Ok(library) => {
                        shelf.library.set(library);
                        shelf.error.set(None);
                    }
                    // What was known stays.
                    Err(e) => shelf.error.set(Some(e)),
                }
            });
        });
        shelf
    }

    /// Whether Google Drive has a newer version of a local instance, or `None`
    /// if it is not synced.
    pub fn newer(self, id: String) -> Signal<Option<bool>> {
        Signal::derive(move || self.library.with(|l| l.synced.iter().find(|s| s.id == id).map(|s| s.newer)))
    }
}

/// The instances that are only in Google Drive, each with a button that starts its
/// sync here.
#[component]
pub fn CloudInstances(shelf: CloudShelf) -> impl IntoView {
    let jobs = use_context::<RwSignal<Vec<InstallJob>>>().expect("install jobs context");

    let status_area = css! {
        display: flex;
        flex-direction: column;
        align-items: center;
        justify-content: center;
        padding: 80px 0;
        gap: 10px;
        opacity: 0.5;
        font-size: 0.9rem;
        text-align: center;
    };
    let rows = css! {
        display: flex;
        flex-direction: column;
        gap: 10px;
    };
    let row = css! {
        display: flex;
        align-items: center;
        gap: 16px;
        padding: 14px 16px;
        border-radius: 12px;
        background-color: var(--secondary-color);
    };
    let text = css! {
        flex: 1;
        min-width: 0;
    };
    let name_style = css! {
        font-weight: 700;
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    };
    let details = css! {
        font-size: 0.8rem;
        opacity: 0.7;
        margin-top: 4px;
    };
    let problem = css! {
        display: flex;
        align-items: center;
        gap: 12px;
        margin-bottom: 16px;
        font-size: 0.85rem;
        overflow-wrap: anywhere;
    };

    let instance_row = move |instance: CloudInstance| {
        let id = instance.id.clone();
        // Set at once, as the first progress takes a moment.
        let started = RwSignal::new(false);
        let downloading = Signal::derive(move || {
            started.get() || jobs.with(|jobs| jobs.iter().any(|j| j.id == id && !j.done && j.error.is_none()))
        });
        let label = format!("Sync {}", instance.name);
        let name = instance.name.clone();
        let delete_label = format!("Delete {name} from Google Drive");
        let own_id = instance.id.clone();
        let question = format!(
            "Delete \"{name}\" from Google Drive? It is not on this computer. This cannot be undone, and its \
             worlds are gone unless another computer has them. Computers that have it keep it, but stop syncing it."
        );
        let about = format!(
            "MC {} · {} · from {}, {}",
            instance.game_version, instance.mod_loader, instance.synced_by, ago(instance.synced_at)
        );
        let download = Callback::new(move |_| {
            started.set(true);
            let args = DownloadArgs { instance: instance.clone() };
            leptos::task::spawn_local(async move {
                // The activity dock shows a failure, and a success reloads the library.
                if let Err(e) = ipc::call::<_, ()>("download_cloud_instance", args).await {
                    log::warn!("download_cloud_instance failed: {e}");
                }
                started.try_set(false);
            });
        });
        view! {
            <div class=row>
                <div class=text>
                    <div class=name_style>{name}</div>
                    <div class=details>{about}</div>
                </div>
                <IconButton
                    variant=ButtonVariant::Primary
                    icon=CLOUD_ARROW_DOWN
                    label=label
                    disabled=downloading
                    on_click=download
                />
                <DeleteCloudCopy
                    id=own_id
                    label=delete_label
                    icon_only=true
                    question=question
                    disabled=downloading
                    on_deleted=Callback::new(move |()| shelf.attempt.update(|n| *n += 1))
                />
            </div>
        }
    };

    view! {
        {move || shelf.error.get().map(|e| view! {
            <div class=problem role="status">
                <span>{format!("Google Drive could not be checked. {e}")}</span>
                <Button
                    variant=ButtonVariant::Secondary
                    on_click=Callback::new(move |_| shelf.attempt.update(|n| *n += 1))
                >
                    "Try again"
                </Button>
            </div>
        })}
        <Show
            when=move || shelf.library.with(|l| !l.available.is_empty())
            fallback=move || view! {
                <Show when=move || shelf.error.with(Option::is_none)>
                    <div class=status_area role="status">
                        <Icon icon=CLOUD size="40px" />
                        {move || if shelf.checked.get() {
                            "Nothing to sync. Instances in your Google Drive that are not on this computer \
                             show up here once you are signed in under Settings → Cloud Sync."
                        } else {
                            "Checking Google Drive…"
                        }}
                    </div>
                </Show>
            }
        >
            <div class=rows>
                <For
                    each=move || shelf.library.with(|l| l.available.clone())
                    key=|i| (i.id.clone(), i.revision)
                    children=instance_row
                />
            </div>
        </Show>
    }
}
