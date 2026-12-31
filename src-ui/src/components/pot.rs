use bamboo_css_macro::css;
use leptos::prelude::*;
use leptos::{IntoView, component, view};
use std::f32::consts::PI;
use yaminabe_launcher_shared::datamodels::{Player, RoomStage};

/// About how many pieces fit in the pot. With more mods, each piece stands for several.
const PIECES: u32 = 28;

/// The colour of a player's seat and of what they throw in.
fn color_of(player: u32) -> &'static str {
    const COLORS: [&str; 8] =
        ["#ee9450", "#9cc873", "#f0a3b5", "#6fc0b5", "#ecc85a", "#b79ae0", "#efe3c8", "#c79a72"];
    COLORS[player as usize % COLORS.len()]
}

#[derive(Clone, PartialEq)]
struct Piece {
    /// Whose it is, and which of theirs.
    key: (u32, u32),
    x: f32,
    y: f32,
}

fn pieces_of(players: &[Player]) -> Vec<Piece> {
    let total: u32 = players.iter().map(|p| p.mods).sum();
    let shown = |mods: u32| if total <= PIECES { mods } else { (mods * PIECES).div_ceil(total) };
    let mut keys: Vec<(u32, u32)> = players.iter().flat_map(|p| (0..shown(p.mods)).map(|n| (p.id, n))).collect();
    // One of each player in turn, so that the colours mix.
    keys.sort_by_key(|(player, n)| (*n, *player));
    let count = keys.len() as f32;
    // A sunflower's spiral, which spreads any number evenly over the broth.
    keys.into_iter().enumerate().map(|(i, key)| {
        let (reach, angle) = (((i as f32 + 0.5) / count).sqrt(), i as f32 * PI * (3.0 - 5f32.sqrt()));
        Piece { key, x: 240.0 + reach * 132.0 * angle.cos(), y: 148.0 + reach * 17.0 * angle.sin() }
    }).collect()
}

