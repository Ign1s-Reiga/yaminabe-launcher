use crate::components::card::instance_card::Art;
use crate::components::ui::*;
use crate::ipc;
use bamboo_css_macro::css;
use leptos::prelude::*;
use leptos::{IntoView, component, view};
use phosphor_leptos::WARNING;
use serde::Serialize;
use yaminabe_launcher_shared::datamodels::InstanceMeta;

#[derive(Serialize)]
struct IdArgs {
    id: String,
}

/// An instance's icon as its card shows it, with a button to choose another picture.
#[component]
pub fn InstanceIconPicker(instance: InstanceMeta) -> impl IntoView {
    let toasts = use_context::<Toasts>().expect("toasts context");
    let id = StoredValue::new(instance.id.clone());
    let icon: RwSignal<Option<String>> = RwSignal::new(None);
    let busy = RwSignal::new(false);
    leptos::task::spawn_local(async move {
        if let Ok(kept) = ipc::call::<_, Option<String>>("get_instance_icon", IdArgs { id: id.get_value() }).await {
            icon.try_set(kept);
        }
    });
    let choose = move |_| {
        busy.set(true);
        leptos::task::spawn_local(async move {
            match ipc::call::<_, Option<String>>("pick_instance_icon", IdArgs { id: id.get_value() }).await {
                Ok(Some(chosen)) => { icon.try_set(Some(chosen)); }
                Ok(None) => {}
                Err(e) => toasts.push(WARNING, "The icon was not changed".to_string(), vec![e]),
            }
            busy.try_set(false);
        });
    };
    let row = css! {
        display: flex;
        align-items: center;
        gap: 18px;
    };
    let frame = css! {
        flex-shrink: 0;
        width: 112px;
        height: 112px;
        border-radius: 12px;
        overflow: hidden;
    };
    let hint = css! {
        margin: 8px 0 0 0;
        font-size: 0.8rem;
        opacity: 0.7;
    };
    view! {
        <div class=row>
            <div class=frame><Art instance=instance icon=icon.into() /></div>
            <div>
                <Button variant=ButtonVariant::Secondary disabled=busy on_click=Callback::new(choose)>"Choose a Picture"</Button>
                <p class=hint>"PNG, JPEG, WebP or GIF, up to 8 MB. A square one fits best."</p>
            </div>
        </div>
    }
}
