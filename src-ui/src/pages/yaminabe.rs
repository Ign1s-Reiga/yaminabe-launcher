use crate::accounts::Accounts;
use crate::components::activity_dock::InstallJob;
use crate::components::instance_icon::InstanceIconPicker;
use crate::components::pot::{PlayerFace, Pot};
use crate::components::recipe_form::{RecipeForm, RecipeSummary, new_recipe};
use crate::components::ui::*;
use crate::ipc;
use crate::pages::instance_detail::SaveInstanceSettingsArgs;
use bamboo_css_macro::{css, cx};
use leptos::control_flow::Show;
use leptos::ev::{FocusEvent, SubmitEvent};
use leptos::html::Div;
use leptos::prelude::*;
use leptos::web_sys::HtmlInputElement;
use leptos::{IntoView, component, view};
use leptos_router::hooks::use_navigate;
use phosphor_leptos::{COOKING_POT, WARNING};
use serde::Serialize;
use std::time::Duration;
use wasm_bindgen::prelude::*;
use yaminabe_launcher_shared::datamodels::{InstanceMeta, MAX_MODS_EACH, MAX_PLAYERS, MIN_PLAYERS, Player, Recipe, RoomStage, RoomView};
use yaminabe_launcher_shared::ipc::EVT_ROOM;

#[derive(Serialize)]
struct OpenArgs {
    name: String,
    mods: u32,
    recipe: Recipe,
}

#[derive(Serialize)]
struct JoinArgs {
    invite: String,
    name: String,
    mods: u32,
}

#[derive(Serialize)]
struct ModsArgs {
    mods: u32,
}

#[derive(Serialize)]
struct RecipeArgs {
    recipe: Recipe,
}

/// How long one page takes to push the other out. The styles below have it too.
const SLIDE: Duration = Duration::from_millis(550);

/// The room this launcher is in, and what to do in it.
#[derive(Clone, Copy)]
struct Table {
    room: RwSignal<Option<RoomView>>,
    /// Whether a room is being opened or joined.
    entering: RwSignal<bool>,
    toasts: Toasts,
}

impl Table {
    fn enter(self, command: &'static str, args: impl Serialize + 'static) {
        self.entering.set(true);
        leptos::task::spawn_local(async move {
            let entered = ipc::call::<_, RoomView>(command, args).await;
            self.entering.try_set(false);
            match entered {
                Ok(room) => {
                    self.room.try_set(Some(room));
                }
                Err(e) => self.warn("You could not enter the room", e),
            }
        });
    }

    fn call(self, command: &'static str, failed: &'static str, args: impl Serialize + 'static) {
        leptos::task::spawn_local(async move {
            if let Err(e) = ipc::call::<_, ()>(command, args).await {
                self.warn(failed, e);
            }
        });
    }

    fn leave(self) {
        self.room.set(None);
        self.call("leave_room", "The room could not be left", ());
    }

    fn warn(self, title: &str, error: String) {
        self.toasts.push(WARNING, title.to_string(), vec![error]);
    }
}

fn panel_class() -> &'static str {
    css! {
        margin-bottom: 24px;
        padding: 20px;
        border: 1px solid var(--secondary-color);
        border-radius: 12px;
    }
}

fn heading_class() -> &'static str {
    css! {
        margin: 0 0 14px 0;
        font-size: 1.05rem;
        font-weight: 700;
    }
}

fn note_class() -> &'static str {
    css! {
        margin: 8px 0 0 0;
        font-size: 0.82rem;
        line-height: 1.6;
        opacity: 0.65;
    }
}

