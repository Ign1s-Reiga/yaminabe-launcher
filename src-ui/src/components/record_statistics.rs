use bamboo_css_macro::css;
use leptos::prelude::*;
use leptos::{component, view, IntoView};
use leptos_router::hooks::use_navigate;
use serde::Serialize;

use crate::components::settings::SettingsProp;
use crate::components::ui::{Button, ButtonVariant, Switch};
use crate::ipc;

#[derive(Serialize)]
struct RecordArgs {
    on: bool,
}

/// Whether each game is recorded, and the way to the Statistics page while it is. `saved`
/// is what the settings hold. A change is saved at once.
#[component]
pub fn RecordStatistics(saved: bool) -> impl IntoView {
    let navigate = StoredValue::new(use_navigate());
    let on = RwSignal::new(saved);
    let busy = RwSignal::new(false);
    let error: RwSignal<Option<String>> = RwSignal::new(None);
    let save = Callback::new(move |chosen: bool| {
        error.set(None);
        busy.set(true);
        leptos::task::spawn_local(async move {
            match ipc::call::<_, ()>("set_record_statistics", RecordArgs { on: chosen }).await {
                Ok(()) => { on.try_set(chosen); }
                Err(e) => { error.try_set(Some(e)); }
            }
            busy.try_set(false);
        });
    });
    let control = css! {
        display: flex;
        align-items: center;
        gap: 16px;
        min-height: 40px;
        font-size: 0.88rem;
    };
    let problem = css! {
        font-size: 0.85rem;
        color: #c0392b;
    };

    view! {
        <SettingsProp
            label="Record statistics"
            hint="Which instance you play, when, and for how long. Kept only on this computer, and saved at once. An instance's total play time is always counted. Switching this off keeps what was recorded."
        >
            <div class=control>
                <Switch checked=on disabled=busy on_change=save label="Record statistics" />
                <span>{move || if on.get() { "On" } else { "Off" }}</span>
                <Show when=move || on.get()>
                    <Button
                        variant=ButtonVariant::Secondary
                        on_click=Callback::new(move |_| {
                            navigate.with_value(|nav| nav("/settings/statistics", Default::default()));
                        })
                    >
                        "Open Statistics"
                    </Button>
                </Show>
            </div>
            {move || error.get().map(|e| view! { <p class=problem>{e}</p> })}
        </SettingsProp>
    }
}
