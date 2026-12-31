use bamboo_css_macro::css;
use leptos::prelude::*;
use leptos::{component, view, IntoView};
use phosphor_leptos::TRASH;
use serde::Serialize;

use crate::components::ui::*;
use crate::ipc;

#[derive(Serialize)]
struct DeleteArgs {
    id: String,
}

/// Deletes an instance's copy in Google Drive, once the user has confirmed it.
#[component]
pub fn DeleteCloudCopy(
    id: String,
    /// What the button says, or its tooltip with `icon_only`.
    #[prop(into)] label: String,
    #[prop(optional)] icon_only: bool,
    /// What the dialog asks and warns of.
    question: String,
    #[prop(into)] disabled: Signal<bool>,
    on_deleted: Callback<()>,
) -> impl IntoView {
    let (open, deleting) = (RwSignal::new(false), RwSignal::new(false));
    let error: RwSignal<Option<String>> = RwSignal::new(None);
    let (id, question) = (StoredValue::new(id), StoredValue::new(question));
    // The page may be left meanwhile, hence the `try_set`s.
    let delete = Callback::new(move |_| {
        error.set(None);
        deleting.set(true);
        let args = DeleteArgs { id: id.get_value() };
        leptos::task::spawn_local(async move {
            let deleted = ipc::call::<_, ()>("delete_cloud_instance", args).await;
            deleting.try_set(false);
            match deleted {
                Ok(()) => {
                    // `Some` if the page was left, and nothing is to be reloaded.
                    if open.try_set(false).is_none() {
                        on_deleted.run(());
                    }
                }
                Err(e) => { error.try_set(Some(e)); }
            }
        });
    });

    let ask = Callback::new(move |_| {
        error.set(None);
        open.set(true);
    });
    let button = if icon_only {
        view! { <IconButton variant=ButtonVariant::Danger icon=TRASH label=label disabled=disabled on_click=ask /> }.into_any()
    } else {
        view! { <Button variant=ButtonVariant::Danger disabled=disabled on_click=ask>{label}</Button> }.into_any()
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
        overflow-wrap: anywhere;
    };
    let problem = css! {
        margin: 12px 0 0 0;
        color: #c0392b;
        font-size: 0.85rem;
    };

    view! {
        {button}
        <Show when=move || open.get()>
            <DialogOverlay>
                <DialogBox>
                    <div role="alertdialog" aria-label="Delete from Google Drive">
                        <p class=title>"Delete from Google Drive"</p>
                        <p class=text>{question.get_value()}</p>
                        {move || error.get().map(|e| view! { <p class=problem role="alert">{e}</p> })}
                    </div>
                    <DialogFooter>
                        <Button
                            variant=ButtonVariant::Secondary
                            disabled=deleting
                            on_click=Callback::new(move |_| open.set(false))
                        >
                            "Cancel"
                        </Button>
                        <Button variant=ButtonVariant::Danger disabled=deleting on_click=delete>
                            {move || if deleting.get() { "Deleting…" } else { "Delete" }}
                        </Button>
                    </DialogFooter>
                </DialogBox>
            </DialogOverlay>
        </Show>
    }
}