#[component]
pub fn YaminabePage() -> impl IntoView {
    let toasts = use_context::<Toasts>().expect("toasts context");
    let table = Table { room: RwSignal::new(None), entering: RwSignal::new(false), toasts };
    // Before the question, so that no change is missed.
    let changes = ipc::subscribe::<RoomView, _>(EVT_ROOM, move |view| {
        table.room.try_set(Some(view));
    });
    let changes = StoredValue::new_local(Some(changes));
    on_cleanup(move || changes.update_value(|c| { c.take(); }));
    // What the page shows at rest. It follows `in_room` once the slide is over, and is
    // `None` until the backend tells whether there is a room.
    let settled: RwSignal<Option<bool>> = RwSignal::new(None);
    leptos::task::spawn_local(async move {
        if let Ok(Some(view)) = ipc::call_noargs::<Option<RoomView>>("get_room").await {
            table.room.try_set(Some(view));
        }
        settled.try_set(table.room.try_with_untracked(Option::is_some));
    });
    let in_room = Memo::new(move |_| table.room.with(Option::is_some));
    let moving = Memo::new(move |_| settled.get().is_some_and(|settled| settled != in_room.get()));
    let shows = move |room: bool| settled.get().is_some_and(|settled| settled == room || in_room.get() == room);

    let stage_ref = NodeRef::<Div>::new();
    // How far the page was scrolled. The one that leaves stays where it was seen.
    let lift = RwSignal::new(0);
    Effect::new(move |_| {
        if !moving.get() {
            return;
        }
        let scroller = stage_ref.get_untracked().and_then(|stage| stage.closest("main").ok().flatten());
        if let Some(scroller) = scroller {
            lift.set(scroller.scroll_top());
            scroller.set_scroll_top(0);
        }
        set_timeout(move || { settled.try_set(in_room.try_get_untracked()); }, SLIDE);
    });

    // As wide as the window, so that a page leaves at its edge.
    let stage = css! {
        display: grid;
        margin: 0 -128px;
        padding: 0 128px;
        overflow-x: clip;
    };
    let pane = css! {
        position: relative;
        grid-area: 1 / 1;
        min-width: 0;
    };
    let from_right = css! { animation: slide-from-right 0.55s cubic-bezier(0.45, 0, 0.1, 1); };
    let from_left = css! { animation: slide-from-left 0.55s cubic-bezier(0.45, 0, 0.1, 1); };
    let to_right = css! {
        animation: slide-to-right 0.55s cubic-bezier(0.45, 0, 0.1, 1) forwards;
        pointer-events: none;
    };
    let to_left = css! {
        animation: slide-to-left 0.55s cubic-bezier(0.45, 0, 0.1, 1) forwards;
        pointer-events: none;
    };
    // Nothing else moves meanwhile: the pot would have the whole page drawn anew each time.
    let sliding = css! {
        will-change: transform;
        & * { animation-play-state: paused !important; }
    };
    let class_of = move |room: bool| {
        let slide = match (moving.get(), room, in_room.get()) {
            (false, ..) => "",
            (true, true, true) => from_right,
            (true, true, false) => to_right,
            (true, false, true) => to_left,
            (true, false, false) => from_left,
        };
        cx!(pane, slide, if moving.get() { sliding } else { "" })
    };
    let place_of = move |room: bool| {
        let leaves = moving.get() && in_room.get() != room;
        if leaves { format!("top: -{}px;", lift.get()) } else { String::new() }
    };

    view! {
        <div node_ref=stage_ref class=stage>
            <Show when=move || shows(false)>
                <div class=move || class_of(false) style=move || place_of(false)>
                    <PageTitle />
                    <Entrance table=table />
                </div>
            </Show>
            <Show when=move || shows(true)>
                <div class=move || class_of(true) style=move || place_of(true)>
                    <PageTitle />
                    <InRoom table=table />
                </div>
            </Show>
        </div>
    }
}

#[component]
fn PageTitle() -> impl IntoView {
    view! {
        <h1 style="margin: 0 0 8px 0;">"# Yaminabe"</h1>
        <h2 style="margin: 0 0 24px 0; font-size: 0.95rem; font-weight: 400; opacity: 0.55;">
            "Everyone throws random mods into one pot. Nobody knows what is in it until you play."
        </h2>
    }
}

