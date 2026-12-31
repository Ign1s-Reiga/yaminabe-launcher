use crate::components::card::link_notice_card::LinkNoticeCard;
use crate::components::project_search::ProjectSearch;
use crate::components::ui::*;
use crate::curseforge::{
    call_download_mods, call_list_mods, call_list_project_files, call_toggle_mod_state,
};
use bamboo_css_macro::css;
use leptos::control_flow::Show;
use leptos::prelude::*;
use leptos::{IntoView, component, view, web_sys};
use phosphor_leptos::{EYE_SLASH, Icon, IconWeight, WARNING};
use std::collections::HashSet;
use wasm_bindgen::JsCast;
use yaminabe_launcher_shared::datamodels::{
    ModListEntry, ModLoader, ModProjectInfo, ModState, ProjectFileInfo, ProjectFileTarget, ProjectId,
};

/// Human-readable file size.
/// Mods tab body for a non-Vanilla instance: lists the files in `mods/` (so
/// hand-dropped jars also show). Manual instances can add/remove mods; managed
/// modpack instances render the same list read-only.
#[component]
pub fn ModManager(
    instance_id: String,
    game_version: String,
    mod_loader: ModLoader,
    #[prop(optional)] read_only: bool,
    /// The files of mods to keep secret until the user asks for one, or for all with `None`.
    #[prop(optional, into)] hidden: Signal<Vec<String>>,
    #[prop(optional)] on_reveal: Option<Callback<Option<String>>>,
) -> impl IntoView {
    let instance_id = StoredValue::new(instance_id);
    let game_version = StoredValue::new(game_version);
    let mod_loader = StoredValue::new(mod_loader);
    let refresh: RwSignal<u32> = RwSignal::new(0);
    let show_add: RwSignal<bool> = RwSignal::new(false);
    let toasts = use_context::<Toasts>().expect("toasts");

    let mods = LocalResource::new(move || {
        refresh.track();
        let id = instance_id.get_value();
        async move { call_list_mods(id).await }
    });

    // Mods whose automatic download failed — surfaced by the link card so the
    // user can supply the jars from disk. Independent of `read_only`: managed
    // instances can still have failures to repair.
    let failed_mods: Signal<Vec<ModListEntry>> = Signal::derive(move || {
        mods.get()
            .and_then(Result::ok)
            .map(|list| {
                list.into_iter()
                    .filter(|m| m.state == ModState::DownloadFailed)
                    .collect()
            })
            .unwrap_or_default()
    });

    let header = css! {
        display: flex;
        align-items: center;
        justify-content: space-between;
        gap: 16px;
        margin-bottom: 16px;
    };
    let list = css! {
        display: flex;
        flex-direction: column;
        gap: 8px;
    };
    let list_read_only = css! {
        display: flex;
        flex-direction: column;
        gap: 8px;
        opacity: 0.45;
        pointer-events: none;
        user-select: none;
    };
    let hint = css! {
        font-size: 0.85rem;
        opacity: 0.6;
    };
    // Grid, not flex: the icon cell is empty for hand-added mods, and fixed
    // columns keep every row's name, size and switch on the same vertical lines.
    let row = css! {
        display: grid;
        grid-template-columns: 28px 1fr auto auto;
        align-items: center;
        gap: 12px;
        padding: 10px 14px;
        border: 1px solid var(--secondary-color);
        border-radius: 8px;
    };
    let mod_icon = css! {
        display: flex;
        align-items: center;
        justify-content: center;
        width: 28px;
        height: 28px;
        // Child combinator, not a descendant space: the CSS collector minifies
        // `& img` down to `&img`, a compound selector that matches nothing, so
        // the image would render unconstrained at its natural size.
        & > img {
            width: 100%;
            height: 100%;
            object-fit: contain;
            border-radius: 4px;
        }
    };
    let mod_name = css! {
        min-width: 0;
        font-size: 0.9rem;
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    };
    let mod_size = css! {
        font-size: 0.78rem;
        opacity: 0.5;
        flex-shrink: 0;
    };
    let empty = css! {
        opacity: 0.45;
        font-size: 0.9rem;
    };

    let on_toggle = move |file_name: String| {
        let id = instance_id.get_value();
        leptos::task::spawn_local(async move {
            match call_toggle_mod_state(id, file_name).await {
                Ok(()) => refresh.update(|n| *n += 1),
                Err(e) => toasts.push(WARNING, "The mod could not be changed".to_string(), vec![e]),
            }
        });
    };

    view! {
        <LinkNoticeCard
            instance_id=instance_id.get_value()
            failed=failed_mods
            on_linked=Callback::new(move |_: ()| refresh.update(|n| *n += 1))
        />

        <div class=header>
            <span class=hint>
                {move || if read_only {
                    "Mods installed by this modpack."
                } else if !hidden.with(Vec::is_empty) {
                    "Click a hidden mod to see what it is."
                } else {
                    "Add mods, or enable and disable them."
                }}
            </span>
            <Show when=move || !hidden.with(Vec::is_empty)>
                <Button
                    variant=ButtonVariant::Secondary
                    style="margin-left: auto;"
                    on_click=Callback::new(move |_| if let Some(reveal) = on_reveal { reveal.run(None) })
                >
                    "Show All"
                </Button>
            </Show>
            {(!read_only).then(move || view! {
                <Button variant=ButtonVariant::Primary on_click=Callback::new(move |_| show_add.set(true))>
                    "Add mod"
                </Button>
            })}
        </div>

        <div class=if read_only { list_read_only } else { list }>
            {move || match mods.get() {
                None => view! { <p class=empty>"Loading…"</p> }.into_any(),
                Some(Err(e)) => view! { <p class=empty>{format!("The mods could not be loaded. {e}")}</p> }.into_any(),
                Some(Ok(list)) if list.is_empty() => view! { <p class=empty>"No mods installed."</p> }.into_any(),
                Some(Ok(list)) => list.into_iter().enumerate().map(|(i, m)| {
                    let file = m.file_name.clone();
                    let is_secret = Memo::new(move |_| hidden.with(|hidden| hidden.contains(&file)));
                    move || {
                        if is_secret.get() {
                            let file = m.file_name.clone();
                            let show = Callback::new(move |()| if let Some(reveal) = on_reveal { reveal.run(Some(file.clone())) });
                            return view! { <SecretMod place=i on_show=show /> }.into_any();
                        }
                        let name = m.display_name().to_string();
                        let switch_label = name.clone();
                        let icon = m.icon_url.clone();
                        let file_for_toggle = m.file_name.clone();
                        let state = m.state;
                        let name_style = if state == ModState::Enabled { "" } else { "opacity: 0.5;" };
                        view! {
                            <div class=row>
                                <span class=mod_icon>
                                    {icon.map(|url| view! { <img src=url alt="" /> })}
                                </span>
                                <span class=mod_name style=name_style>{name}</span>
                                <span class=mod_size>{format_size(m.size)}</span>
                                {(!read_only).then(move || match state {
                                    ModState::DownloadFailed => view! {
                                        <span class=mod_size style="color: #d4a017;">"Download failed"</span>
                                    }.into_any(),
                                    _ => view! {
                                        <Switch
                                            checked=Signal::derive(move || state == ModState::Enabled)
                                            on_change=Callback::new(move |_| on_toggle(file_for_toggle.clone()))
                                            label=switch_label
                                        />
                                    }.into_any(),
                                })}
                            </div>
                        }.into_any()
                    }
                }).collect_view().into_any(),
            }}
        </div>

        <Show when=move || !read_only && show_add.get()>
            <AddModModal
                instance_id=instance_id.get_value()
                game_version=game_version.get_value()
                mod_loader=mod_loader.get_value()
                on_installed=Callback::new(move |_: ()| refresh.update(|n| *n += 1))
                on_close=Callback::new(move |_: ()| show_add.set(false))
            />
        </Show>
    }
}

