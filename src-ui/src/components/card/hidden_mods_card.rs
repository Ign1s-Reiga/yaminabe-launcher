use crate::components::ui::{Button, ButtonVariant, Toasts};
use crate::ipc;
use bamboo_css_macro::css;
use leptos::prelude::*;
use leptos::{IntoView, component, view};
use phosphor_leptos::WARNING;
use serde::Serialize;

#[derive(Serialize)]
struct RevealArgs {
    id: String,
}

/// Stands in for the mod list of a yaminabe until the user wants to see it.
#[component]
pub fn HiddenModsCard(instance_id: String, on_reveal: Callback<()>) -> impl IntoView {
    let toasts = use_context::<Toasts>().expect("toasts context");
    let reveal = move |_| {
        let id = instance_id.clone();
        leptos::task::spawn_local(async move {
            match ipc::call::<_, ()>("reveal_mods", RevealArgs { id }).await {
                Ok(()) => on_reveal.run(()),
                Err(e) => toasts.push(WARNING, "The mods stay hidden".to_string(), vec![e]),
            }
        });
    };
    let text = css! {
        margin: 0 0 14px 0;
        line-height: 1.6;
    };

    view! {
        <p class=text>
            "The mods of this yaminabe are a secret. They show here if the game crashes or cannot start."
        </p>
        <Button variant=ButtonVariant::Secondary on_click=Callback::new(reveal)>"Show the mods"</Button>
    }
}