/// Opening a room or joining one.
#[component]
fn Entrance(table: Table) -> impl IntoView {
    let account = use_context::<Accounts>().and_then(|accounts| accounts.selected().map(|a| a.username));
    let name = RwSignal::new(account.unwrap_or_default());
    let mods = RwSignal::new(5u32);
    let invite = RwSignal::new(String::new());
    let recipe = RwSignal::new(new_recipe());
    let way = RwSignal::new("open".to_string());
    let nameless = move || name.with(|n| n.trim().is_empty());
    let entering = table.entering;

    view! {
        <div class=panel_class()>
            <FormFields>
                <FormField label="Your Name">
                    <TextInput
                        placeholder="What the others see"
                        default_value=name.get_untracked()
                        on_change=Callback::new(move |v| name.set(v))
                    />
                </FormField>
                <FormField label="Random Mods You Throw In">
                    <ModsInput mods=5 max=MAX_MODS_EACH on_change=Callback::new(move |v| mods.set(v)) />
                </FormField>
                <SegmentedControl
                    items=vec![("open", "Open a Room"), ("join", "Join a Room")]
                    selected=way
                    on_change=Callback::new(move |v| way.set(v))
                />
            </FormFields>
        </div>
        <Show
            when=move || way.with(|w| w == "open")
            fallback=move || view! {
                <div class=panel_class()>
                    <FormField label="Invite Code">
                        <TextInput
                            placeholder="192.168.1.5:25599#ABCDE23456"
                            default_value=invite.get_untracked()
                            on_change=Callback::new(move |v| invite.set(v))
                        />
                    </FormField>
                    <Button
                        variant=ButtonVariant::Primary
                        style="margin-top: 16px;"
                        disabled=Signal::derive(move || {
                            entering.get() || nameless() || invite.with(|i| i.trim().is_empty())
                        })
                        on_click=Callback::new(move |_| table.enter("join_room", JoinArgs {
                            invite: invite.get_untracked(),
                            name: name.get_untracked(),
                            mods: mods.get_untracked(),
                        }))
                    >
                        "Join"
                    </Button>
                </div>
            }
        >
            <div class=panel_class()>
                <h3 class=heading_class()>"The same for all players"</h3>
                <RecipeForm recipe=recipe />
                <Button
                    variant=ButtonVariant::Primary
                    style="margin-top: 16px;"
                    disabled=Signal::derive(move || {
                        entering.get() || nameless() || recipe.with(|r| r.mod_loader_version.is_empty())
                    })
                    on_click=Callback::new(move |_| table.enter("open_room", OpenArgs {
                        name: name.get_untracked(),
                        mods: mods.get_untracked(),
                        recipe: recipe.get_untracked(),
                    }))
                >
                    "Open the Room"
                </Button>
                <p class=note_class()>
                    "The others connect to this computer, so Windows may ask once whether \"yaminabe-launcher\" may use the network. That is this launcher. Allow it, or the others cannot join."
                </p>
            </div>
        </Show>
    }
}

