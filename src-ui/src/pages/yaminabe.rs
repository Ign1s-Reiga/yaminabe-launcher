use crate::accounts::Accounts;
use crate::components::recipe_form::{RecipeForm, RecipeSummary, new_recipe};
use crate::components::ui::*;
use crate::ipc;
use bamboo_css_macro::css;
use leptos::control_flow::Show;
use leptos::ev::FocusEvent;
use leptos::prelude::*;
use leptos::web_sys::HtmlInputElement;
use leptos::{IntoView, component, view};
use phosphor_leptos::WARNING;
use serde::Serialize;
use yaminabe_launcher_shared::datamodels::{MAX_MODS_EACH, MIN_PLAYERS, Recipe, RoomStage, RoomView};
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
        max-width: 640px;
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
    leptos::task::spawn_local(async move {
        if let Ok(Some(view)) = ipc::call_noargs::<Option<RoomView>>("get_room").await {
            table.room.try_set(Some(view));
        }
    });
    let in_room = Memo::new(move |_| table.room.with(Option::is_some));

    view! {
        <h1 style="margin: 0 0 8px 0;">"# Yaminabe"</h1>
        <h2 style="margin: 0 0 24px 0; font-size: 0.95rem; font-weight: 400; opacity: 0.55;">
            "Everyone throws random mods into one pot. Nobody knows what is in it until you play."
        </h2>
        <Show when=move || in_room.get() fallback=move || view! { <Entrance table=table /> }>
            <InRoom table=table />
        </Show>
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
                    "The others connect to this computer. Windows may ask whether the launcher may use the network."
                </p>
            </div>
        </Show>
    }
}

#[component]
fn InRoom(table: Table) -> impl IntoView {
    let room = table.room;
    let stage = Memo::new(move |_| room.with(|r| r.as_ref().map(|r| r.stage.clone())));
    let gathering = Memo::new(move |_| stage.get() == Some(RoomStage::Gathering));
    let players = Memo::new(move |_| room.with(|r| r.as_ref().map(|r| r.players.clone()).unwrap_or_default()));
    let shown_recipe = Memo::new(move |_| room.with(|r| r.as_ref().map(|r| r.recipe.clone())));
    let most = Memo::new(move |_| shown_recipe.with(|r| r.as_ref().map_or(MAX_MODS_EACH, |r| r.max_each)));
    let invite = room.with_untracked(|r| r.as_ref().and_then(|r| r.invite.clone()));
    let you = room.with_untracked(|r| r.as_ref().map(|r| r.you));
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
    let without_curseforge = move || {
        players.with(|list| list.iter().filter(|p| !p.curseforge).map(|p| p.name.clone()).collect::<Vec<_>>())
    };

    let row = css! {
        display: flex;
        justify-content: space-between;
        gap: 12px;
        padding: 8px 0;
        border-bottom: 1px solid var(--secondary-color);
        overflow-wrap: anywhere;
    };
    let status = css! {
        margin: 0 0 16px 0;
        line-height: 1.6;
    };

    view! {
        <div class=panel_class()>
            <p class=status role="status">
                {move || match stage.get() {
                    None => String::new(),
                    Some(RoomStage::Gathering) if players.with(Vec::len) < MIN_PLAYERS => {
                        "Waiting for others. A yaminabe needs at least 2 players.".to_string()
                    }
                    Some(RoomStage::Gathering) if is_host => "Start when everyone is here.".to_string(),
                    Some(RoomStage::Gathering) => "Waiting for the host to start.".to_string(),
                    Some(RoomStage::Drawing { done, of }) => format!("Drawing the mods: {done} of {of}"),
                    Some(RoomStage::Served) => {
                        "It is served! The launcher now installs it, and it then shows in your Library.".to_string()
                    }
                    Some(RoomStage::Closed(why)) => why,
                }}
            </p>
            <Show when=move || is_host && gathering.get()>
                <Button
                    variant=ButtonVariant::Primary
                    style="margin-right: 10px;"
                    disabled=Signal::derive(move || players.with(Vec::len) < MIN_PLAYERS)
                    on_click=Callback::new(move |_| table.call("start_room", "The mods could not be drawn", ()))
                >
                    "Start"
                </Button>
            </Show>
            <Button variant=ButtonVariant::Secondary on_click=Callback::new(move |_| table.leave())>
                {move || match stage.get() {
                    Some(RoomStage::Gathering | RoomStage::Drawing { .. }) if is_host => "Close the Room",
                    Some(RoomStage::Gathering | RoomStage::Drawing { .. }) => "Leave the Room",
                    _ => "Done",
                }}
            </Button>
        </div>

        {invite.map(|invite| view! {
            <Show when=move || gathering.get()>
                <div class=panel_class()>
                    <h3 class=heading_class()>"Invite code"</h3>
                    <input
                        class=input_class()
                        style="font-family: monospace;"
                        readonly
                        aria-label="Invite code"
                        value=invite.clone()
                        on:focus=select_all
                    />
                    <p class=note_class()>
                        "Give it to the others. It works as it is in the same network. Players elsewhere need a VPN \
                         such as Tailscale, or your router has to forward the port after the colon to this computer. \
                         They then use that address instead of the one before the colon."
                    </p>
                </div>
            </Show>
        })}

        <div class=panel_class()>
            <h3 class=heading_class()>"Players"</h3>
            {move || players.get().into_iter().map(|player| {
                let name = if Some(player.id) == you { format!("{} (you)", player.name) } else { player.name };
                let mods = if player.mods == 1 { "1 mod".to_string() } else { format!("{} mods", player.mods) };
                view! { <div class=row><span>{name}</span><span style="flex-shrink: 0;">{mods}</span></div> }
            }).collect_view()}
            <Show when=move || gathering.get()>
                <div style="margin-top: 16px;">
                    <FormField label="Random Mods You Throw In">
                        {move || {
                            let mine = players.with_untracked(|list| {
                                list.iter().find(|p| Some(p.id) == you).map_or(1, |p| p.mods)
                            });
                            view! {
                                <ModsInput mods=mine max=most.get() on_change=Callback::new(move |mods| {
                                    table.call("set_room_mods", "Your number of mods was not changed", ModsArgs { mods });
                                }) />
                            }
                        }}
                    </FormField>
                </div>
            </Show>
            <Show when=move || !without_curseforge().is_empty()>
                <p class=note_class()>
                    {move || format!(
                        "The mods only come from Modrinth, as these players have no CurseForge API key in Settings: {}",
                        without_curseforge().join(", "),
                    )}
                </p>
            </Show>
        </div>

        <div class=panel_class()>
            <h3 class=heading_class()>"The same for all players"</h3>
            <Show
                when=move || is_host && gathering.get()
                fallback=move || shown_recipe.get().map(|recipe| view! { <RecipeSummary recipe=recipe /> })
            >
                <RecipeForm recipe=recipe />
            </Show>
        </div>
    }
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
