use std::collections::HashMap;

use bamboo_css_macro::css;
use js_sys::Date;
use leptos::prelude::*;
use leptos::{component, view, IntoView};
use leptos_router::hooks::use_navigate;
use yaminabe_launcher_shared::datamodels::PlaySession;

use crate::components::pagination::Pagination;
use crate::components::ui::{Button, ButtonVariant, DialogBox, DialogFooter, DialogOverlay, SegmentedControl};
use crate::ipc;
use crate::pages::scroll_to_top;
use crate::play_time::play_time_text;

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// How many sessions one page of the list has.
const PAGE: usize = 15;

/// A day or month of the chart.
#[derive(Clone, PartialEq)]
struct Bucket {
    from: i64,
    to: i64,
    name: String,
}

/// The days or months of a `range`, the current one last. "All time" begins with `first`.
fn buckets(range: &str, first: i64) -> Vec<Bucket> {
    let now = Date::new_0();
    let (year, month, day) = (now.get_full_year(), now.get_month() as i32, now.get_date() as i32);
    let by_month = range == "all";
    // A month or day out of range leads into another year or month.
    let start = |ago: i32| match by_month {
        true => Date::new_with_year_month_day(year, month - ago, 1),
        false => Date::new_with_year_month_day(year, month, day - ago),
    };
    let count = match range {
        "week" => 7,
        "month" => 30,
        _ => {
            let first = Date::new(&(first as f64).into());
            let months = (year as i32 - first.get_full_year() as i32) * 12 + month - first.get_month() as i32 + 1;
            months.max(12)
        }
    };
    (0..count).rev().map(|ago| {
        let date = start(ago);
        let name = MONTHS[date.get_month() as usize % 12];
        Bucket {
            from: date.get_time() as i64,
            to: start(ago - 1).get_time() as i64,
            name: if by_month {
                format!("{name} {}", date.get_full_year())
            } else {
                format!("{name} {}", date.get_date())
            },
        }
    }).collect()
}

/// The time between two lines of the chart, of which there are two above its ground.
fn line_step(longest: u64) -> u64 {
    const STEPS: [u64; 8] = [5, 15, 30, 60, 120, 240, 360, 720];
    let mut step = STEPS.map(|minutes| minutes * 60_000).into_iter().find(|step| step * 2 >= longest).unwrap_or(720 * 60_000);
    while step * 2 < longest {
        step *= 2;
    }
    step
}

/// The instances of `sessions` by how long they were played from `from` on.
fn by_instance(sessions: &[PlaySession], from: i64) -> Vec<(String, u64)> {
    let mut played: HashMap<&str, (String, u64)> = HashMap::new();
    for session in sessions {
        let entry = played.entry(&session.instance_id).or_default();
        // The newest name, as they are in the order they were played.
        entry.0 = session.name.clone();
        entry.1 += session.within(from, i64::MAX);
    }
    let mut list: Vec<_> = played.into_values().collect();
    list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    list
}

fn start_text(started: i64) -> String {
    let date = Date::new(&(started as f64).into());
    let month = MONTHS[date.get_month() as usize % 12];
    format!("{month} {}, {} {:02}:{:02}", date.get_date(), date.get_full_year(), date.get_hours(), date.get_minutes())
}

/// What was recorded of the games on this computer.
#[component]
pub fn StatisticsPage() -> impl IntoView {
    scroll_to_top();
    let navigate = use_navigate();
    let sessions: RwSignal<Option<Result<Vec<PlaySession>, String>>> = RwSignal::new(None);
    let load = move || leptos::task::spawn_local(async move {
        let loaded = ipc::call_noargs::<Vec<PlaySession>>("get_play_sessions").await;
        sessions.try_set(Some(loaded));
    });
    load();

    let asks_delete = RwSignal::new(false);
    let delete_error: RwSignal<Option<String>> = RwSignal::new(None);
    let delete = Callback::new(move |_| {
        leptos::task::spawn_local(async move {
            match ipc::call_noargs::<()>("delete_play_sessions").await {
                Ok(()) => {
                    asks_delete.try_set(false);
                    sessions.try_set(Some(Ok(Vec::new())));
                }
                Err(e) => { delete_error.try_set(Some(e)); }
            }
        });
    });
    let hint = css! {
        opacity: 0.7;
        font-size: 0.9rem;
        max-width: 65ch;
    };
    let problem = css! {
        font-size: 0.85rem;
        color: #c0392b;
    };

    view! {
        <Button
            variant=ButtonVariant::Text
            style="margin-bottom: 24px;"
            on_click=Callback::new(move |_| navigate("/settings", Default::default()))
        >
            "← Back to Settings"
        </Button>
        <h1>"# Statistics"</h1>
        {move || match sessions.get() {
            None => view! { <p class=hint>"Loading…"</p> }.into_any(),
            Some(Err(e)) => view! {
                <p class=hint>{format!("The records could not be read. {e}")}</p>
                <div style="margin-top: 20px;"><DeleteButton asks=asks_delete /></div>
            }.into_any(),
            Some(Ok(list)) if list.is_empty() => view! {
                <p class=hint>"Nothing is recorded. While \"Record statistics\" is on in the settings, each game shows here once it has ended."</p>
            }.into_any(),
            Some(Ok(list)) => view! {
                <Records sessions=list />
                <div style="margin-top: 40px;"><DeleteButton asks=asks_delete /></div>
            }.into_any(),
        }}
        <Show when=move || asks_delete.get()>
            <DialogOverlay>
                <DialogBox>
                    <div>
                        <h2 style="font-size: 1.2rem;">"Delete all records?"</h2>
                        <p class=hint>"This cannot be undone. The total play time of each instance stays."</p>
                        {move || delete_error.get().map(|e| view! { <p class=problem>{e}</p> })}
                    </div>
                    <DialogFooter>
                        <Button variant=ButtonVariant::Secondary on_click=Callback::new(move |_| asks_delete.set(false))>
                            "Cancel"
                        </Button>
                        <Button variant=ButtonVariant::Danger on_click=delete>"Delete"</Button>
                    </DialogFooter>
                </DialogBox>
            </DialogOverlay>
        </Show>
    }
}