#[component]
fn InRoom(table: Table) -> impl IntoView {
    // The room just left stays visible while its page slides away.
    let room = Memo::new(move |left: Option<&Option<RoomView>>| {
        table.room.get().or_else(|| left.cloned().flatten())
    });
    let stage = Memo::new(move |_| room.with(|r| r.as_ref().map(|r| r.stage.clone())));
    let gathering = Memo::new(move |_| stage.get() == Some(RoomStage::Gathering));
    let players = Memo::new(move |_| room.with(|r| r.as_ref().map(|r| r.players.clone()).unwrap_or_default()));
    let shown_recipe = Memo::new(move |_| room.with(|r| r.as_ref().map(|r| r.recipe.clone())));
    let most = Memo::new(move |_| shown_recipe.with(|r| r.as_ref().map_or(MAX_MODS_EACH, |r| r.max_each)));
    let invite = room.with_untracked(|r| r.as_ref().and_then(|r| r.invite.clone()));
    let you = room.with_untracked(|r| r.as_ref().map(|r| r.you));
    let instance_id = room.with_untracked(|r| r.as_ref().map(|r| r.instance_id.clone()));
    let is_host = invite.is_some();
    let recipe = RwSignal::new(shown_recipe.get_untracked().unwrap_or_else(new_recipe));
    if is_host {
        Effect::new(move |before: Option<()>| {
            let recipe = recipe.get();
            // Not the one it starts with, and not one whose loader versions still load.
            if before.is_some() && !recipe.mod_loader_version.is_empty() {
                table.call("set_room_recipe", "The room keeps its earlier settings", RecipeArgs { recipe });
            }
        });
    }
    // The long form comes after the slide, which building it would hold up.
    let arrived = RwSignal::new(false);
    set_timeout(move || { arrived.try_set(true); }, SLIDE);
    let without_curseforge = move || {
        players.with(|list| list.iter().filter(|p| !p.curseforge).map(|p| p.name.clone()).collect::<Vec<_>>())
    };
    let words = move || -> (&'static str, String) {
        let few = players.with(Vec::len) < MIN_PLAYERS;
        match stage.get() {
            None => ("", String::new()),
            Some(RoomStage::Gathering) if few => {
                ("Waiting for others", format!("A yaminabe needs at least {MIN_PLAYERS} players."))
            }
            Some(RoomStage::Gathering) if is_host => {
                ("Is everyone here?", "Start when the last player has joined.".to_string())
            }
            Some(RoomStage::Gathering) => {
                ("Waiting for the host", "The host starts when everyone is here.".to_string())
            }
            Some(RoomStage::Drawing { done, of }) => ("Drawing the mods", format!("{done} of {of} are in the pot.")),
            Some(RoomStage::Served) => ("The lid is on", "Nobody knows what is inside until you play.".to_string()),
            Some(RoomStage::Closed(why)) => ("The room is closed", why),
        }
    };

    let hero = css! {
        display: grid;
        grid-template-columns: repeat(auto-fit, minmax(min(100%, 340px), 1fr));
        align-items: center;
        gap: 24px 40px;
        margin-bottom: 40px;
        padding: 28px 32px;
        border: 1px solid var(--secondary-color);
        border-radius: 12px;
        background: radial-gradient(ellipse at 25% 90%, rgb(240 161 60 / 0.14), transparent 60%), var(--primary-color);
    };
    let headline = css! {
        margin: 0 0 8px 0;
        font-size: 2.2rem;
        line-height: 1.15;
        text-wrap: balance;
    };
    let detail = css! {
        margin: 0 0 20px 0;
        opacity: 0.75;
        overflow-wrap: anywhere;
        font-variant-numeric: tabular-nums;
    };
    let actions = css! {
        display: flex;
        flex-wrap: wrap;
        gap: 10px;
    };

    view! {
        <section class=hero>
            <Pot players=players stage=stage />
            <div style="min-width: 0;">
                <div role="status">
                    <h2 class=headline>{move || words().0}</h2>
                    <p class=detail>{move || words().1}</p>
                </div>
                <div class=actions>
                    <Show when=move || is_host && gathering.get()>
                        <Button
                            variant=ButtonVariant::Primary
                            size=ButtonSize::Big
                            disabled=Signal::derive(move || {
                                players.with(Vec::len) < MIN_PLAYERS || recipe.with(|r| r.mod_loader_version.is_empty())
                            })
                            on_click=Callback::new(move |_| table.call(
                                "start_room",
                                "The mods could not be drawn",
                                RecipeArgs { recipe: recipe.get_untracked() },
                            ))
                        >
                            "Start"
                        </Button>
                    </Show>
                    <Button
                        variant=ButtonVariant::Secondary
                        size=ButtonSize::Big
                        on_click=Callback::new(move |_| table.leave())
                    >
                        {move || match stage.get() {
                            Some(RoomStage::Gathering | RoomStage::Drawing { .. }) if is_host => "Close the Room",
                            Some(RoomStage::Gathering | RoomStage::Drawing { .. }) => "Leave the Room",
                            _ => "Done",
                        }}
                    </Button>
                </div>
                {invite.map(|invite| view! {
                    <Show when=move || gathering.get()>
                        <InviteCode invite=invite.clone() toasts=table.toasts />
                    </Show>
                })}
            </div>
        </section>

        <Show when=move || stage.get() == Some(RoomStage::Served)>
            {instance_id.clone().map(|id| view! { <FinishingTouches instance_id=id table=table /> })}
        </Show>

        <section style="margin-bottom: 40px;">
            <h3 class=heading_class()>"Players"</h3>
            <Seats players=players you=you most=most gathering=gathering table=table />
            <Show when=move || !without_curseforge().is_empty()>
                <p class=note_class()>
                    {move || format!(
                        "The mods only come from Modrinth. These players have no CurseForge API key in Settings, or one that does \
                         not work: {}",
                        without_curseforge().join(", "),
                    )}
                </p>
            </Show>
        </section>

        <Show when=move || arrived.get()>
            <div class=panel_class()>
                <h3 class=heading_class()>"The same for all players"</h3>
                <Show
                    when=move || is_host && gathering.get()
                    fallback=move || shown_recipe.get().map(|recipe| view! { <RecipeSummary recipe=recipe /> })
                >
                    <RecipeForm recipe=recipe />
                </Show>
            </div>
        </Show>
    }
}