/// The pot of a room: a piece for each mod, in the colour of who throws it in.
/// They light up as the mods are drawn, and the lid closes over them at the end.
#[component]
pub fn Pot(
    #[prop(into)] players: Signal<Vec<Player>>,
    #[prop(into)] stage: Signal<Option<RoomStage>>,
) -> impl IntoView {
    let pieces = Memo::new(move |_| players.with(|list| pieces_of(list)));
    let served = Memo::new(move |_| stage.get() == Some(RoomStage::Served));
    let cooking = Memo::new(move |_| matches!(stage.get(), Some(RoomStage::Drawing { .. })));
    // How many of the pieces are lit.
    let lit = Memo::new(move |_| match stage.get() {
        Some(RoomStage::Drawing { done, of }) => pieces.with(Vec::len) * done as usize / of.max(1) as usize,
        _ => usize::MAX,
    });
    let label = move || players.with(|list| {
        format!("A pot with {} mods from {} players", list.iter().map(|p| p.mods).sum::<u32>(), list.len())
    });

    let scene = css! {
        display: block;
        width: 100%;
        max-height: 340px;
    };
    let steam = css! {
        fill: none;
        stroke: var(--text-color);
        stroke-width: 7px;
        stroke-linecap: round;
        opacity: 0;
        animation: pot-steam 3.6s ease-in-out infinite;
    };
    let flame = css! {
        transition: fill 0.4s ease;
        transform-box: fill-box;
        transform-origin: 50% 100%;
        animation: pot-flame 0.9s ease-in-out infinite alternate;
    };
    let place = css! { transition: transform 0.6s cubic-bezier(0.2, 0, 0, 1), opacity 0.4s ease; };
    let drop = css! { animation: pot-drop 0.7s cubic-bezier(0.3, 0, 0.2, 1) backwards; };
    let bob = css! { animation: pot-bob 2.4s ease-in-out infinite alternate; };
    let mark = css! {
        fill: rgb(30 20 12 / 0.75);
        font-family: "Inter", sans-serif;
        font-size: 15px;
        font-weight: 800;
        text-anchor: middle;
    };
    let lid = css! { animation: pot-lid 0.7s cubic-bezier(0.3, 0, 0.2, 1) backwards; };

    view! {
        <svg class=scene viewBox="0 0 480 320" role="img" aria-label=label>
            <path class=steam d="M170 96 C150 74 190 58 170 34" />
            <path class=steam style="animation-delay: 1.2s;" d="M240 88 C220 64 260 46 240 20" />
            <path class=steam style="animation-delay: 2.4s;" d="M310 96 C290 74 330 58 310 34" />

            <rect x="120" y="292" width="240" height="18" rx="6" fill="var(--tertiary-color)" />
            {(0..7).map(|i| {
                let x = 162 + i * 26;
                view! {
                    <path
                        class=flame
                        style=move || {
                            let (color, seconds) = if cooking.get() { ("#f2693c", 0.3) } else { ("#f0a13c", 0.9) };
                            format!("fill: {color}; animation-duration: {seconds}s; animation-delay: -{}ms;", i * 170)
                        }
                        d=format!("M{x} 262 C{} 276 {} 292 {x} 292 C{} 292 {} 276 {x} 262 Z", x + 10, x + 11, x - 11, x - 10)
                    />
                }
            }).collect_view()}

            <rect x="34" y="150" width="60" height="26" rx="13" fill="#6f4938" />
            <rect x="386" y="150" width="60" height="26" rx="13" fill="#6f4938" />
            <ellipse cx="240" cy="150" rx="172" ry="40" fill="#5c3b2d" />
            <ellipse cx="240" cy="154" rx="156" ry="31" fill="#3a2215" />

            <For each=move || pieces.get() key=|piece| piece.key children=move |piece| {
                let key = piece.key;
                let now = Memo::new(move |_| pieces.with(|list| list.iter().position(|p| p.key == key).map(|i| (i, list[i].clone()))));
                let turn = key.0 * 7 + key.1 * 3;
                view! {
                    <g class=place style=move || now.get().map(|(i, p)| format!(
                        "transform: translate({}px, {}px); opacity: {};", p.x, p.y, if i < lit.get() { 1.0 } else { 0.25 },
                    ))>
                        <g class=drop style=format!("animation-delay: {}ms;", key.1 * 60)>
                            <g class=bob style=format!("animation-delay: -{}ms;", turn * 310)>
                                <g transform=format!("rotate({})", (turn * 37 % 40) as i32 - 20)>
                                    <rect x="-12" y="-12" width="24" height="24" rx="5" fill=color_of(key.0) />
                                    <text class=mark y="5.5">"?"</text>
                                </g>
                            </g>
                        </g>
                    </g>
                }
            } />

            <path d="M68 150 A172 40 0 0 0 412 150 C412 228 350 270 240 270 C130 270 68 228 68 150 Z" fill="#8c5f49" />
            <path d="M82 196 C120 232 360 232 398 196" fill="none" stroke="#efe3c8" stroke-width="4" stroke-linecap="round" opacity="0.55" />
            <path d="M68 150 A172 40 0 0 0 412 150" fill="none" stroke="#a97a62" stroke-width="9" stroke-linecap="round" />

            <Show when=move || served.get()>
                <g class=lid>
                    <path d="M72 150 C84 68 396 68 408 150 A168 38 0 0 1 72 150 Z" fill="#9a6b54" />
                    <path d="M112 128 C150 92 330 92 368 128" fill="none" stroke="#efe3c8" stroke-width="4" stroke-linecap="round" opacity="0.55" />
                    <rect x="206" y="68" width="68" height="24" rx="12" fill="#6f4938" />
                </g>
            </Show>
        </svg>
    }
}

/// A player's colour with their initial.
#[component]
pub fn PlayerFace(player: Player) -> impl IntoView {
    let face = css! {
        flex-shrink: 0;
        display: grid;
        place-items: center;
        width: 44px;
        height: 44px;
        border-radius: 8px;
        color: rgb(30 20 12 / 0.85);
        font-size: 1.3rem;
        font-weight: 700;
    };
    let initial = player.name.chars().next().map(|c| c.to_uppercase().to_string());
    view! {
        <span class=face style=format!("background-color: {};", color_of(player.id)) aria-hidden="true">{initial}</span>
    }
}

/// Who threw how much into a finished yaminabe.
#[component]
pub fn PotShares(players: Vec<Player>) -> impl IntoView {
    let shares = css! {
        display: flex;
        flex-wrap: wrap;
        gap: 14px 32px;
        margin: 0 0 28px 0;
        padding: 0;
        list-style: none;
    };
    let share = css! {
        display: flex;
        align-items: center;
        gap: 12px;
        overflow-wrap: anywhere;
    };
    let name = css! {
        display: block;
        font-weight: 600;
    };
    let amount = css! {
        font-size: 0.85rem;
        opacity: 0.7;
    };
    view! {
        <h3 style="margin: 0 0 14px 0; font-size: 1.05rem;">"Who threw in what"</h3>
        <ul class=shares>
            {players.into_iter().map(|player| {
                let mods = if player.mods == 1 { "1 random mod".to_string() } else { format!("{} random mods", player.mods) };
                view! {
                    <li class=share>
                        <PlayerFace player=player.clone() />
                        <span><span class=name>{player.name}</span><span class=amount>{mods}</span></span>
                    </li>
                }
            }).collect_view()}
        </ul>
    }
}
