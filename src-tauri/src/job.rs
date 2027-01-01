use log::warn;
use tauri::{AppHandle, Emitter};
use yaminabe_launcher_shared::error::Error;
use yaminabe_launcher_shared::ipc::{EVT_INSTALL_PROGRESS, InstallProgress};

/// Long work on one instance, whose progress the activity dock shows.
#[derive(Clone, Copy)]
pub struct Job<'a> {
    pub app: &'a AppHandle,
    pub id: &'a str,
    /// The instance's name.
    pub name: &'a str,
    /// The category of a new instance, for its card until it is there. Else empty.
    pub category: &'a str,
}

impl Job<'_> {
    /// Show what is being done now.
    pub fn step(&self, step: &str) {
        self.emit(step, false, None, false);
    }

    /// End the job. `unchanged` says that it left the instance as it was.
    pub fn done(&self, unchanged: bool) {
        self.emit("Done", true, None, unchanged);
    }

    pub fn fail(&self, error: impl ToString) {
        self.emit("Failed", false, Some(error.to_string()), false);
    }

    /// End the job the way that `result` did.
    pub fn end<T>(&self, result: &Result<T, Error>) {
        match result {
            Ok(_) => self.done(false),
            Err(e) => self.fail(e),
        }
    }

    fn emit(&self, step: &str, done: bool, error: Option<String>, unchanged: bool) {
        let progress = InstallProgress {
            id: self.id.to_string(),
            name: self.name.to_string(),
            category: self.category.to_string(),
            step: step.to_string(),
            done,
            error,
            unchanged,
        };
        if let Err(e) = self.app.emit(EVT_INSTALL_PROGRESS, progress) {
            warn!("failed to emit {EVT_INSTALL_PROGRESS} for {}: {e}", self.id);
        }
    }
}
