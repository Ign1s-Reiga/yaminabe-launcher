use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use log::warn;
use yaminabe_launcher_shared::datamodels::RunningMarker;
use yaminabe_launcher_shared::error::Error;
use crate::commands::instance::LAUNCHER_DIR;
use super::now_ms;

/// How often a launch renews its [`RunningMarker`].
const HEARTBEAT: Duration = Duration::from_secs(60);

/// How far a [`RunningMarker`]'s time may be from this computer's clock and
/// still count. A day, as a computer asleep with the game open renews nothing but
/// saves its world on waking. Otherwise only a crash leaves a marker behind.
const MARKER_LIFETIME_MS: i64 = 24 * 60 * 60 * 1000;

/// What a marker of this computer says about a game that no launcher waits for.
#[derive(Debug, Clone, Copy, PartialEq)]
enum LastGame {
    Ended,
    /// It outlived its launcher, as after that crashed.
    Running,
    /// It cannot be told which of these.
    Unknown,
}

/// Each computer has a marker of its own, so none removes another's.
fn marker_file(instance_dir: &Path, computer: &str) -> PathBuf {
    instance_dir.join(LAUNCHER_DIR).join(format!("running-{computer}.json"))
}

/// Tells other computers that share an instance through a synced folder that it
/// runs on this one, until dropped.
pub struct RunningHere {
    marker: PathBuf,
    /// Held while writing the marker, so a write in flight cannot put it back.
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    /// Set once the marker is to stay away.
    over: bool,
    /// The game's process and its program's name, once started.
    pid: Option<u32>,
    program: Option<String>,
}

fn write_marker(marker: &Path, state: &State) {
    let here = RunningMarker {
        computer: crate::computer_name(), seen: now_ms(), pid: state.pid, program: state.program.clone(),
    };
    if let Err(e) = crate::json::write_json(marker, &here) {
        warn!("cannot write {}: {e}", marker.display());
    }
}

impl RunningHere {
    pub fn mark(instance_dir: &Path) -> Self {
        let marker = marker_file(instance_dir, &crate::computer_name());
        let state = Arc::new(Mutex::new(State::default()));
        tokio::spawn({
            let marker = marker.clone();
            let state = state.clone();
            async move {
                let mut tick = tokio::time::interval(HEARTBEAT);
                loop {
                    tick.tick().await;
                    let state = state.lock().unwrap();
                    if state.over { return; }
                    write_marker(&marker, &state);
                }
            }
        });
        Self { marker, state }
    }

    /// Note the game's process, by which a restarted launcher can tell whether
    /// the game still runs. Its program's name follows in the background, as
    /// asking for that takes a moment in which the launcher could crash.
    pub fn game_started(&self, pid: u32) {
        {
            let mut state = self.state.lock().unwrap();
            state.pid = Some(pid);
            write_marker(&self.marker, &state);
        }
        let (marker, state) = (self.marker.clone(), self.state.clone());
        tokio::task::spawn_blocking(move || {
            let program = program_of(pid).unwrap_or_else(|e| {
                warn!("cannot tell the program of the game's process {pid}: {e}");
                None
            });
            let mut state = state.lock().unwrap();
            if state.over { return; }
            state.program = program;
            write_marker(&marker, &state);
        });
    }

    /// Remove the marker. Waits here, not in a drop, as a sync app that has it
    /// open can delay that by a second.
    pub async fn end(self) {
        tokio::task::spawn_blocking(move || drop(self)).await.ok();
    }
}

impl Drop for RunningHere {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap();
        state.over = true;
        remove_marker(&self.marker);
    }
}

fn remove_marker(marker: &Path) {
    if let Err(e) = crate::json::remove_file(marker) {
        warn!("cannot remove {}, so other computers may take the game for running: {e}", marker.display());
    }
}

/// Remove the markers of this computer that a crash or shutdown left in the
/// instances under `root`. Only for before the first launch, whose own marker it
/// would remove. One whose game still runs stays: it outlives a crashed launcher.
pub fn clear_own_markers(root: &Path) {
    let here = crate::computer_name();
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let marker = marker_file(&entry.path(), &here);
        // Kept if it cannot be told, as a needless warning is better than none.
        if marker.exists() && LastGame::of(&marker) == LastGame::Ended {
            remove_marker(&marker);
        }
    }
}

/// Refuse to go on while the instance's game runs without this launcher, as it
/// would be writing its world meanwhile. `launching` goes on if that cannot be
/// told, or the instance could never be played again. The launch then replaces
/// the marker in question, so that a sync works again after the game.
pub async fn refuse_while_game_runs(instance_dir: &Path, launching: bool) -> Result<(), Error> {
    let dir = instance_dir.to_path_buf();
    let why = match tokio::task::spawn_blocking(move || LastGame::in_instance(&dir)).await.map_err(std::io::Error::other)? {
        LastGame::Running => "the game is still running on this computer. Close it, then try again",
        LastGame::Unknown if !launching => {
            "it cannot be told whether the game still runs on this computer, so it is not synced. \
             Launch it, and the launcher asks you about that"
        }
        _ => return Ok(()),
    };
    Err(Error::Busy(why.into()))
}