/// A mod of the list that is still a secret, until it is clicked. Nothing here tells of
/// it: also the bars' widths only go by its `place` in the list.
#[component]
fn SecretMod(place: usize, on_show: Callback<()>) -> impl IntoView {
    let row = css! {
        position: relative;
        display: grid;
        grid-template-columns: 28px 1fr auto;
        align-items: center;
        gap: 12px;
        box-sizing: border-box;
        width: 100%;
        min-height: 50px;
        padding: 10px 14px;
        border: 1px solid var(--secondary-color);
        border-radius: 8px;
        background: none;
        color: inherit;
        font: inherit;
        overflow: hidden;
        cursor: pointer;
    };
    let ink = css! {
        display: block;
        height: 16px;
        border-radius: 5px;
        background-color: black;
    };
    let veil = css! {
        position: absolute;
        inset: 0;
        display: grid;
        place-items: center;
        background-color: rgb(128 132 138 / 0.22);
        transition: background-color 0.15s ease;
        button:is(:hover, :focus-visible) > & { background-color: rgb(128 132 138 / 0.1); }
    };
    let name = format!("width: {}px;", 110 + place * 67 % 130);
    view! {
        <button type="button" class=row title="Show this mod" aria-label="Show this mod" on:click=move |_| on_show.run(())>
            <span class=ink style="width: 28px; height: 28px;"></span>
            <span class=ink style=name></span>
            <span class=ink style="width: 52px;"></span>
            <span class=veil><Icon icon=EYE_SLASH size="22px" weight=IconWeight::Bold /></span>
        </button>
    }
}

