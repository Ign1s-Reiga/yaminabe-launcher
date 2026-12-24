use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use log::warn;
use yaminabe_launcher_shared::datamodels::RunningMarker;
use crate::commands::instance::LAUNCHER_DIR;
use super::now_ms;

/// How often a launch renews its [`RunningMarker`].
const HEARTBEAT: Duration = Duration::from_secs(60);

/// How far a [`RunningMarker`]'s time may be from this computer's clock and
/// still count. A day, as a computer asleep with the game open renews nothing but
/// saves its world on waking. Otherwise only a crash leaves a marker behind.
const MARKER_LIFETIME_MS: i64 = 24 * 60 * 60 * 1000;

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
    /// The game's process, once started.
    pid: Option<u32>,
}

fn write_marker(marker: &Path, pid: Option<u32>) {
    let here = RunningMarker { computer: crate::computer_name(), seen: now_ms(), pid };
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
                    write_marker(&marker, state.pid);
                }
            }
        });
        Self { marker, state }
    }

    /// Note the game's process, by which a restarted launcher can tell whether
    /// the game still runs.
    pub fn game_started(&self, pid: u32) {
        let mut state = self.state.lock().unwrap();
        state.pid = Some(pid);
        write_marker(&self.marker, state.pid);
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
/// instances under `root`, for the launcher's start. One whose game still runs
/// stays: the game outlives a launcher that crashed.
pub fn clear_own_markers(root: &Path) {
    clear_markers_of_ended_games(root, is_java_running);
}

fn clear_markers_of_ended_games(root: &Path, runs: impl Fn(u32) -> bool) {
    let here = crate::computer_name();
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let marker = marker_file(&entry.path(), &here);
        let pid = crate::json::read_json::<RunningMarker>(&marker).ok().and_then(|m| m.pid);
        if !pid.is_some_and(&runs) {
            remove_marker(&marker);
        }
    }
}

/// Whether process `pid` is a Java one, as another program can have been given
/// the number since the game ended.
fn is_java_running(pid: u32) -> bool {
    #[cfg(windows)]
    let output = {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .creation_flags(0x08000000)
            .output()
    };
    #[cfg(not(windows))]
    let output = std::process::Command::new("ps").args(["-p", &pid.to_string(), "-o", "comm="]).output();
    match output {
        Ok(output) => String::from_utf8_lossy(&output.stdout).to_lowercase().contains("java"),
        Err(e) => {
            // Taken for running, as a needless warning is better than none.
            warn!("cannot tell whether process {pid} still runs: {e}");
            true
        }
    }
}

/// Another computer that is running the instance in `instance_dir`, the one
/// seen last if there are several.
pub fn running_elsewhere(instance_dir: &Path) -> Option<RunningMarker> {
    let (here, now) = (crate::computer_name(), now_ms());
    std::fs::read_dir(instance_dir.join(LAUNCHER_DIR)).ok()?
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("running-") && name.ends_with(".json")
        })
        .filter_map(|entry| crate::json::read_json::<RunningMarker>(entry.path()).ok())
        .filter(|marker| is_elsewhere(marker, &here, now))
        .max_by_key(|marker| marker.seen)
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
        RunningMarker { computer: computer.to_string(), seen, pid: None }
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
        for _ in 0..200 {
            if own.exists() { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(own.exists());
        running.game_started(42);
        assert_eq!(crate::json::read_json::<RunningMarker>(&own).expect("read").pid, Some(42));
        running.end().await;

        assert!(!own.exists());
        assert_eq!(running_elsewhere(&dir), Some(there));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The launcher's start clears what a crash left of this computer's, not
    /// the marker of another one, nor one whose game still runs.
    #[test]
    fn a_start_clears_only_this_computers_markers() {
        let root = std::env::temp_dir().join(format!("yaminabe-own-markers-{}", std::process::id()));
        let dir = root.join("pack");
        let here = crate::computer_name();
        let there = marker(&format!("not-{here}"), now_ms());
        for m in [&marker(&here, now_ms()), &there] {
            crate::json::write_json(marker_file(&dir, &m.computer), m).expect("write");
        }

        let playing = marker_file(&root.join("playing"), &here);
        let ended = marker_file(&root.join("ended"), &here);
        for (path, pid) in [(&playing, 1), (&ended, 2)] {
            write_marker(path, Some(pid));
        }

        clear_markers_of_ended_games(&root, |pid| pid == 1);

        assert!(!marker_file(&dir, &here).exists());
        assert!(playing.exists());
        assert!(!ended.exists());
        assert!(!is_java_running(std::process::id()), "this test is not a game");
        assert_eq!(running_elsewhere(&dir), Some(there));
        std::fs::remove_dir_all(&root).ok();
    }
}