/// Whether the user has to say if the instance's last game on this computer is
/// over. If they did, and it `ended`, its marker goes.
pub async fn asks_about_last_game(instance_dir: &Path, ended: bool) -> Result<bool, Error> {
    let dir = instance_dir.to_path_buf();
    let work = move || {
        let unknown = LastGame::in_instance(&dir) == LastGame::Unknown;
        if unknown && ended {
            crate::json::remove_file(&marker_file(&dir, &crate::computer_name()))?;
        }
        Ok(unknown && !ended)
    };
    tokio::task::spawn_blocking(work).await.map_err(std::io::Error::other)?
}

impl LastGame {
    /// The last game of this computer in the instance. Asking takes a moment.
    fn in_instance(instance_dir: &Path) -> Self {
        let marker = marker_file(instance_dir, &crate::computer_name());
        if marker.exists() { Self::of(&marker) } else { Self::Ended }
    }

    /// The game that `marker` names.
    fn of(marker: &Path) -> Self {
        let RunningMarker { pid, program, .. } = match crate::json::read_json(marker) {
            Ok(marker) => marker,
            Err(e) => {
                warn!("cannot read {}: {e}", marker.display());
                return Self::Unknown;
            }
        };
        let Some(pid) = pid else { return Self::Ended };
        match program_of(pid) {
            // Another program can have been given the number since the game ended.
            Ok(Some(now)) => match program {
                Some(program) if program == now => Self::Running,
                None if now.contains("java") => Self::Running,
                None => Self::Unknown,
                Some(_) => Self::Ended,
            },
            Ok(None) => Self::Ended,
            Err(e) => {
                warn!("cannot check process {pid} of {}: {e}", marker.display());
                Self::Unknown
            }
        }
    }
}

/// The name of the program that process `pid` runs, or `None` without such a process.
pub(super) fn program_of(pid: u32) -> std::io::Result<Option<String>> {
    #[cfg(windows)]
    let output = {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .creation_flags(0x08000000)
            .output()?
    };
    #[cfg(not(windows))]
    let output = std::process::Command::new("ps").args(["-p", &pid.to_string(), "-o", "comm="]).output()?;
    // `ps` fails for a missing process too, but only an error has a message.
    if !output.status.success() && (cfg!(windows) || !output.stderr.is_empty()) {
        return Err(std::io::Error::other(String::from_utf8_lossy(&output.stderr).trim().to_string()));
    }
    let output = String::from_utf8_lossy(&output.stdout);
    // `tasklist` quotes the name, and says so in plain words if there is no process.
    let name = if cfg!(windows) {
        output.trim().strip_prefix('"').and_then(|row| row.split('"').next())
    } else {
        Some(output.trim())
    };
    Ok(name.filter(|name| !name.is_empty()).map(str::to_string))
}

/// Another computer that is running the instance in `instance_dir`, the one
/// seen last if there are several.
pub fn running_elsewhere(instance_dir: &Path) -> Option<RunningMarker> {
    let markers = std::fs::read_dir(instance_dir.join(LAUNCHER_DIR)).ok()?
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("running-") && name.ends_with(".json")
        })
        .filter_map(|entry| crate::json::read_json::<RunningMarker>(entry.path()).ok());
    last_elsewhere(markers)
}

/// The marker of another computer that was seen last, if any still counts.
pub fn last_elsewhere(markers: impl IntoIterator<Item = RunningMarker>) -> Option<RunningMarker> {
    let (here, now) = (crate::computer_name(), now_ms());
    markers.into_iter().filter(|marker| is_elsewhere(marker, &here, now)).max_by_key(|marker| marker.seen)
}