#[component]
fn DeleteButton(asks: RwSignal<bool>) -> impl IntoView {
    view! {
        <Button variant=ButtonVariant::Secondary on_click=Callback::new(move |_| asks.set(true))>
            "Delete all records"
        </Button>
    }
}

/// The records of a time that the user chooses.
#[component]
fn Records(sessions: Vec<PlaySession>) -> impl IntoView {
    let first = sessions.iter().map(|s| s.started).min().unwrap_or_default();
    let all = StoredValue::new(sessions);
    let range = RwSignal::new("month".to_string());
    let page = RwSignal::new(0);
    let shown = Memo::new(move |_| {
        let buckets = buckets(&range.get(), first);
        // All of them also if the clock was wrong once.
        let from = if range.get() == "all" { i64::MIN } else { buckets[0].from };
        let sessions: Vec<PlaySession> = all.with_value(|all| {
            all.iter().filter(|s| s.within(from, i64::MAX) > 0).cloned().collect()
        });
        (buckets, from, sessions)
    });

    let section = css! {
        margin-top: 40px;
        & h2 { font-size: 1.2rem; margin: 0 0 16px 0; }
    };
    let totals = css! {
        display: flex;
        flex-wrap: wrap;
        gap: 12px 48px;
        margin: 28px 0 0 0;
        & dt { font-size: 0.84rem; opacity: 0.7; }
        & dd { margin: 2px 0 0 0; font-size: 1.25rem; font-weight: 600; }
    };
    let rank = css! {
        display: grid;
        grid-template-columns: minmax(120px, 240px) 1fr 110px;
        align-items: center;
        gap: 16px;
        padding: 7px 0;
        font-size: 0.9rem;
    };
    let rank_name = css! {
        white-space: nowrap;
        overflow: hidden;
        text-overflow: ellipsis;
    };
    let rank_bar = css! {
        height: 10px;
        min-width: 2px;
        border-radius: 0 4px 4px 0;
        background-color: #3a9e5f;
    };
    let amount = css! {
        text-align: right;
        font-variant-numeric: tabular-nums;
    };
    let table = css! {
        width: 100%;
        border-collapse: collapse;
        font-size: 0.9rem;
        & th { text-align: left; font-size: 0.84rem; font-weight: 600; opacity: 0.7; padding: 0 16px 8px 0; }
        & td { border-top: 1px solid var(--secondary-color); padding: 9px 16px 9px 0; overflow-wrap: anywhere; }
        & th:last-child, & td:last-child { text-align: right; padding-right: 0; }
        & td { font-variant-numeric: tabular-nums; }
    };
    let none = css! {
        margin-top: 28px;
        opacity: 0.7;
        font-size: 0.9rem;
    };
    let last_page = Signal::derive(move || shown.with(|(_, _, sessions)| sessions.len().saturating_sub(1) / PAGE));

    view! {
        <div style="max-width: 420px;">
            <SegmentedControl
                items=vec![("week", "Last 7 days"), ("month", "Last 30 days"), ("all", "All time")]
                selected=range
                on_change=Callback::new(move |chosen| {
                    page.set(0);
                    range.set(chosen);
                })
            />
        </div>
        {move || {
            let (buckets, from, sessions) = shown.get();
            if sessions.is_empty() {
                return view! { <p class=none>"Nothing was played in this time."</p> }.into_any();
            }
            let played: u64 = sessions.iter().map(|s| s.within(from, i64::MAX)).sum();
            let longest = sessions.iter().map(|s| s.play_ms).max().unwrap_or_default();
            let ranking = by_instance(&sessions, from);
            let most = ranking[0].1.max(1);
            view! {
                <dl class=totals>
                    <div><dt>"Play time"</dt><dd>{play_time_text(played)}</dd></div>
                    <div><dt>"Times played"</dt><dd>{sessions.len()}</dd></div>
                    <div><dt>"Longest time"</dt><dd>{play_time_text(longest)}</dd></div>
                </dl>
                <section class=section>
                    <h2>{if range.get_untracked() == "all" { "Play time per month" } else { "Play time per day" }}</h2>
                    <PlayChart buckets=buckets sessions=sessions />
                </section>
                <section class=section>
                    <h2>"Instances"</h2>
                    {ranking.into_iter().map(|(name, played)| view! {
                        <div class=rank>
                            <span class=rank_name title=name.clone()>{name.clone()}</span>
                            <div><div class=rank_bar style=format!("width: {}%", played * 100 / most)></div></div>
                            <span class=amount>{play_time_text(played)}</span>
                        </div>
                    }).collect_view()}
                </section>
            }.into_any()
        }}
        <Show when=move || shown.with(|(_, _, sessions)| !sessions.is_empty())>
            <section class=section>
                <h2>"Each time played"</h2>
                <table class=table>
                    <thead><tr><th>"Started"</th><th>"Instance"</th><th>"Play time"</th></tr></thead>
                    <tbody>
                        {move || shown.with(|(_, _, sessions)| {
                            sessions.iter().rev().skip(page.get() * PAGE).take(PAGE).map(|session| view! {
                                <tr>
                                    <td>{start_text(session.started)}</td>
                                    <td>{session.name.clone()}</td>
                                    <td>{play_time_text(session.play_ms)}</td>
                                </tr>
                            }).collect_view()
                        })}
                    </tbody>
                </table>
                <Show when=move || { last_page.get() > 0 }>
                    <Pagination
                        current=page.into()
                        last_page=last_page
                        is_loading=Signal::derive(|| false)
                        on_change=Callback::new(move |chosen| page.set(chosen))
                    />
                </Show>
            </section>
        </Show>
    }
}

