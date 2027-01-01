use bamboo_css_macro::css;
use leptos::prelude::*;
use leptos::{component, view, IntoView};
use leptos_router::hooks::use_navigate;

use crate::components::ui::{Button, ButtonVariant};
use crate::pages::scroll_to_top;

/// Compiled in, so that it can be read offline and fits this version.
const POLICY: &str = include_str!("../../../PRIVACY.md");

/// The privacy policy. Of Markdown only headings, paragraphs and lists are known.
#[component]
pub fn PrivacyPage() -> impl IntoView {
    scroll_to_top();
    let navigate = use_navigate();
    let page = css! {
        max-width: 72ch;
        & h2 { font-size: 1.35rem; margin: 36px 0 10px 0; }
        & p { margin: 0 0 12px 0; }
        & ul { margin: 0 0 12px 0; padding-left: 22px; }
        & li { line-height: 1.6; margin-bottom: 6px; }
    };
    let blocks = POLICY.replace("\r\n", "\n");
    let content = blocks.split("\n\n").map(|block| {
        if let Some(title) = block.strip_prefix("# ") {
            return view! { <h1>{format!("# {title}")}</h1> }.into_any();
        }
        if let Some(heading) = block.strip_prefix("## ") {
            return view! { <h2>{heading.to_string()}</h2> }.into_any();
        }
        match block.strip_prefix("- ") {
            Some(list) => {
                let items = list.split("\n- ").map(|item| view! { <li>{item.to_string()}</li> }).collect_view();
                view! { <ul>{items}</ul> }.into_any()
            }
            None => view! { <p>{block.to_string()}</p> }.into_any(),
        }
    }).collect_view();

    view! {
        <Button
            variant=ButtonVariant::Text
            style="margin-bottom: 24px;"
            on_click=Callback::new(move |_| navigate("/settings", Default::default()))
        >
            "← Back to Settings"
        </Button>
        <div class=page>{content}</div>
    }
}
