use bamboo_css_macro::css;
use leptos::control_flow::{For, Show};
use leptos::prelude::*;
use leptos::{component, view, IntoView};
use leptos_router::components::A;
use phosphor_leptos::{Icon, IconWeight, CARET_DOWN, CARET_UP, STOP, X};
use serde::Serialize;
use yaminabe_launcher_shared::datamodels::{CloudInstance, InstanceMeta, LaunchAnswers, LaunchMode, LaunchQuestion, SyncChoice};
use yaminabe_launcher_shared::ipc::InstallProgress;
use crate::components::log_viewer::{LogBuffer, LogEntry};
use crate::components::ui::{Button, ButtonVariant, DialogBox, DialogFooter, DialogOverlay};
use crate::ipc;
use crate::signal_ext::HasId;

/// Re-export of the shared wire type under the dock's local name. Keeps the rest
/// of the frontend importing `InstallJob` while making the backend's
/// `InstallProgress` the single source of truth for the schema.
pub type InstallJob = InstallProgress;

/// One launched instance tracked globally so launches survive navigation away
/// from their play page and several can run at once. Plain data held in a single
/// `RwSignal<Vec<_>>`; the app-level event listeners mutate the matching entry
/// as `instance-log` / `instance-process-started` events arrive.
#[derive(Clone)]
pub struct RunningInstance {
    pub id: String,
    pub name: String,
    pub mode: LaunchMode,
    /// This run's log, in a signal of its own so a log line notifies only the
    /// log's readers, not everything that watches the registry. A relaunch gets
    /// a new one.
    pub log: ArcRwSignal<LogBuffer>,
    pub status: RunStatus,
}

impl RunningInstance {
    /// Append a line to this run's log.
    pub fn push_log(&self, line: String) {
        self.log.update(|log| log.push(LogEntry::plain(line)));
    }
}

/// Lifecycle of a launched instance. A sum type so impossible combinations
/// (e.g. "started but not running") can't be represented, and the label / dot
/// mapping lives in one place instead of scattered boolean ladders.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum RunStatus {
    /// Launch requested; libraries/assets resolving, process not yet spawned.
    Preparing,
    /// Not launched yet, as the user has to decide something.
    Held { question: LaunchQuestion, answers: LaunchAnswers },
    /// The Java process has spawned and is running.
    Running,
    /// The process exited (or never started) without an error.
    Stopped,
    /// The launch failed or the run ended with an error.
    Errored(String),
}

impl RunStatus {
    /// A launch is in flight (preparing or running) — don't start another.
    pub fn is_active(&self) -> bool {
        matches!(self, RunStatus::Preparing | RunStatus::Held { .. } | RunStatus::Running)
    }
    /// The process has actually spawned, so it can be stopped.
    pub fn is_stoppable(&self) -> bool {
        matches!(self, RunStatus::Running)
    }
    /// Short status text for the UI.
    pub fn label(&self) -> &'static str {
        match self {
            RunStatus::Preparing => "Preparing…",
            RunStatus::Held { .. } => "Waiting…",
            RunStatus::Running => "Running",
            RunStatus::Stopped => "Stopped",
            RunStatus::Errored(_) => "Error",
        }
    }
}

impl HasId for RunningInstance {
    fn id(&self) -> &str {
        &self.id
    }
}

/// Global registry of launched instances, provided via context by `App`.
pub type RunningRegistry = RwSignal<Vec<RunningInstance>>;

/// Context wrapper for the dock's expanded/collapsed signal. Newtyped so it
/// doesn't collide with other `RwSignal<bool>` values in the context map.
#[derive(Clone, Copy)]
pub struct ActivityDockOpen(pub RwSignal<bool>);