/// The new instance's icon and description, once it is installed.
#[component]
fn FinishingTouches(instance_id: String, table: Table) -> impl IntoView {
    let instances = use_context::<RwSignal<Vec<InstanceMeta>>>().expect("instances context");
    let jobs = use_context::<RwSignal<Vec<InstallJob>>>().expect("install jobs context");
    let navigate = StoredValue::new_local(use_navigate());
    let id = StoredValue::new(instance_id);
    let saving = RwSignal::new(false);
    let find = move |list: &Vec<InstanceMeta>| id.with_value(|id| list.iter().find(|i| i.id == *id).cloned());
    let is_installed = Memo::new(move |_| instances.with(|list| find(list).is_some()));
    let failed = Memo::new(move |_| {
        id.with_value(|id| jobs.with(|jobs| jobs.iter().find(|job| job.id == *id).and_then(|job| job.error.clone())))
    });
    // Not whether it failed, which the activity dock lets the player clear away.
    let is_installing = Memo::new(move |_| {
        id.with_value(|id| jobs.with(|jobs| jobs.iter().any(|job| job.id == *id && job.error.is_none())))
    });

    let save = move |ev: SubmitEvent| {
        let Some(data) = ipc::form_data_from_submit(&ev) else { return };
        let Some(mut meta) = instances.with_untracked(find) else { return };
        meta.description = data.get("description").as_string().unwrap_or_default();
        saving.set(true);
        leptos::task::spawn_local(async move {
            if let Err(e) = ipc::call::<_, ()>("save_instance_settings", SaveInstanceSettingsArgs::of(&meta)).await {
                saving.try_set(false);
                table.warn("The description was not saved", e);
                return;
            }
            let page = format!("/library/{}", meta.id);
            instances.update(|list| list.iter_mut().filter(|i| i.id == meta.id).for_each(|i| *i = meta.clone()));
            table.call("leave_room", "The room could not be left", ());
            navigate.try_with_value(|navigate| navigate(&page, Default::default()));
        });
    };

    view! {
        <section class=panel_class() style="margin-bottom: 40px;">
            <h3 class=heading_class()>"Finishing touches"</h3>
            <Show
                when=move || is_installed.get()
                fallback=move || view! {
                    <p class=note_class() style="margin: 0;">
                        {move || match failed.get() {
                            Some(why) => format!("It could not be installed. {why}"),
                            None => "Once it is installed, you can choose an icon and write a description here. Stay in \
                                     the room until then, to be able to try again if it fails.".to_string(),
                        }}
                    </p>
                    <Show when=move || !is_installing.get()>
                        <Button
                            variant=ButtonVariant::Primary
                            style="margin-top: 16px;"
                            on_click=Callback::new(move |_| table.call("retry_room", "It could not be tried again", ()))
                        >
                            "Try Again"
                        </Button>
                    </Show>
                }
            >
                {instances.with_untracked(find).map(|instance| (instance.description.clone(), instance)).map(|(description, instance)| view! {
                    <form on:submit=save>
                        <FormFields>
                            <FormField label="Icon"><InstanceIconPicker instance=instance /></FormField>
                            <FormField label="Description">
                                <Textarea
                                    name="description"
                                    default_value=description
                                    placeholder="What will you remember of this one?"
                                />
                            </FormField>
                        </FormFields>
                        <Button variant=ButtonVariant::Primary button_type="submit" style="margin-top: 16px;" disabled=saving>
                            "Save and Open It"
                        </Button>
                    </form>
                })}
            </Show>
        </section>
    }
}

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = ["navigator", "clipboard"], js_name = writeText, catch)]
    async fn write_clipboard(text: &str) -> Result<JsValue, JsValue>;
}

/// The code for the others, with a button that copies it.
#[component]
fn InviteCode(invite: String, toasts: Toasts) -> impl IntoView {
    let copied = RwSignal::new(false);
    let text = StoredValue::new(invite.clone());
    let copy = move |_| {
        leptos::task::spawn_local(async move {
            if write_clipboard(&text.get_value()).await.is_err() {
                toasts.push(WARNING, "The invite code was not copied".to_string(), vec!["Select it and press Ctrl+C.".to_string()]);
                return;
            }
            copied.try_set(true);
            set_timeout(move || { copied.try_set(false); }, Duration::from_secs(2));
        });
    };
    let row = css! {
        display: flex;
        align-items: center;
        gap: 10px;
        margin-top: 24px;
    };
    let code = css! {
        flex: 1;
        min-width: 0;
        font-family: "Roboto Mono", monospace;
    };
    view! {
        <div class=row>
            <input
                class=cx!(input_class(), code)
                readonly
                aria-label="Invite code"
                value=invite
                on:focus=select_all
            />
            <Button variant=ButtonVariant::Secondary on_click=Callback::new(copy)>
                {move || if copied.get() { "Copied" } else { "Copy Invite" }}
            </Button>
        </div>
        <p class=note_class()>
            "It works as it is in the same network. Players elsewhere need a VPN such as Tailscale, or your router \
             has to forward the port after the colon to this computer. They then use that address instead of the one \
             before the colon."
        </p>
    }
}