/// A bar for each day or month. Its time shows on hover, and the list below has them all.
#[component]
fn PlayChart(buckets: Vec<Bucket>, sessions: Vec<PlaySession>) -> impl IntoView {
    let times: Vec<u64> =
        buckets.iter().map(|b| sessions.iter().map(|s| s.within(b.from, b.to)).sum()).collect();
    let step = line_step(times.iter().copied().max().unwrap_or_default());
    let label_every = buckets.len().div_ceil(7);
    let last = buckets.len() - 1;

    let chart = css! {
        display: grid;
        grid-template-columns: 56px 1fr;
        height: 200px;
        margin-bottom: 32px;
    };
    let scale = css! {
        position: relative;
        font-size: 0.78rem;
        opacity: 0.7;
        & span { position: absolute; right: 10px; transform: translateY(-50%); white-space: nowrap; }
    };
    let plot = css! {
        position: relative;
        display: flex;
        border-bottom: 1px solid var(--tertiary-color);
    };
    let line = css! {
        position: absolute;
        left: 0;
        right: 0;
        border-top: 1px solid var(--secondary-color);
    };
    let column = css! {
        position: relative;
        flex: 1;
        min-width: 0;
        display: flex;
        align-items: flex-end;
        justify-content: center;
        & > .bar {
            width: calc(100% - 2px);
            max-width: 24px;
            border-radius: 4px 4px 0 0;
            background-color: #3a9e5f;
        }
        & > .tip {
            display: none;
            position: absolute;
            bottom: calc(100% + 8px);
            z-index: 1;
            padding: 6px 10px;
            border-radius: 6px;
            background-color: var(--text-color);
            color: var(--background-color);
            font-size: 0.8rem;
            white-space: nowrap;
            pointer-events: none;
        }
        &:hover > .tip { display: block; }
        &:hover > .bar { background-color: #2e7d4f; }
        & > .name {
            position: absolute;
            top: calc(100% + 8px);
            font-size: 0.78rem;
            opacity: 0.7;
            white-space: nowrap;
        }
    };

    view! {
        <div class=chart role="img" aria-label="Play time over time, as in the list below">
            <div class=scale>
                <span style="top: 0;">{play_time_text(step * 2)}</span>
                <span style="top: 50%;">{play_time_text(step)}</span>
            </div>
            <div class=plot>
                <div class=line style="top: 0;"></div>
                <div class=line style="top: 50%;"></div>
                {buckets.into_iter().zip(times).enumerate().map(|(i, (bucket, played))| {
                    let height = played as f64 * 100.0 / (step * 2) as f64;
                    let time = if played == 0 { "not played".to_string() } else { play_time_text(played) };
                    view! {
                        <div class=column>
                            {(played > 0).then(|| view! {
                                <div class="bar" style=format!("height: max({height:.1}%, 2px);")></div>
                            })}
                            <span class="tip" style=format!("bottom: calc({height:.1}% + 8px);")>
                                {format!("{}: {time}", bucket.name)}
                            </span>
                            // From the last one back, so that today has its name.
                            {((last - i).is_multiple_of(label_every)).then(|| view! { <span class="name">{bucket.name}</span> })}
                        </div>
                    }
                }).collect_view()}
            </div>
        </div>
    }
}