/// Projection of a `RunningInstance` for the dock list, holding only what a row
/// shows.
#[derive(Clone, PartialEq)]
struct RowView {
    id: String,
    name: String,
    status: RunStatus,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LaunchArgs {
    instance_id: String,
    launch_mode: LaunchMode,
    launch_anyway: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PrepareArgs {
    id: String,
    answers: LaunchAnswers,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InstanceArgs {
    instance_id: String,
}

/// Register a fresh run for `inst` (resetting any prior entry for the same id)
/// and spawn the backend launch. Per-line output and the done/started lifecycle
/// flow back through the app-level `instance-log` / `instance-process-started`
/// listeners; only the synchronous IPC rejection is handled here.
pub fn start_launch(registry: RunningRegistry, inst: &InstanceMeta, mode: LaunchMode) {
    // Never spawn a second copy of an instance that's already running. The launch
    // buttons disable themselves for running instances; this is the backstop in
    // case any caller reaches here anyway.
    if registry.with_untracked(|list| list.iter().any(|r| r.id == inst.id && r.status.is_active())) {
        return;
    }
    let entry = RunningInstance {
        id: inst.id.clone(),
        name: inst.name.clone(),
        mode,
        log: ArcRwSignal::new(LogBuffer::default()),
        status: RunStatus::Preparing,
    };
    registry.update(|list| {
        if let Some(existing) = list.iter_mut().find(|r| r.id == entry.id) {
            *existing = entry;
        } else {
            list.push(entry);
        }
    });

    leptos::task::spawn_local(launch_registered(registry, inst.id.clone(), LaunchAnswers::default()));
}

fn push_log(registry: RunningRegistry, id: &str, line: String) {
    registry.with_untracked(|list| {
        if let Some(r) = list.iter().find(|r| r.id == id) {
            r.push_log(line);
        }
    });
}

/// Set the status of the run registered for `id`.
fn set_status(registry: RunningRegistry, id: &str, status: RunStatus) {
    registry.update(|list| {
        if let Some(r) = list.iter_mut().find(|r| r.id == id) {
            r.status = status;
        }
    });
}

/// Run the backend launch for the run registered for `id`, or hold it with a
/// question. `answers` are the user's so far.
async fn launch_registered(registry: RunningRegistry, id: String, answers: LaunchAnswers) {
    let takes_cloud = matches!(answers.keep, Some(SyncChoice::Cloud(_)));
    let launch_anyway = answers.despite_others;
    let args = PrepareArgs { id: id.clone(), answers: answers.clone() };
    match ipc::call::<_, Option<LaunchQuestion>>("prepare_launch", args).await {
        Ok(None) => {}
        Ok(Some(question)) => {
            set_status(registry, &id, RunStatus::Held { question, answers });
            return;
        }
        // Not with the version that the user chose to replace.
        Err(e) if takes_cloud => {
            push_log(registry, &id, format!("Not launched: the other version could not be downloaded. {e}"));
            set_status(registry, &id, RunStatus::Errored(e));
            return;
        }
        // As without a connection, which must not keep anyone from playing.
        Err(e) => push_log(registry, &id, format!(
            "warning: could not get a newer version of this instance, so this computer's is launched: {e}"
        )),
    }
    let args = registry.with_untracked(|list| {
        list.iter().find(|r| r.id == id).map(|r| LaunchArgs {
            instance_id: r.id.clone(),
            launch_mode: r.mode,
            launch_anyway,
        })
    });
    let Some(args) = args else { return };
    if let Err(e) = ipc::call::<_, ()>("launch_instance", args).await {
        registry.update(|list| {
            if let Some(r) = list.iter_mut().find(|r| r.id == id) {
                r.push_log(format!("[launch_instance failed] {e}"));
                r.status = RunStatus::Errored(e);
            }
        });
    }
}

/// Mark `id` as just played in the in-session instance list, so anything ordered
/// by `last_played` reorders at once. The backend writes the authoritative stamp
/// during launch; mirroring it here avoids a re-fetch that would race that write,
/// and the persisted value is read back on the next start.
pub fn note_played(instances: RwSignal<Vec<InstanceMeta>>, id: &str) {
    let now = js_sys::Date::now() as i64;
    instances.update(|list| {
        if let Some(instance) = list.iter_mut().find(|i| i.id == id) {
            instance.last_played = Some(now);
        }
    });
}

/// Terminate a running instance via the backend. IPC failures are appended to
/// that instance's log buffer so they surface in the viewer.
pub fn stop_instance(registry: RunningRegistry, id: String) {
    leptos::task::spawn_local(async move {
        if let Err(e) = ipc::call::<_, ()>("kill_instance", InstanceArgs { instance_id: id.clone() }).await {
            registry.with_untracked(|list| {
                if let Some(r) = list.iter().find(|r| r.id == id) {
                    r.push_log(format!("[kill_instance failed] {e}"));
                }
            });
        }
    });
}

/// How long ago `seen` was, in words.
pub fn ago(seen: i64) -> String {
    match ((js_sys::Date::now() as i64 - seen) / 60_000).max(0) {
        0 => "less than a minute ago".to_string(),
        1 => "a minute ago".to_string(),
        minutes @ 2..120 => format!("{minutes} minutes ago"),
        minutes @ 120..2880 => format!("{} hours ago", minutes / 60),
        minutes => format!("{} days ago", minutes / 1440),
    }
}

/// The first names of a list that can be long.
fn listed(names: &[String]) -> String {
    const SHOWN: usize = 8;
    let shown = names.iter().take(SHOWN).cloned().collect::<Vec<_>>().join(", ");
    match names.len().saturating_sub(SHOWN) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

/// Asks what a held launch waits for, such as whether to play although another
/// computer seems to run the instance, or which version to keep. One at a time.
#[component]
pub fn LaunchQuestionDialog(registry: RunningRegistry) -> impl IntoView {
    let held = Memo::new(move |_| {
        registry.with(|list| {
            list.iter().find_map(|r| match &r.status {
                RunStatus::Held { question, answers } => {
                    Some((r.id.clone(), r.name.clone(), question.clone(), answers.clone()))
                }
                _ => None,
            })
        })
    });
    let cancel = move |_| {
        let Some((id, _, question, _)) = held.get_untracked() else { return };
        push_log(registry, &id, match question {
            LaunchQuestion::LinksFound(_) => "Not launched: links in its folder have to be checked.".to_string(),
            LaunchQuestion::RunningElsewhere(marker) => format!("Not launched: it is running on {}.", marker.computer),
            LaunchQuestion::UploadingElsewhere(marker) => {
                format!("Not launched: {} has not finished uploading it.", marker.computer)
            }
            LaunchQuestion::MaybeRunning => "Not launched: its last game may still be running.".to_string(),
            LaunchQuestion::ModsMissing(_) => {
                "Not launched: mods are missing. You can add them in the instance's Mods tab.".to_string()
            }
            LaunchQuestion::PackMissing => "Not launched: a part of the modpack is missing.".to_string(),
            LaunchQuestion::Conflict(_) => "Not launched: no version was chosen.".to_string(),
        });
        set_status(registry, &id, RunStatus::Stopped);
    };
    let go_on = move |id: &str, answers: LaunchAnswers| {
        set_status(registry, id, RunStatus::Preparing);
        leptos::task::spawn_local(launch_registered(registry, id.to_string(), answers));
    };
    let title = css! {
        margin: 0 0 8px 0;
        font-size: 1.1rem;
        font-weight: 600;
    };
    let text = css! {
        margin: 0;
        font-size: 0.9rem;
        opacity: 0.7;
        line-height: 1.5;
    };
    let versions = css! {
        display: flex;
        flex-direction: column;
        gap: 8px;
    };

    let cancel_or = move |id: String, label: &'static str, answers: LaunchAnswers| view! {
        <DialogFooter>
            <Button variant=ButtonVariant::Secondary on_click=Callback::new(cancel)>
                "Cancel"
            </Button>
            <Button variant=ButtonVariant::Primary on_click=Callback::new(move |_| go_on(&id, answers.clone()))>
                {label}
            </Button>
        </DialogFooter>
    };
    let conflict = move |id: String, cloud: Vec<CloudInstance>, answers: LaunchAnswers| {
        let version = move |label: String, keep: SyncChoice| {
            let (id, answers) = (id.clone(), LaunchAnswers { keep: Some(keep), ..answers.clone() });
            view! {
                <Button
                    variant=ButtonVariant::Secondary
                    on_click=Callback::new(move |_| go_on(&id, answers.clone()))
                >
                    {label}
                </Button>
            }
        };
        let here = version("Keep this computer's".to_string(), SyncChoice::Here(cloud.clone()));
        let others = cloud.into_iter().map(|cloud| {
            let label = format!("Keep the one from {}, {}", cloud.synced_by, ago(cloud.synced_at));
            version(label, SyncChoice::Cloud(cloud))
        }).collect_view();
        view! {
            <div class=versions>{here}{others}</div>
            <DialogFooter>
                <Button variant=ButtonVariant::Secondary on_click=Callback::new(cancel)>
                    "Cancel"
                </Button>
            </DialogFooter>
        }
    };
    move || held.get().map(|(id, name, question, answers)| {
        // By the time of these two the chosen version is here. Asked for again, it
        // would keep a launch without a connection from going on.
        let answers = match question {
            LaunchQuestion::ModsMissing(_) | LaunchQuestion::PackMissing => LaunchAnswers { keep: None, ..answers },
            _ => answers,
        };
        let (heading, about, answers) = match question {
            LaunchQuestion::LinksFound(links) => (
                "Did you make these links?",
                format!(
                    "The folder of \"{name}\" has links to other folders: {}. A mod may have left them while the \
                     sandbox of 2.0.0-beta.1 was on, to get at files outside. Cancel and delete each one that you \
                     did not make. This deletes only the link. Go on once all that are left are yours.",
                    listed(&links),
                ),
                cancel_or(id, "They are mine, launch", LaunchAnswers { links_checked: true, ..answers }).into_any(),
            ),
            LaunchQuestion::RunningElsewhere(marker) => (
                "Running on another computer",
                format!(
                    "\"{name}\" was running on {} {}, and may still be, even if that \
                     computer is asleep. Or it could not upload what changed yet. Playing it here at the same time \
                     makes two versions of its world that cannot be merged, \
                     and progress in one of them can be lost.",
                    marker.computer,
                    ago(marker.seen),
                ),
                cancel_or(id, "Launch anyway", LaunchAnswers { despite_others: true, ..answers }).into_any(),
            ),
            LaunchQuestion::UploadingElsewhere(marker) => (
                "Not uploaded yet",
                format!(
                    "{} began to upload \"{name}\" {}, and has not finished. Wait a moment and launch \
                     it again. If that computer is off or offline, start the launcher there and \
                     sync the instance first. Playing now starts from the older version, and progress \
                     in one of the two can be lost.",
                    marker.computer,
                    ago(marker.seen),
                ),
                cancel_or(id, "Launch anyway", LaunchAnswers { despite_others: true, ..answers }).into_any(),
            ),
            LaunchQuestion::Conflict(cloud) => (
                "Which version do you want to play?",
                format!(
                    "\"{name}\" has changed both here and on another computer. If you keep the \
                     other one, this computer's is saved in .launcher/sync-backup until the next \
                     download. If you keep this one, Google Drive holds the other until the next upload."
                ),
                conflict(id, cloud, answers).into_any(),
            ),
            LaunchQuestion::MaybeRunning => (
                "Is the game closed?",
                format!(
                    "It cannot be told whether the last game of \"{name}\" still runs on this computer. Syncing or \
                     playing it meanwhile can damage its worlds. Look for its window, and close it first."
                ),
                cancel_or(id, "It is closed, launch", LaunchAnswers { game_ended: true, ..answers }).into_any(),
            ),
            LaunchQuestion::ModsMissing(mods) => (
                "Mods are missing",
                format!(
                    "These mods of \"{name}\" could not be downloaded: {}. You can add them in the instance's \
                     Mods tab. If you play without them, its worlds can lose what these mods added.",
                    listed(&mods),
                ),
                cancel_or(id, "Play without them", LaunchAnswers { without_mods: true, ..answers }).into_any(),
            ),
            LaunchQuestion::PackMissing => (
                "A part of the modpack is missing",
                format!(
                    "The mods of \"{name}\" are here, but the rest of its modpack could not be downloaded, such as \
                     scripts that add items. Cancel and launch it again to retry. If you play now, its worlds can \
                     lose what is missing."
                ),
                cancel_or(id, "Play anyway", LaunchAnswers { without_pack: true, ..answers }).into_any(),
            ),
        };
        view! {
            <DialogOverlay>
                <DialogBox>
                    <div>
                        <p class=title>{heading}</p>
                        <p class=text>{about}</p>
                    </div>
                    {answers}
                </DialogBox>
            </DialogOverlay>
        }
    })
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "instance" } else { "instances" }
}

/// Floating bottom-right dock that surfaces both install pipelines and launched
/// instances. Collapsed it is a small summary pill; expanded it lists each
/// installing job (with a progress bar) and running instance (linking to its
/// play page, with Stop / dismiss controls).
#[component]
pub fn ActivityDock(
    jobs: RwSignal<Vec<InstallJob>>,
    registry: RunningRegistry,
    expanded: RwSignal<bool>,
) -> impl IntoView {
    let installing_active = Signal::derive(move || {
        jobs.with(|l| l.iter().filter(|j| !j.done && j.error.is_none()).count())
    });
    let running_active = Signal::derive(move || {
        registry.with(|l| l.iter().filter(|r| r.status.is_active()).count())
    });
    let total = Signal::derive(move || jobs.with(|l| l.len()) + registry.with(|l| l.len()));
    let has_settled = Signal::derive(move || {
        jobs.with(|l| l.iter().any(|j| j.done || j.error.is_some()))
            || registry.with(|l| l.iter().any(|r| !r.status.is_active()))
    });

    // A `BadgeIconButton` on the page holds this corner, so the dock moves up
    // by its 56px plus a 16px gap.
    let dock_root = css! {
        position: fixed;
        right: 24px;
        bottom: 116px;
        z-index: 100;
        body:has([data-floating-action]) & { bottom: 188px; }
    };
    let pill = css! {
        display: flex;
        align-items: center;
        gap: 14px;
        min-width: 210px;
        padding: 12px 14px;
        background-color: var(--primary-color);
        border: 1px solid var(--tertiary-color);
        border-radius: 12px;
        box-shadow: 0 6px 24px rgb(0 0 0 / 0.22);
        cursor: pointer;
        transition: background-color 0.15s ease, transform 0.15s ease;
        &:hover { background-color: var(--secondary-color); transform: translateY(-2px); }
    };
    let pill_lines = css! {
        flex: 1;
        display: flex;
        flex-direction: column;
        gap: 6px;
    };
    let pill_line = css! {
        display: flex;
        align-items: center;
        gap: 8px;
        font-size: 0.85rem;
        font-weight: 500;
    };
    let pill_line_muted = css! {
        font-size: 0.85rem;
        opacity: 0.5;
    };
    let caret_hint = css! {
        flex-shrink: 0;
        display: flex;
        opacity: 0.5;
    };

    let card = css! {
        width: 280px;
        max-height: 380px;
        display: flex;
        flex-direction: column;
        overflow: hidden;
        background-color: var(--primary-color);
        border: 1px solid var(--tertiary-color);
        border-radius: 12px;
        box-shadow: 0 8px 28px rgb(0 0 0 / 0.26);
    };
    let card_header = css! {
        display: flex;
        align-items: center;
        justify-content: space-between;
        padding: 12px 14px;
        border-bottom: 1px solid var(--secondary-color);
        flex-shrink: 0;
    };
    let card_title = css! {
        font-size: 0.8rem;
        font-weight: 600;
        letter-spacing: 0.5px;
        text-transform: uppercase;
        opacity: 0.7;
    };
    let icon_btn = css! {
        display: flex;
        background: none;
        border: none;
        cursor: pointer;
        color: var(--text-color);
        opacity: 0.55;
        padding: 2px;
        line-height: 1;
        transition: opacity 0.12s ease;
        &:hover { opacity: 1; }
    };
    let card_body = css! {
        flex: 1;
        overflow-y: auto;
        scrollbar-width: thin;
        scrollbar-color: var(--secondary-color) transparent;
        padding: 6px 0;
    };

    let row_install = css! {
        display: flex;
        align-items: flex-start;
        gap: 10px;
        padding: 9px 14px;
        border-bottom: 1px solid var(--secondary-color);
        &:last-child { border-bottom: none; }
    };
    let row_run = css! {
        display: flex;
        align-items: center;
        gap: 10px;
        padding: 9px 14px;
        border-bottom: 1px solid var(--secondary-color);
        &:last-child { border-bottom: none; }
    };
    let row_main = css! {
        flex: 1;
        min-width: 0;
        display: flex;
        flex-direction: column;
        gap: 6px;
    };
    let row_top = css! {
        display: flex;
        align-items: center;
        gap: 8px;
    };
    let row_sub = css! {
        display: flex;
        flex-direction: column;
        gap: 5px;
    };
    let row_link = css! {
        flex: 1;
        min-width: 0;
        text-decoration: none;
        color: inherit;
    };
    let name_install = css! {
        flex: 1;
        min-width: 0;
        font-size: 0.875rem;
        font-weight: 600;
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    };
    let name_class = css! {
        font-size: 0.875rem;
        font-weight: 600;
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    };
    let status_class = css! {
        font-size: 0.75rem;
        opacity: 0.55;
        margin-top: 2px;
    };
    let step_text = css! {
        font-size: 0.75rem;
        opacity: 0.55;
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    };
    let err_text = css! {
        font-size: 0.75rem;
        color: #c0392b;
    };
    let progress_track = css! {
        position: relative;
        height: 4px;
        border-radius: 999px;
        background-color: rgb(59 130 246 / 0.18);
        overflow: hidden;
    };
    let progress_fill = css! {
        position: absolute;
        inset: 0;
        border-radius: 999px;
        background-color: #3b82f6;
        animation: pulse 1.2s ease-in-out infinite;
    };

    let mini_dot_blue = css! {
        flex-shrink: 0;
        width: 8px;
        height: 8px;
        border-radius: 50%;
        background-color: #3b82f6;
        animation: pulse 1.2s ease-in-out infinite;
    };
    let dot_running = css! {
        flex-shrink: 0;
        width: 8px;
        height: 8px;
        border-radius: 50%;
        background-color: #3a9e5f;
        animation: pulse 1.2s ease-in-out infinite;
    };
    let dot_preparing = css! {
        flex-shrink: 0;
        width: 8px;
        height: 8px;
        border-radius: 50%;
        background-color: #d4a017;
    };
    let dot_stopped = css! {
        flex-shrink: 0;
        width: 8px;
        height: 8px;
        border-radius: 50%;
        background-color: var(--text-color);
        opacity: 0.4;
    };
    let dot_error = css! {
        flex-shrink: 0;
        width: 8px;
        height: 8px;
        border-radius: 50%;
        background-color: #c0392b;
    };

    let stop_btn = css! {
        flex-shrink: 0;
        display: flex;
        align-items: center;
        background: none;
        border: 1px solid #c0392b;
        color: #c0392b;
        border-radius: 6px;
        padding: 3px 6px;
        cursor: pointer;
        transition: background-color 0.12s ease;
        &:hover { background-color: rgb(192 57 43 / 0.12); }
    };
    let dismiss_btn = css! {
        flex-shrink: 0;
        display: flex;
        background: none;
        border: none;
        cursor: pointer;
        color: var(--text-color);
        opacity: 0.4;
        padding: 0;
        line-height: 1;
        transition: opacity 0.12s ease;
        &:hover { opacity: 0.85; }
    };
    let card_footer = css! {
        padding: 8px 12px;
        border-top: 1px solid var(--secondary-color);
        flex-shrink: 0;
    };
    let clear_btn = css! {
        width: 100%;
        background: none;
        border: 1px solid var(--secondary-color);
        border-radius: 6px;
        padding: 6px 0;
        font-size: 0.78rem;
        font-family: inherit;
        color: var(--text-color);
        opacity: 0.6;
        cursor: pointer;
        transition: background-color 0.12s ease, opacity 0.12s ease;
        &:hover { background-color: var(--secondary-color); opacity: 1; }
    };

    view! {
        <Show when=move || { total.get() > 0 }>
            <div class=dock_root>
                <Show
                    when=move || expanded.get()
                    fallback=move || view! {
                        <div class=pill on:click=move |_| expanded.set(true)>
                            <div class=pill_lines>
                                <Show when=move || { installing_active.get() > 0 }>
                                    <div class=pill_line>
                                        <span class=mini_dot_blue></span>
                                        <span>
                                            {move || format!(
                                                "Installing {} {}…",
                                                installing_active.get(),
                                                plural(installing_active.get()),
                                            )}
                                        </span>
                                    </div>
                                </Show>
                                <Show when=move || { running_active.get() > 0 }>
                                    <div class=pill_line>
                                        <span class=dot_running></span>
                                        <span>
                                            {move || format!(
                                                "Running {} {}…",
                                                running_active.get(),
                                                plural(running_active.get()),
                                            )}
                                        </span>
                                    </div>
                                </Show>
                                <Show when=move || installing_active.get() == 0 && running_active.get() == 0>
                                    <span class=pill_line_muted>"Recent activity"</span>
                                </Show>
                            </div>
                            <span class=caret_hint>
                                <Icon icon=CARET_UP size="16px" weight=IconWeight::Regular />
                            </span>
                        </div>
                    }
                >
                    <div class=card>
                        <div class=card_header>
                            <span class=card_title>"Activity"</span>
                            <button class=icon_btn on:click=move |_| expanded.set(false)>
                                <Icon icon=CARET_DOWN size="16px" weight=IconWeight::Regular />
                            </button>
                        </div>

                        <div class=card_body>
                            <For
                                each=move || jobs.get()
                                key=|j| j.id.clone()
                                children=move |job: InstallJob| {
                                    let job_id = StoredValue::new(job.id.clone());
                                    let current = Signal::derive(move || {
                                        jobs.get().into_iter().find(|j| j.id == job_id.get_value())
                                    });
                                    let name_text = move || current.get().map(|j| j.name).unwrap_or_default();
                                    let is_settled = move || current.get()
                                        .map(|j| j.done || j.error.is_some())
                                        .unwrap_or(false);
                                    let sub = move || match current.get() {
                                        Some(j) if j.error.is_some() =>
                                            view! { <span class=err_text>{j.error.unwrap_or_default()}</span> }.into_any(),
                                        Some(j) if j.done =>
                                            view! { <span class=step_text>{j.step}</span> }.into_any(),
                                        Some(j) =>
                                            view! {
                                                <div class=row_sub>
                                                    <div class=progress_track><span class=progress_fill></span></div>
                                                    <span class=step_text>{j.step}</span>
                                                </div>
                                            }.into_any(),
                                        None => view! { <span></span> }.into_any(),
                                    };
                                    view! {
                                        <div class=row_install>
                                            <div class=row_main>
                                                <div class=row_top>
                                                    <span class=name_install>{name_text}</span>
                                                    <Show when=is_settled>
                                                        <button
                                                            class=dismiss_btn
                                                            on:click=move |_| {
                                                                let id = job_id.get_value();
                                                                jobs.update(move |l| l.retain(|j| j.id != id));
                                                            }
                                                        >
                                                            <Icon icon=X size="14px" weight=IconWeight::Regular />
                                                        </button>
                                                    </Show>
                                                </div>
                                                {sub}
                                            </div>
                                        </div>
                                    }
                                }
                            />
                            <For
                                each=move || registry.with(|l| {
                                    l.iter().map(|r| RowView {
                                        id: r.id.clone(),
                                        name: r.name.clone(),
                                        status: r.status.clone(),
                                    }).collect::<Vec<_>>()
                                })
                                key=|r| (r.id.clone(), r.status.clone())
                                children=move |r: RowView| {
                                    let id_stop = r.id.clone();
                                    let id_dismiss = r.id.clone();
                                    let href = format!("/library/{}/play", r.id);
                                    let settled = !r.status.is_active();
                                    let can_stop = r.status.is_stoppable();
                                    let status = r.status.label();
                                    let dot = match &r.status {
                                        RunStatus::Errored(_) => dot_error,
                                        RunStatus::Running => dot_running,
                                        RunStatus::Preparing | RunStatus::Held { .. } => dot_preparing,
                                        RunStatus::Stopped => dot_stopped,
                                    };
                                    view! {
                                        <div class=row_run>
                                            <span class=dot></span>
                                            <A href=href attr:class=row_link>
                                                <div class=name_class>{r.name.clone()}</div>
                                                <div class=status_class>{status}</div>
                                            </A>
                                            {can_stop.then(move || view! {
                                                <button
                                                    class=stop_btn
                                                    title="Stop"
                                                    on:click=move |_| stop_instance(registry, id_stop.clone())
                                                >
                                                    <Icon icon=STOP size="14px" weight=IconWeight::Fill />
                                                </button>
                                            })}
                                            {settled.then(move || view! {
                                                <button
                                                    class=dismiss_btn
                                                    on:click=move |_| {
                                                        let id = id_dismiss.clone();
                                                        registry.update(|l| l.retain(|x| x.id != id));
                                                    }
                                                >
                                                    <Icon icon=X size="14px" weight=IconWeight::Regular />
                                                </button>
                                            })}
                                        </div>
                                    }
                                }
                            />
                        </div>

                        <Show when=move || has_settled.get()>
                            <div class=card_footer>
                                <button
                                    class=clear_btn
                                    on:click=move |_| {
                                        jobs.update(|l| l.retain(|j| !j.done && j.error.is_none()));
                                        registry.update(|l| l.retain(|r| r.status.is_active()));
                                    }
                                >
                                    "Clear finished"
                                </button>
                            </div>
                        </Show>
                    </div>
                </Show>
            </div>
        </Show>
    }
}