/// What the add-mod dialog shows for the picked mod's versions.
#[derive(Clone, PartialEq)]
enum VersionPanel {
    Loading,
    /// The first page failed, so there is nothing to list beside the error.
    Failed(String),
    Empty,
    List,
}

#[component]
fn AddModModal(
    instance_id: String,
    game_version: String,
    mod_loader: ModLoader,
    on_installed: Callback<()>,
    on_close: Callback<()>,
) -> impl IntoView {
    let instance_id = StoredValue::new(instance_id);
    let game_version = StoredValue::new(game_version);
    let mod_loader = StoredValue::new(mod_loader);

    let selected_project: RwSignal<Option<ModProjectInfo>> = RwSignal::new(None);
    let versions: RwSignal<Vec<ProjectFileInfo>> = RwSignal::new(vec![]);
    let versions_loading: RwSignal<bool> = RwSignal::new(false);
    let versions_error: RwSignal<Option<String>> = RwSignal::new(None);
    let versions_done: RwSignal<bool> = RwSignal::new(false);
    let selected_file_id: RwSignal<String> = RwSignal::new(String::new());
    let installing: RwSignal<HashSet<ProjectId>> = RwSignal::new(HashSet::new());
    let installed: RwSignal<HashSet<ProjectId>> = RwSignal::new(HashSet::new());

    // Numbers each mod whose versions are opened, so versions asked for by an
    // earlier one are dropped when they arrive instead of filling this one's list.
    let opening = StoredValue::new(0u32);

    // Forget the versions listed, and any still on their way. Moving `opening`
    // on and resetting what a reply would have set go together, so a dropped
    // reply leaves nothing loading.
    let clear_versions = move || {
        opening.set_value(opening.get_value() + 1);
        versions.set(vec![]);
        selected_file_id.set(String::new());
        versions_loading.set(false);
        versions_error.set(None);
        versions_done.set(false);
    };

    let load_versions = move |project_id: ProjectId, append: bool| {
        // Another mod always starts afresh; only a further page waits its turn.
        if append && (versions_loading.get_untracked() || versions_done.get_untracked()) {
            return;
        }
        if !append {
            clear_versions();
        }
        let asked_by = opening.get_value();
        let index = versions.with_untracked(Vec::len) as u32;
        versions_loading.set(true);
        versions_error.set(None);
        let game_version = Some(game_version.get_value());
        let mod_loader = Some(mod_loader.get_value());
        leptos::task::spawn_local(async move {
            let result = call_list_project_files(
                project_id,
                ProjectFileTarget::Mod,
                game_version,
                mod_loader,
                index,
            )
            .await;
            // Also covers the dialog having closed meanwhile.
            if opening.try_get_value() != Some(asked_by) {
                return;
            }
            match result {
                Ok(files) => {
                    if files.len() < 50 {
                        versions_done.set(true);
                    }
                    if append {
                        versions.update(|existing| append_page(existing, files));
                    } else {
                        let first_id = files
                            .first()
                            .and_then(|file| file.source.version_key())
                            .unwrap_or_default();
                        selected_file_id.set(first_id);
                        versions.set(files);
                    }
                    versions_loading.set(false);
                }
                Err(e) => {
                    versions_error.set(Some(e));
                    versions_loading.set(false);
                }
            }
        });
    };

    // A memo, so a later page loading, arriving or failing doesn't rebuild the
    // list and lose its scroll position.
    let panel = Memo::new(move |_| {
        if !versions.with(Vec::is_empty) {
            VersionPanel::List
        } else if let Some(e) = versions_error.get() {
            VersionPanel::Failed(e)
        } else if versions_loading.get() {
            VersionPanel::Loading
        } else {
            VersionPanel::Empty
        }
    });

    let on_details = move |project: ModProjectInfo| {
        let project_id = project.id.clone();
        selected_project.set(Some(project));
        load_versions(project_id, false);
    };

    let on_add = move |project_id: ProjectId| {
        if installing.get_untracked().contains(&project_id)
            || installed.get_untracked().contains(&project_id)
        {
            return;
        }
        let version_key = selected_file_id.get_untracked();
        let Some(file) = versions.with_untracked(|list| {
            list.iter()
                .find(|file| file.source.version_key().as_deref() == Some(version_key.as_str()))
                .cloned()
        }) else {
            return;
        };
        installing.update(|s| {
            s.insert(project_id.clone());
        });
        let id = instance_id.get_value();
        leptos::task::spawn_local(async move {
            let result = call_download_mods(vec![file], id).await;
            installing.update(|s| {
                s.remove(&project_id);
            });
            match result {
                Ok(()) => {
                    installed.update(|s| {
                        s.insert(project_id.clone());
                    });
                    // Leaving the page meanwhile disposed the callback.
                    on_installed.try_run(());
                }
                Err(e) => log::error!("add mod failed: {e}"),
            }
        });
    };

    let results_list = css! {
        margin-top: 16px;
        max-height: 360px;
        overflow-y: auto;
        scrollbar-width: thin;
        display: flex;
        flex-direction: column;
        gap: 8px;
    };
    let card = css! {
        display: flex;
        align-items: center;
        gap: 12px;
        padding: 10px 12px;
        border: 1px solid var(--secondary-color);
        border-radius: 8px;
    };
    let logo = css! {
        width: 44px;
        height: 44px;
        border-radius: 6px;
        object-fit: cover;
        flex-shrink: 0;
        background-color: var(--secondary-color);
    };
    let logo_ph = css! {
        width: 44px;
        height: 44px;
        border-radius: 6px;
        flex-shrink: 0;
        background-color: var(--secondary-color);
        display: flex;
        align-items: center;
        justify-content: center;
    };
    let body = css! {
        flex: 1;
        min-width: 0;
    };
    let name = css! {
        font-weight: 600;
        font-size: 0.9rem;
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    };
    let summary = css! {
        font-size: 0.78rem;
        opacity: 0.55;
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    };
    let status_area = css! {
        text-align: center;
        opacity: 0.5;
        font-size: 0.85rem;
        padding: 28px 0;
    };

    view! {
        <ModalOverlay>
            <ModalBox size=ModalSize::Large>
                <ModalBody>
                    <h2 style="margin: 0 0 16px 0;">"Add Mod"</h2>

                    // Hidden (not unmounted) while a project's versions are
                    // shown, so the search results survive a Back.
                    <div style=move || if selected_project.get().is_some() {
                        "display: none;"
                    } else {
                        "display: flex; flex-direction: column; height: 440px;"
                    }>
                        <ProjectSearch
                            target=ProjectFileTarget::Mod
                            game_version=game_version.get_value()
                            mod_loader=mod_loader.get_value()
                            placeholder="Search mods…"
                            action_label="Details"
                            empty_message="No compatible mods found."
                            search_on_open=true
                            on_select=Callback::new(move |p: ModProjectInfo| on_details(p))
                        />
                    </div>

                    {move || selected_project.get().map(|project| {
                        let pid = StoredValue::new(project.id.clone());
                        let logo_view = if let Some(url) = project.logo_url.clone() {
                            view! { <img class=logo src=url alt="" /> }.into_any()
                        } else {
                            view! { <div class=logo_ph>"📦"</div> }.into_any()
                        };
                        view! {
                            <div class=results_list>
                                <div class=card>
                                    {logo_view}
                                    <div class=body>
                                        <div class=name>{project.name}</div>
                                        <div class=summary>{project.summary}</div>
                                    </div>
                                </div>
                                {move || match panel.get() {
                                    VersionPanel::Loading => view! { <div class=status_area>"Loading versions…"</div> }.into_any(),
                                    VersionPanel::Failed(e) => view! {
                                        <VersionPageError
                                            error=e
                                            on_retry=Callback::new(move |_: ()| load_versions(pid.get_value(), false))
                                        />
                                    }.into_any(),
                                    VersionPanel::Empty => view! { <div class=status_area>"No compatible versions found."</div> }.into_any(),
                                    VersionPanel::List => view! {
                                        <div
                                            class=version_list_class()
                                            on:scroll=move |ev: leptos::ev::Event| {
                                                let Some(list) = ev.target()
                                                    .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
                                                else { return; };
                                                let remaining = list.scroll_height() - list.scroll_top() - list.client_height();
                                                // After a failed page, wait for "Try again" instead of retrying on every scroll.
                                                if remaining <= 8 && versions_error.with_untracked(Option::is_none) {
                                                    load_versions(pid.get_value(), true);
                                                }
                                            }
                                        >
                                            <For
                                                each=move || versions.get().into_iter().enumerate()
                                                key=version_row_key
                                                children=move |(_, file): (usize, ProjectFileInfo)| {
                                                    let value = file.source.version_key()
                                                        .unwrap_or_default();
                                                    let picked = value.clone();
                                                    view! {
                                                        <VersionRow
                                                            label=file.display_name
                                                            size=file.size
                                                            release_type=file.release_type
                                                            selected=Signal::derive(move || selected_file_id.get() == value)
                                                            on_pick=Callback::new(move |_: ()| selected_file_id.set(picked.clone()))
                                                        />
                                                    }
                                                }
                                            />
                                            <Show when=move || versions_loading.get()>
                                                <p class=version_note_class()>"Loading more…"</p>
                                            </Show>
                                            {move || versions_error.get().map(|e| view! {
                                                <VersionPageError
                                                    error=e
                                                    on_retry=Callback::new(move |_: ()| load_versions(pid.get_value(), true))
                                                />
                                            })}
                                        </div>
                                    }.into_any(),
                                }}
                                // Outside the panel, so Back is there even when
                                // nothing could be listed.
                                <div style="display: flex; justify-content: space-between; align-items: center; gap: 10px;">
                                    <Button
                                        variant=ButtonVariant::Secondary
                                        on_click=Callback::new(move |_| {
                                            selected_project.set(None);
                                            clear_versions();
                                        })
                                    >
                                        "Back"
                                    </Button>
                                    <Button
                                        variant=ButtonVariant::Primary
                                        disabled=Signal::derive(move || {
                                            selected_file_id.get().is_empty()
                                                || versions_loading.get()
                                                || installing.get().contains(&pid.get_value())
                                                || installed.get().contains(&pid.get_value())
                                        })
                                        on_click=Callback::new(move |_| on_add(pid.get_value()))
                                    >
                                        {move || if installed.get().contains(&pid.get_value()) {
                                            "Added"
                                        } else if installing.get().contains(&pid.get_value()) {
                                            "Adding…"
                                        } else {
                                            "Add"
                                        }}
                                    </Button>
                                </div>
                            </div>
                        }
                    })}
                </ModalBody>
                <ModalFooter>
                    <Button variant=ButtonVariant::Secondary on_click=Callback::new(move |_| on_close.run(()))>
                        "Close"
                    </Button>
                </ModalFooter>
            </ModalBox>
        </ModalOverlay>
    }
}
