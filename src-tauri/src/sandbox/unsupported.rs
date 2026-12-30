use std::path::{Path, PathBuf};

use yaminabe_launcher_shared::error::Error;

use super::Process;

pub enum Access {
    Read,
    Write,
    Instance,
}

/// No system but Windows has a sandbox here yet, so none can be made.
pub enum Container {}

impl Container {
    pub fn for_game(_id: &str, _internet: bool) -> Result<Self, Error> {
        Err(Error::Unsupported("the sandbox needs Windows".into()))
    }

    pub fn for_installer() -> Result<Self, Error> {
        Self::for_game("", false)
    }

    pub fn allow(&self, _path: &Path, _access: Access) -> Result<(), Error> {
        match *self {}
    }

    pub fn allow_java(&self, _java: &str) -> Result<(), Error> {
        match *self {}
    }

    pub fn temp_dir(&self) -> PathBuf {
        match *self {}
    }

    pub fn spawn(
        &self, _java: &str, _args: &[String], _dir: &Path, _check: &Path, _domains: Option<Vec<String>>, _clipboard: bool,
    ) -> std::io::Result<Process> {
        match *self {}
    }
}

pub fn is_supported() -> bool {
    false
}

pub fn delete_game_container(_id: &str) {}
