use bamboo_css_macro::css;
use leptos::prelude::*;
use leptos::{component, view, IntoView};
use serde::Serialize;
use yaminabe_launcher_shared::datamodels::PackBackupInfo;

use crate::components::activity_dock::ago;
use crate::components::settings::SettingsSection;
use crate::components::ui::*;
use crate::ipc;

#[derive(Serialize)]
struct InstanceArgs {
    id: String,
}

/// Puts back the settings that the modpack's last upgrade replaced, or the pack's
/// again. Shows nothing without any.
#[component]
pub fn PackBackupSection(instance_id: String) -> impl IntoView {
    let id = StoredValue::new(instance_id);
    let backup: RwSignal<Option<PackBackupInfo>> = RwSignal::new(None);
    let error: RwSignal<Option<String>> = RwSignal::new(None);
    let busy = RwSignal::new(false);

    // An answer can arrive after the page was left, hence the `try_set`s.
    let load = move || async move {
        let Some(id) = id.try_get_value() else { return };
        match ipc::call::<_, Option<PackBackupInfo>>("get_pack_backup", InstanceArgs { id }).await {
            Ok(found) => { backup.try_set(found); }
            Err(e) => { error.try_set(Some(e)); }
        }
    };
    leptos::task::spawn_local(load());
    let swap = move |_| {
        error.set(None);
        busy.set(true);
        let args = InstanceArgs { id: id.get_value() };
        leptos::task::spawn_local(async move {
            if let Err(e) = ipc::call::<_, ()>("swap_pack_backup", args).await {
                error.try_set(Some(e));
            }
            load().await;
            busy.try_set(false);
        });
    };

    let text = css! {
        font-size: 0.88rem;
        margin: 0 0 14px 0;
    };
    let problem = css! {
        font-size: 0.85rem;
        color: #c0392b;
        margin: 0 0 14px 0;
    };
    let file_list = css! {
        font-size: 0.8rem;
        margin: 0 0 16px 0;
        & summary { cursor: pointer; }
        & ul {
            max-height: 200px;
            overflow-y: auto;
            margin: 8px 0 0 0;
        }
    };

    let shown = move || backup.get().map(|PackBackupInfo { saved_at, restored, files }| {
        let (about, label) = if restored {
            ("Your own settings from before the modpack's last upgrade are back in place. The pack's are saved.", "Use the pack's settings")
        } else {
            ("The modpack's last upgrade replaced settings that differed from its own. Yours are saved until another upgrade replaces some.", "Restore my settings")
        };
        view! {
            <p class=text>{about} " Upgraded " {ago(saved_at)} "."</p>
            <details class=file_list>
                <summary>{format!("Files: {}", files.len())}</summary>
                <ul>{files.into_iter().map(|file| view! { <li>{file}</li> }).collect_view()}</ul>
            </details>
            <Button variant=ButtonVariant::Secondary disabled=busy on_click=Callback::new(swap)>
                {label}
            </Button>
        }
    });

    view! {
        <Show when=move || backup.with(Option::is_some) || error.with(Option::is_some)>
            <SettingsSection id="modpack-settings" heading="Modpack Settings">
                {move || error.get().map(|e| view! { <p class=problem role="alert">{e}</p> })}
                {shown}
            </SettingsSection>
        </Show>
    }
}
