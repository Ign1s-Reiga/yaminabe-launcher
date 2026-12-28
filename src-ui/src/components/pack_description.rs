use bamboo_css_macro::css;
use leptos::prelude::*;
use leptos::{component, view, web_sys, IntoView};
use serde::Serialize;
use wasm_bindgen::JsCast;

use crate::ipc;

#[derive(Serialize)]
struct UrlArgs {
    url: String,
}

/// What the page of an instance's modpack says on its site. `page` is HTML that the
/// backend has made safe. Its links open in the browser.
#[component]
pub fn PackDescription(page: LocalResource<Result<String, String>>) -> impl IntoView {
    let open_link = move |ev: web_sys::MouseEvent| {
        let element = ev.target().and_then(|target| target.dyn_into::<web_sys::Element>().ok());
        let Some(link) = element.and_then(|element| element.closest("a").ok().flatten()) else { return };
        // Never here, where it would replace the launcher.
        ev.prevent_default();
        let Some(url) = link.get_attribute("href") else { return };
        leptos::task::spawn_local(async move {
            if let Err(e) = ipc::call::<_, ()>("plugin:opener|open_url", UrlArgs { url }).await {
                log::warn!("cannot open a link of the modpack's page: {e}");
            }
        });
    };
    let content = css! {
        max-width: 860px;
        line-height: 1.7;
        overflow-wrap: anywhere;
        & h1 { font-size: 1.6rem; margin: 24px 0 10px 0; }
        & h2 { font-size: 1.35rem; margin: 22px 0 8px 0; }
        & h3, & h4, & h5, & h6 { font-size: 1.1rem; margin: 18px 0 6px 0; }
        & p { margin: 0 0 12px 0; }
        & a { color: #3a9e5f; }
        & img { max-width: 100%; height: auto; }
        & table { border-collapse: collapse; margin-bottom: 12px; }
        & th, & td { border: 1px solid var(--tertiary-color); padding: 6px 10px; }
        & pre { overflow-x: auto; padding: 12px; background-color: var(--primary-color); border-radius: 8px; }
    };
    let hint = css! {
        opacity: 0.55;
        font-size: 0.85rem;
    };
    move || match page.get() {
        None => view! { <p class=hint>"Loading the modpack's page…"</p> }.into_any(),
        Some(Ok(page)) => view! { <div class=content inner_html=page on:click=open_link></div> }.into_any(),
        Some(Err(e)) => view! { <p class=hint>{format!("The modpack's page could not be loaded. {e}")}</p> }.into_any(),
    }
}