/// A card for each player, and an empty seat while more can join.
#[component]
fn Seats(
    players: Memo<Vec<Player>>,
    you: Option<u32>,
    most: Memo<u32>,
    gathering: Memo<bool>,
    table: Table,
) -> impl IntoView {
    let seats = css! {
        display: grid;
        grid-template-columns: repeat(auto-fill, minmax(290px, 1fr));
        gap: 12px;
    };
    let seat = css! {
        display: flex;
        align-items: center;
        gap: 14px;
        box-sizing: border-box;
        min-height: 76px;
        padding: 14px 16px;
        border-radius: 12px;
    };
    let taken = css! {
        border: 1px solid var(--secondary-color);
        background-color: var(--primary-color);
    };
    let empty = css! {
        border: 1.5px dashed color-mix(in srgb, var(--text-color) 30%, transparent);
        font-size: 0.88rem;
    };
    let who = css! {
        flex: 1;
        min-width: 0;
        font-weight: 600;
        overflow-wrap: anywhere;
    };
    let role = css! {
        display: block;
        font-size: 0.78rem;
        font-weight: 400;
        opacity: 0.7;
    };
    let amount = css! {
        flex-shrink: 0;
        font-size: 0.9rem;
        font-variant-numeric: tabular-nums;
    };
    let mine = css! {
        display: flex;
        align-items: center;
        gap: 8px;
    };

    view! {
        <div class=seats>
            <For each=move || players.get() key=|player| (player.id, player.name.clone()) children=move |player| {
                let id = player.id;
                let mods = Memo::new(move |_| players.with(|l| l.iter().find(|p| p.id == id).map_or(1, |p| p.mods)));
                let is_you = Some(id) == you;
                // The host takes the first seat.
                let role_text = match (id == 0, is_you) {
                    (true, true) => "Host, you",
                    (true, false) => "Host",
                    (false, true) => "You",
                    (false, false) => "",
                };
                view! {
                    <div class=cx!(seat, taken)>
                        <PlayerFace player=player.clone() />
                        <span class=who>{player.name}<span class=role>{role_text}</span></span>
                        <span class=amount>
                            <Show
                                when=move || is_you && gathering.get()
                                fallback=move || if mods.get() == 1 { "1 mod".to_string() } else { format!("{} mods", mods.get()) }
                            >
                                <label class=mine>
                                    <span style="width: 60px;">
                                        {move || view! {
                                            <ModsInput
                                                mods=mods.get_untracked()
                                                max=most.get()
                                                on_change=Callback::new(move |mods| {
                                                    table.call("set_room_mods", "Your number of mods was not changed", ModsArgs { mods });
                                                })
                                            />
                                        }}
                                    </span>
                                    "mods"
                                </label>
                            </Show>
                        </span>
                    </div>
                }
            } />
            <Show when=move || gathering.get() && players.with(Vec::len) < MAX_PLAYERS>
                <div class=cx!(seat, empty)><span style="opacity: 0.7;">"An empty seat for the next player"</span></div>
            </Show>
        </div>
    }
}

/// Tells that a yaminabe is ready, wherever in the launcher the player is.
pub fn announce_served(toasts: Toasts) {
    let what = "The launcher now installs your yaminabe. It then shows in your Library.";
    toasts.push(COOKING_POT, "It is served!".to_string(), vec![what.to_string()]);
}

fn select_all(ev: FocusEvent) {
    event_target::<HtmlInputElement>(&ev).select();
}

/// How many mods a player throws in.
#[component]
fn ModsInput(mods: u32, max: u32, on_change: Callback<u32>) -> impl IntoView {
    view! {
        <input
            class=input_class()
            type="number"
            min="1"
            max=max.to_string()
            value=mods.min(max).to_string()
            on:change=move |ev| on_change.run(event_target_value(&ev).parse().unwrap_or(1).clamp(1, max))
        />
    }
}
