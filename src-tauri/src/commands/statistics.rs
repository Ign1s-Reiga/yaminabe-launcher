use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use log::warn;
use tauri::{AppHandle, Emitter, State};
use yaminabe_launcher_shared::datamodels::{InstanceMeta, PlaySession};
use yaminabe_launcher_shared::error::Error;
use yaminabe_launcher_shared::ipc::{EVT_PLAYED, PlayTime};

use crate::commands::instance::instance_meta_file;
use crate::json::{read_json, read_json_or_default, remove_file, write_json};
use crate::{AppState, play_sessions_path};

/// How often the time of a running game is counted.
const TICK: Duration = Duration::from_secs(30);

/// Held while the sessions are read or changed.
static SESSIONS: Mutex<()> = Mutex::new(());

/// Wait for the game to end by `exit`. Also returns how long it ran, without the time
/// that the computer slept.
pub async fn time_game<T>(exit: impl Future<Output = T>) -> (T, Duration) {
    count_ticks(exit, TICK).await
}

async fn count_ticks<T>(exit: impl Future<Output = T>, tick: Duration) -> (T, Duration) {
    let mut exit = std::pin::pin!(exit);
    let (mut played, mut last) = (Duration::ZERO, std::time::Instant::now());
    loop {
        let ended = tokio::time::timeout(tick, &mut exit).await;
        let now = std::time::Instant::now();
        // A tick that took much longer was asleep.
        played += (now - last).min(tick * 2);
        last = now;
        if let Ok(ended) = ended {
            return (ended, played);
        }
    }
}

/// Add a game that started at `started` and ran for `played` to the instance's play time, and
/// to the sessions if the user wants these. A failure costs only the record.
// shortcut: a game that outlives a crash of the launcher is not counted, save while it runs if that matters.
pub fn record_play(app: &AppHandle, state: &AppState, instance_dir: &Path, started: i64, played: Duration) {
    let play_ms = played.as_millis() as u64;
    // Held as by a save of the instance's settings, so that neither undoes the other.
    let saving = state.instance_activity.lock().unwrap();
    let added = add_play_time(&instance_meta_file(instance_dir), play_ms);
    drop(saving);
    let recorded = added.and_then(|meta| {
        app.emit(EVT_PLAYED, PlayTime { instance_id: meta.id.clone(), played: meta.played }).ok();
        if !state.settings.read().unwrap().record_statistics {
            return Ok(());
        }
        add_session(play_sessions_path(), PlaySession { instance_id: meta.id, name: meta.name, started, play_ms })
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
            tokio::time::sleep(Duration::from_millis(300)).await;
            // Nothing runs meanwhile, as while the computer sleeps.
            std::thread::sleep(Duration::from_millis(2000));
            "ended"
        };
        let (ended, played) = count_ticks(game, Duration::from_millis(100)).await;
        assert_eq!(ended, "ended");
        assert!(played >= Duration::from_millis(150) && played < Duration::from_millis(1500), "{played:?}");
    }

    #[test]
    fn games_add_up() {
        let dir = std::env::temp_dir().join(format!("yaminabe-statistics-{}", std::process::id()));
        let (meta, sessions) = (dir.join("instance.json"), dir.join("play_sessions.json"));
        write_json(&meta, &InstanceMeta { id: "1".into(), ..Default::default() }).unwrap();
        add_play_time(&meta, 5).unwrap();
        assert_eq!(add_play_time(&meta, 7).unwrap().play_ms(), 12);

        let session = |started| PlaySession { instance_id: "1".into(), name: "Pack".into(), started, play_ms: 5 };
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
