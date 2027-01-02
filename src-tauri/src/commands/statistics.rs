use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use log::warn;
use tauri::{AppHandle, Emitter, State};
use yaminabe_launcher_shared::datamodels::{InstanceMeta, PlaySession, Sleep};
use yaminabe_launcher_shared::error::Error;
use yaminabe_launcher_shared::ipc::{EVT_PLAYED, PlayTime};

use crate::commands::instance::instance_meta_file;
use crate::commands::launch::now_ms;
use crate::json::{read_json, read_json_or_default, remove_file, write_json};
use crate::{AppState, play_sessions_path};

/// How often the time of a running game is counted.
const TICK: Duration = Duration::from_secs(30);

/// Held while the sessions are read or changed.
static SESSIONS: Mutex<()> = Mutex::new(());

/// When a game ran, as in a [`PlaySession`].
#[derive(Debug)]
pub struct Played {
    started: i64,
    play_ms: u64,
    slept: Vec<Sleep>,
}

/// Wait for the game to end by `exit`. Also returns when it ran.
pub async fn time_game<T>(exit: impl Future<Output = T>) -> (T, Played) {
    count_ticks(exit, TICK).await
}

async fn count_ticks<T>(exit: impl Future<Output = T>, tick: Duration) -> (T, Played) {
    let mut exit = std::pin::pin!(exit);
    let (mut last, mut last_time) = (Instant::now(), now_ms());
    let mut played = Played { started: last_time, play_ms: 0, slept: Vec::new() };
    loop {
        let ended = tokio::time::timeout(tick, &mut exit).await;
        let (now, time) = (Instant::now(), now_ms());
        // A tick that took much longer was asleep, and is not counted.
        let awake = if now - last > tick * 2 { 0 } else { (now - last).as_millis() as u64 };
        played.play_ms += awake;
        // Also where the first clock stops during sleep, or the time of day was corrected.
        let asleep_from = last_time.saturating_add_unsigned(awake);
        let gap = time - asleep_from;
        if gap > tick.as_millis() as i64 {
            played.slept.push(Sleep { from: asleep_from, to: time });
        } else if gap < -(tick.as_millis() as i64) {
            // The time of day was set back, so it was wrong until now.
            played.started += gap;
            for sleep in &mut played.slept {
                sleep.from += gap;
                sleep.to += gap;
            }
        }
        (last, last_time) = (now, time);
        if let Ok(ended) = ended {
            return (ended, played);
        }
    }
}

/// Add a game that ran as `played` says to the instance's play time, and to the sessions if
/// the user wants these. A failure costs only the record.
// shortcut: a game that outlives a crash of the launcher is not counted, save while it runs if that matters.
pub fn record_play(app: &AppHandle, state: &AppState, instance_dir: &Path, played: Played) {
    let Played { started, play_ms, slept } = played;
    // Held as by a save of the instance's settings, so that neither undoes the other.
    let saving = state.instance_activity.lock().unwrap();
    let added = add_play_time(&instance_meta_file(instance_dir), play_ms);
    drop(saving);
    let recorded = added.and_then(|meta| {
        app.emit(EVT_PLAYED, PlayTime { instance_id: meta.id.clone(), played: meta.played }).ok();
        if !state.settings.read().unwrap().record_statistics {
            return Ok(());
        }
        add_session(play_sessions_path(), PlaySession { instance_id: meta.id, name: meta.name, started, play_ms, slept })
    });
    if let Err(e) = recorded {
        warn!("cannot record the play time of {}: {e}", instance_dir.display());
    }
}

/// Read again here, as the instance's settings can be saved while the game runs.
fn add_play_time(meta_file: &Path, play_ms: u64) -> Result<InstanceMeta, Error> {
    let mut meta: InstanceMeta = read_json(meta_file)?;
    let here = meta.played.entry(crate::computer_id().to_string()).or_default();
    *here = here.saturating_add(play_ms);
    write_json(meta_file, &meta)?;
    Ok(meta)
}

/// Sessions that cannot be read are an error and stay, rather than be replaced.
fn add_session(file: &Path, session: PlaySession) -> Result<(), Error> {
    let _held = SESSIONS.lock().unwrap();
    let mut sessions: Vec<PlaySession> = read_json_or_default(file)?;
    sessions.push(session);
    write_json(file, &sessions)
}

/// Record each game from now on, or stop that. What is recorded stays.
#[tauri::command(async)]
pub fn set_record_statistics(on: bool, state: State<'_, AppState>) -> Result<(), Error> {
    state.change_settings(|settings| settings.record_statistics = on)
}

/// The recorded sessions, oldest first.
#[tauri::command(async)]
pub fn get_play_sessions() -> Result<Vec<PlaySession>, Error> {
    let _held = SESSIONS.lock().unwrap();
    read_json_or_default(play_sessions_path())
}

/// Delete all recorded sessions. The instances keep their total play time.
#[tauri::command(async)]
pub fn delete_play_sessions() -> Result<(), Error> {
    let _held = SESSIONS.lock().unwrap();
    Ok(remove_file(play_sessions_path())?)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{add_play_time, add_session, count_ticks};
    use crate::json::{read_json, write_json};
    use yaminabe_launcher_shared::datamodels::{InstanceMeta, PlaySession};

    #[tokio::test]
    async fn time_asleep_is_not_played() {
        let game = async {
            tokio::time::sleep(Duration::from_millis(700)).await;
            // Nothing runs meanwhile, as while the computer sleeps.
            std::thread::sleep(Duration::from_millis(3000));
            tokio::time::sleep(Duration::from_millis(300)).await;
            "ended"
        };
        let (ended, played) = count_ticks(game, Duration::from_millis(500)).await;
        assert_eq!(ended, "ended");
        assert!(played.play_ms >= 500 && played.play_ms < 2000, "{played:?}");
        let [slept] = played.slept[..] else { panic!("{played:?}") };
        assert!(slept.from >= played.started + 500 && slept.to - slept.from >= 3000, "{played:?}");
    }

    #[test]
    fn games_add_up() {
        let dir = std::env::temp_dir().join(format!("yaminabe-statistics-{}", std::process::id()));
        let (meta, sessions) = (dir.join("instance.json"), dir.join("play_sessions.json"));
        write_json(&meta, &InstanceMeta { id: "1".into(), ..Default::default() }).unwrap();
        add_play_time(&meta, 5).unwrap();
        assert_eq!(add_play_time(&meta, 7).unwrap().play_ms(), 12);

        let session = |started| PlaySession { instance_id: "1".into(), name: "Pack".into(), started, play_ms: 5, slept: vec![] };
        add_session(&sessions, session(1)).unwrap();
        add_session(&sessions, session(2)).unwrap();
        assert_eq!(read_json::<Vec<PlaySession>>(&sessions).unwrap(), [session(1), session(2)]);
        // Damaged ones are not replaced.
        std::fs::write(&sessions, "[{").unwrap();
        add_session(&sessions, session(3)).unwrap_err();
        assert_eq!(std::fs::read_to_string(&sessions).unwrap(), "[{");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