/// Whether `marker` says another computer than `here` runs the game around
/// `now`. One without a name is this computer's.
fn is_elsewhere(marker: &RunningMarker, here: &str, now: i64) -> bool {
    !marker.computer.is_empty()
        && !marker.computer.eq_ignore_ascii_case(here)
        && (now - marker.seen).abs() < MARKER_LIFETIME_MS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marker(computer: &str, seen: i64) -> RunningMarker {
        RunningMarker { computer: computer.to_string(), seen, pid: None, program: None }
    }

    /// Only a recent marker from another computer warns, also when it sleeps or
    /// its clock is some minutes off. This computer's own, one without a name, and one far
    /// from now do not.
    #[test]
    fn only_a_recent_marker_from_another_computer_counts() {
        let now = 10 * MARKER_LIFETIME_MS;
        assert!(is_elsewhere(&marker("LAPTOP", now - 8 * 60 * 60_000), "DESKTOP", now), "asleep");
        assert!(is_elsewhere(&marker("LAPTOP", now + 6 * 60_000), "DESKTOP", now), "a fast clock");
        assert!(!is_elsewhere(&marker("desktop", now), "DESKTOP", now), "this computer's");
        assert!(!is_elsewhere(&marker("", now), "DESKTOP", now));
        assert!(!is_elsewhere(&marker("LAPTOP", now - MARKER_LIFETIME_MS), "DESKTOP", now), "too old");
        assert!(!is_elsewhere(&marker("LAPTOP", now + MARKER_LIFETIME_MS), "DESKTOP", now), "too far ahead");
    }

    /// A launch here is marked while it lasts, and ending it leaves the marker
    /// of the computer it was launched beside.
    #[tokio::test]
    async fn ending_a_launch_removes_only_its_own_marker() {
        let dir = std::env::temp_dir().join(format!("yaminabe-running-{}", std::process::id()));
        let there = marker(&format!("not-{}", crate::computer_name()), now_ms());
        crate::json::write_json(marker_file(&dir, &there.computer), &there).expect("write");
        let own = marker_file(&dir, &crate::computer_name());

        let running = RunningHere::mark(&dir);
        let written = async |done: fn(&RunningMarker) -> bool| {
            for _ in 0..1000 {
                if crate::json::read_json(&own).is_ok_and(|m| done(&m)) { return true; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            false
        };
        assert!(written(|_| true).await);
        running.game_started(std::process::id());
        let at_once: RunningMarker = crate::json::read_json(&own).expect("read");
        assert_eq!(at_once.pid, Some(std::process::id()), "saved before its name is known");
        assert!(written(|m| m.program.is_some()).await);
        running.end().await;

        assert!(!own.exists());
        assert_eq!(running_elsewhere(&dir), Some(there));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The launcher's start clears what a crash left of this computer's, not
    /// the marker of another one, nor one whose game runs or cannot be checked.
    #[tokio::test]
    async fn a_start_clears_only_the_markers_of_ended_games() {
        let root = std::env::temp_dir().join(format!("yaminabe-own-markers-{}", std::process::id()));
        let here = crate::computer_name();
        let there = marker(&format!("not-{here}"), now_ms());
        crate::json::write_json(marker_file(&root.join("preparing"), &there.computer), &there).expect("write");

        // The test itself stands in for a game whose program is not named java.
        let pid = std::process::id();
        let program = program_of(pid).expect("ask").expect("runs");
        let left = |name: &str, pid: Option<u32>, program: Option<&str>| {
            let path = marker_file(&root.join(name), &here);
            write_marker(&path, &State { over: false, pid, program: program.map(str::to_string) });
            path
        };
        let preparing = left("preparing", None, None);
        let playing = left("playing", Some(pid), Some(&program));
        let nameless = left("nameless", Some(pid), None);
        let reused = left("reused", Some(pid), Some("java.exe"));
        // Not a process number on either system: no multiple of 4, and too big.
        let ended = left("ended", Some(999_999_999), Some("java.exe"));
        let unreadable = left("unreadable", None, None);
        std::fs::write(&unreadable, "{").expect("write");

        let expected = [
            ("playing", LastGame::Running),
            ("ended", LastGame::Ended),
            ("none", LastGame::Ended),
            ("nameless", LastGame::Unknown),
            ("unreadable", LastGame::Unknown),
        ];
        for (name, runs) in expected {
            assert_eq!(LastGame::in_instance(&root.join(name)), runs, "{name}");
            // Only a sync, which would swap or pack the world, needs to be sure.
            assert_eq!(refuse_while_game_runs(&root.join(name), true).await.is_err(), runs == LastGame::Running, "{name}");
            assert_eq!(refuse_while_game_runs(&root.join(name), false).await.is_err(), runs != LastGame::Ended, "{name}");
        }
        for (name, runs) in expected {
            assert_eq!(asks_about_last_game(&root.join(name), false).await.unwrap(), runs == LastGame::Unknown, "{name}");
        }
        clear_own_markers(&root);

        let kept = [&preparing, &playing, &nameless, &reused, &ended, &unreadable].map(|path| path.exists());
        assert_eq!(kept, [false, true, true, false, false, true]);

        // The user's word only counts where it cannot be told.
        for name in ["playing", "nameless", "unreadable"] {
            assert!(!asks_about_last_game(&root.join(name), true).await.unwrap(), "{name}");
        }
        assert_eq!([&playing, &nameless, &unreadable].map(|path| path.exists()), [true, false, false]);
        refuse_while_game_runs(&root.join("nameless"), false).await.expect("can be synced again");
        assert_eq!(running_elsewhere(&root.join("preparing")), Some(there));
        std::fs::remove_dir_all(&root).ok();
    }
}
