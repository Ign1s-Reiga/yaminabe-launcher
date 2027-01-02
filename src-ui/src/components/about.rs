use bamboo_css_macro::css;
use leptos::prelude::*;
use leptos::{component, view, IntoView};
use leptos_router::hooks::use_navigate;
use phosphor_leptos::{FILE_TEXT, GITHUB_LOGO, WARNING};

use crate::components::settings::SettingsProp;
use crate::components::ui::{Button, ButtonVariant, Toasts};
use crate::ipc;

const REPOSITORY: &str = "https://github.com/Ign1s-Reiga/yaminabe-launcher";

/// The privacy policy, and which software this is.
#[component]
pub fn AboutProps() -> impl IntoView {
    let navigate = use_navigate();
    let toasts = use_context::<Toasts>().expect("toasts context");
    let open = move |path: &'static str| Callback::new(move |_| {
        leptos::task::spawn_local(async move {
            if let Err(e) = ipc::open_url(format!("{REPOSITORY}{path}")).await {
                toasts.push(WARNING, "The page could not be opened".to_string(), vec![e]);
            }
        });
    });
    let version = css! {
        font-size: 0.9rem;
        padding-top: 9px;
        margin-bottom: 12px;
    };
    let links = css! {
        display: flex;
        flex-wrap: wrap;
        gap: 8px;
    };

    view! {
        <SettingsProp
            label="Privacy Policy"
            hint="What the launcher keeps on your computer, and what it sends to which services."
        >
            <Button
                variant=ButtonVariant::Secondary
                icon=FILE_TEXT
                on_click=Callback::new(move |_| navigate("/settings/privacy", Default::default()))
            >
                "Read the Privacy Policy"
            </Button>
        </SettingsProp>
        <SettingsProp
            label="About this software"
            hint="Free, open-source software under the MIT License. Copyright (c) 2026 Ign1s-Reiga. Not an official Minecraft product, and not approved by or associated with Mojang or Microsoft."
        >
            <p class=version>{format!("Yaminabe Launcher {}", env!("CARGO_PKG_VERSION"))}</p>
            <div class=links>
                <Button variant=ButtonVariant::Secondary icon=GITHUB_LOGO on_click=open("")>"Source code"</Button>
                <Button variant=ButtonVariant::Secondary on_click=open("/blob/main/LICENSE")>"License"</Button>
                <Button variant=ButtonVariant::Secondary icon=GITHUB_LOGO on_click=open("/issues")>"Report a problem"</Button>
            </div>
        </SettingsProp>
    }
}
